//! The parts of Windows that setup needs: programs that run, who has a port, the environment, the Start menu.

use anyhow::{Context, Result};
use std::collections::HashMap;
use std::ffi::{OsString, c_void};
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Threading::*;
use windows::core::{HSTRING, Interface, PWSTR};

pub struct Program {
    pub pid: u32,
    pub parent: u32,
    pub image: PathBuf,
}

impl Program {
    pub fn within(&self, folder: &Path) -> bool {
        lower(&self.image).starts_with(&format!("{}\\", lower(folder)))
    }
    /// "relayw.exe", also when it was renamed away to "relayw.exe.old-12".
    pub fn named(&self, name: &str) -> bool {
        self.image.file_name().is_some_and(|n| n.to_string_lossy().to_lowercase().starts_with(name))
    }
}

fn lower(p: &Path) -> String {
    p.to_string_lossy().trim_start_matches(r"\\?\").trim_end_matches('\\').to_lowercase()
}

/// The programs of this user (another user's can't be opened).
pub fn programs() -> Vec<Program> {
    use windows::Win32::System::Diagnostics::ToolHelp::*;
    let mut out = vec![];
    unsafe {
        let Ok(all) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
        let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(all, &mut e).is_ok();
        while more {
            if let Some(image) = image(e.th32ProcessID) {
                out.push(Program { pid: e.th32ProcessID, parent: e.th32ParentProcessID, image });
            }
            more = Process32NextW(all, &mut e).is_ok();
        }
        let _ = CloseHandle(all);
    }
    out
}

fn image(pid: u32) -> Option<PathBuf> {
    unsafe {
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut n = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n).is_ok();
        let _ = CloseHandle(p);
        ok.then(|| OsString::from_wide(&buf[..n as usize]).into())
    }
}

/// The program that listens on this port of 127.0.0.1.
pub fn listener(port: u16) -> Option<u32> {
    use windows::Win32::NetworkManagement::IpHelper::{GetExtendedTcpTable, MIB_TCPROW_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER};
    let mut size = 0u32;
    unsafe {
        GetExtendedTcpTable(None, &mut size, false, 2, TCP_TABLE_OWNER_PID_LISTENER, 0);
        for _ in 0..5 {
            size += 1024;
            let mut buf = vec![0u32; size as usize / 4 + 1];
            if GetExtendedTcpTable(Some(buf.as_mut_ptr() as *mut c_void), &mut size, false, 2, TCP_TABLE_OWNER_PID_LISTENER, 0) == 0 {
                let rows = std::slice::from_raw_parts(buf.as_ptr().add(1) as *const MIB_TCPROW_OWNER_PID, buf[0] as usize);
                let of = |addr: [u8; 4]| rows.iter().find(|r| u16::from_be(r.dwLocalPort as u16) == port && r.dwLocalAddr.to_ne_bytes() == addr).map(|r| r.dwOwningPid);
                return of([127, 0, 0, 1]).or_else(|| of([0, 0, 0, 0]));
            }
        }
    }
    None
}

/// A program that is watched: it stays the same one, even when its number is given to another.
pub struct Held(HANDLE);

impl Held {
    pub fn open(pid: u32) -> Option<Held> {
        unsafe { OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_TERMINATE, false, pid).ok().map(Held) }
    }
    pub fn ended(&self, wait_ms: u32) -> bool {
        unsafe { WaitForSingleObject(self.0, wait_ms) == WAIT_OBJECT_0 }
    }
    pub fn stop(&self) {
        unsafe {
            let _ = TerminateProcess(self.0, 1);
        }
        self.ended(5000);
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

pub fn stop(all: impl Iterator<Item = Program>) {
    for p in all.filter(|p| p.pid != std::process::id()) {
        if let Some(h) = Held::open(p.pid) {
            h.stop();
        }
    }
}

/// The environment a program started from the desktop now gets. Setup's own may be older (a CLI installed since then is
/// missing from its PATH) or belong to a terminal or an agent.
pub fn desktop_env() -> Result<HashMap<OsString, OsString>> {
    use windows::Win32::Security::{TOKEN_DUPLICATE, TOKEN_IMPERSONATE, TOKEN_QUERY};
    use windows::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
    let mut out = HashMap::new();
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY | TOKEN_DUPLICATE | TOKEN_IMPERSONATE, &mut token)?;
        let mut block: *mut c_void = std::ptr::null_mut();
        let made = CreateEnvironmentBlock(&mut block, Some(token), false);
        let _ = CloseHandle(token);
        made.context("reading the environment")?;
        let mut at = block as *const u16;
        while *at != 0 {
            let n = (0..).take_while(|i| *at.add(*i) != 0).count();
            let line = std::slice::from_raw_parts(at, n);
            // From the second character: "=C:=C:\x" has a name that starts with "=".
            if let Some(i) = line.iter().skip(1).position(|c| *c == b'=' as u16) {
                out.insert(OsString::from_wide(&line[..i + 1]), OsString::from_wide(&line[i + 2..]));
            }
            at = at.add(n + 1);
        }
        let _ = DestroyEnvironmentBlock(block);
    }
    Ok(out)
}

pub fn file_version(f: &Path) -> Option<(u16, u16, u16)> {
    use windows::Win32::Storage::FileSystem::*;
    let name = HSTRING::from(f);
    unsafe {
        let n = GetFileVersionInfoSizeW(&name, None);
        if n == 0 {
            return None;
        }
        let mut buf = vec![0u8; n as usize];
        GetFileVersionInfoW(&name, None, n, buf.as_mut_ptr() as *mut c_void).ok()?;
        let (mut p, mut len) = (std::ptr::null_mut(), 0u32);
        if !VerQueryValueW(buf.as_ptr() as *const c_void, windows::core::w!("\\"), &mut p, &mut len).as_bool() || p.is_null() {
            return None;
        }
        let v = &*(p as *const VS_FIXEDFILEINFO);
        Some(((v.dwFileVersionMS >> 16) as u16, v.dwFileVersionMS as u16, (v.dwFileVersionLS >> 16) as u16))
    }
}

pub fn start_menu() -> Result<PathBuf> {
    use windows::Win32::UI::Shell::{FOLDERID_Programs, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Programs, KF_FLAG_DEFAULT, None)?;
        let s = p.to_string()?;
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const c_void));
        Ok(s.into())
    }
}

pub fn shortcut(at: &Path, exe: &Path) -> Result<()> {
    use windows::Win32::System::Com::*;
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let l: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        l.SetPath(&HSTRING::from(exe))?;
        l.SetWorkingDirectory(&HSTRING::from(exe.parent().unwrap()))?;
        l.SetDescription(windows::core::w!("Relay"))?;
        l.cast::<IPersistFile>()?.Save(&HSTRING::from(at), true)?;
    }
    Ok(())
}

pub fn ask_yes(text: &str) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::*;
    unsafe { MessageBoxW(None, &HSTRING::from(text), windows::core::w!("Relay"), MB_ICONWARNING | MB_YESNO | MB_DEFBUTTON2 | MB_SETFOREGROUND) == IDYES }
}

/// Relay's service, which this starts, would else hold the pipes this program got: whoever reads them to the end would wait for ever.
pub fn keep_pipes() {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::{HANDLE, HANDLE_FLAG_INHERIT, HANDLE_FLAGS, SetHandleInformation};
    for h in [std::io::stdin().as_raw_handle(), std::io::stdout().as_raw_handle(), std::io::stderr().as_raw_handle()] {
        if !h.is_null() {
            let _ = unsafe { SetHandleInformation(HANDLE(h), HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0)) };
        }
    }
}

/// The right to change Relay's files. Given back when dropped: a message that waits for a click must not keep it.
pub struct Alone(Option<windows::Win32::Foundation::HANDLE>);

impl Drop for Alone {
    fn drop(&mut self) {
        if let Some(m) = self.0 {
            unsafe {
                let _ = ReleaseMutex(m);
                let _ = windows::Win32::Foundation::CloseHandle(m);
            }
        }
    }
}

/// Only one setup at a time. None: another one is still busy after five minutes.
pub fn alone(root: &Path) -> Option<Alone> {
    let name = format!("Local\\RelaySetup-{}", lower(root).replace(['\\', ':', '/'], "-"));
    unsafe {
        let Ok(m) = CreateMutexW(None, false, &HSTRING::from(name)) else { return Some(Alone(None)) };
        let r = WaitForSingleObject(m, 5 * 60 * 1000);
        (r == WAIT_OBJECT_0 || r == windows::Win32::Foundation::WAIT_ABANDONED).then_some(Alone(Some(m)))
    }
}
