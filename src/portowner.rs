//! Who is behind a port of this PC. Relay's own clients send their key to 127.0.0.1, and while the service is stopped any
//! user of the PC could listen there and collect it.

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
use tower::{BoxError, Layer, Service};

/// A client for Relay at `url`: on each new connection, before anything is sent on it, it makes sure that the program
/// listening there is this user's. (Any program of this user can read the key's file anyway.) Only on Windows, and only
/// for this PC's own address.
pub fn client(url: &str) -> reqwest::Client {
    // No idle connections, as rmcp's own client; and no proxy, which would get the key.
    let b = reqwest::Client::builder().pool_max_idle_per_host(0);
    match local_port(url) {
        Some(port) => b.no_proxy().connector_layer(Checked { port, inner: () }),
        None => b,
    }
    .build()
    .unwrap_or_default()
}

fn local_port(url: &str) -> Option<u16> {
    reqwest::Url::parse(url).ok().filter(|u| matches!(u.host_str(), Some("127.0.0.1" | "localhost"))).and_then(|u| u.port_or_known_default())
}

/// Why [`client`] sends nothing to `url`, for errors that don't say what caused them (rmcp's). Not when nothing listens there.
pub fn refused(url: &str) -> Option<String> {
    ours(local_port(url)?).err().filter(|e| !e.starts_with("can't tell"))
}

/// An error with what caused it: reqwest's own text leaves out why a connection was refused.
pub fn full(e: &dyn std::error::Error) -> String {
    let mut s = e.to_string();
    let mut e = e.source();
    while let Some(x) = e {
        let t = x.to_string();
        if !s.contains(&t) {
            s += &format!(": {t}");
        }
        e = x.source();
    }
    s
}

#[derive(Clone)]
struct Checked<S> {
    port: u16,
    inner: S,
}

impl<S> Layer<S> for Checked<()> {
    type Service = Checked<S>;
    fn layer(&self, inner: S) -> Checked<S> {
        Checked { port: self.port, inner }
    }
}

impl<S, R> Service<R> for Checked<S>
where
    S: Service<R, Error = BoxError>,
    S::Future: Send + 'static,
    S::Response: Send,
{
    type Response = S::Response;
    type Error = BoxError;
    type Future = Pin<Box<dyn Future<Output = Result<S::Response, BoxError>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), BoxError>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, req: R) -> Self::Future {
        let (port, connecting) = (self.port, self.inner.call(req));
        Box::pin(async move {
            let conn = connecting.await?;
            // Now that it is connected: who listens now is who has the connection.
            ours(port)?;
            Ok(conn)
        })
    }
}

/// Err: another user's program listens on 127.0.0.1:`port`, or it can't be told whose it is.
#[cfg(not(windows))]
pub fn ours(_port: u16) -> Result<(), String> {
    Ok(())
}

#[cfg(windows)]
pub fn ours(port: u16) -> Result<(), String> {
    let pids = windows_impl::listeners(port);
    if pids.is_empty() {
        return Err(format!("can't tell which program listens on port {port}, so Relay's key was not sent to it"));
    }
    for pid in pids {
        if pid != std::process::id() && !windows_impl::same_user(pid) {
            return Err(format!("port {port} is used by a program that isn't yours (process {pid}), so Relay's key was not sent to it; stop it, or set another `port` in relay.toml"));
        }
    }
    Ok(())
}

#[cfg(windows)]
mod windows_impl {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::NetworkManagement::IpHelper::{GetExtendedTcpTable, MIB_TCPROW_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER};
    use windows::Win32::Networking::WinSock::AF_INET;
    use windows::Win32::Security::{EqualSid, GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
    use windows::core::PWSTR;

    /// Of these listeners (address, port, process), those that a connection to 127.0.0.1:`port` can reach: the ones on that
    /// very address, else on every address.
    pub fn behind(rows: impl Iterator<Item = ([u8; 4], u16, u32)>, port: u16) -> Vec<u32> {
        let (mut exact, mut every) = (vec![], vec![]);
        for (addr, _, pid) in rows.filter(|r| r.1 == port) {
            match addr {
                [127, 0, 0, 1] => exact.push(pid),
                [0, 0, 0, 0] => every.push(pid),
                _ => {}
            }
        }
        if exact.is_empty() { every } else { exact }
    }

    /// The processes behind 127.0.0.1:`port`.
    pub fn listeners(port: u16) -> Vec<u32> {
        let mut size = 0u32;
        let mut buf: Vec<u32> = vec![];
        // The table can grow between the two calls.
        for _ in 0..5 {
            let to = (!buf.is_empty()).then(|| buf.as_mut_ptr().cast());
            // SAFETY: `to` is null or has room for `size` bytes, aligned as the table's u32 fields are.
            let r = unsafe { GetExtendedTcpTable(to, &mut size, false, AF_INET.0 as u32, TCP_TABLE_OWNER_PID_LISTENER, 0) };
            if r == 0 && !buf.is_empty() {
                // SAFETY: the call filled in a count and that many rows after it.
                let rows = unsafe { std::slice::from_raw_parts(buf.as_ptr().add(1).cast::<MIB_TCPROW_OWNER_PID>(), buf[0] as usize) };
                return behind(rows.iter().map(|r| (r.dwLocalAddr.to_ne_bytes(), u16::from_be(r.dwLocalPort as u16), r.dwOwningPid)), port);
            }
            buf = vec![0; size as usize / 4 + 64];
            size = buf.len() as u32 * 4;
        }
        vec![]
    }

    struct Handle(HANDLE);
    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: opened by us, closed once.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    /// The token's user, in a buffer aligned for it.
    fn user(process: HANDLE) -> Option<Vec<u64>> {
        let mut token = HANDLE::default();
        let mut size = 0;
        // SAFETY: the buffer is as big as the first call asked for.
        unsafe {
            OpenProcessToken(process, TOKEN_QUERY, &mut token).ok()?;
            let token = Handle(token);
            let _ = GetTokenInformation(token.0, TokenUser, None, 0, &mut size);
            let mut buf = vec![0u64; size as usize / 8 + 1];
            GetTokenInformation(token.0, TokenUser, Some(buf.as_mut_ptr().cast()), size, &mut size).ok()?;
            Some(buf)
        }
    }

    pub fn same_user(pid: u32) -> bool {
        // SAFETY: the handle is open while it is used, and both buffers hold a TOKEN_USER with its SID.
        unsafe {
            let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return false };
            let process = Handle(h);
            let Some(mine) = user(GetCurrentProcess()) else { return false };
            if let Some(theirs) = user(process.0) {
                let sid = |b: &Vec<u64>| (*b.as_ptr().cast::<TOKEN_USER>()).User.Sid;
                return EqualSid(sid(&mine), sid(&theirs)).is_ok();
            }
            // Ours but started as administrator: its user can't be read from here. Its program can: the installed Relay,
            // in a folder of this user's.
            let mut name = [0u16; 1024];
            let mut n = name.len() as u32;
            if QueryFullProcessImageNameW(process.0, PROCESS_NAME_WIN32, PWSTR(name.as_mut_ptr()), &mut n).is_err() {
                return false;
            }
            let installed = dirs::data_local_dir().unwrap_or_default().join("Relay").join("bin").join("relay.exe");
            String::from_utf16_lossy(&name[..n as usize]).eq_ignore_ascii_case(&installed.to_string_lossy())
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn a_port_is_ours_or_not() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        assert_eq!(ours(port), Ok(()));
        drop(l);
        assert!(ours(port).unwrap_err().contains("can't tell"));
        // Windows' own RPC service, on every PC.
        assert!(ours(135).unwrap_err().contains("isn't yours"));
        let t = std::time::Instant::now();
        (0..100).for_each(|_| drop(ours(135)));
        println!("one look: {:?}", t.elapsed() / 100);
    }

    /// Made-up rows: a test program that really listened on every address would bring up a Windows Firewall prompt.
    #[test]
    fn a_listener_on_every_address_counts_unless_one_has_this_address() {
        let (this, every, lan) = ([127, 0, 0, 1], [0; 4], [192, 168, 1, 5]);
        let behind = |rows: &[([u8; 4], u16, u32)]| windows_impl::behind(rows.iter().copied(), 4791);
        assert_eq!(behind(&[(every, 4791, 7), (every, 80, 8), (lan, 4791, 9)]), [7]);
        assert_eq!(behind(&[(every, 4791, 7), (this, 4791, 5)]), [5]);
        assert!(behind(&[(lan, 4791, 9), (this, 4792, 5)]).is_empty());
    }

    #[tokio::test]
    async fn the_key_goes_only_to_our_own() {
        let e = client("http://127.0.0.1:135").get("http://127.0.0.1:135/").bearer_auth("k").send().await.unwrap_err();
        assert!(full(&e).contains("key was not sent"), "{}", full(&e));
        let e = crate::client::Client::connect_to("http://127.0.0.1:135", "k").await.err().unwrap();
        assert!(format!("{e:#}").contains("key was not sent"), "{e:#}");
    }
}
