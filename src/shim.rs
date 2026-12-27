//! `relay stdio`: a thin stdio MCP shim that forwards every JSON-RPC message
//! to the service over HTTP (and starts the service if it isn't running).
//!
//! An agent's CLI started by Relay runs it too (RELAY_AGENT_URL and _KEY say
//! where and as whom): then it never starts the service, but waits for it when
//! it's away, so the agent doesn't notice a restart.

use crate::paths::Paths;
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

pub fn port(paths: &Paths) -> u16 {
    std::fs::read_to_string(paths.relay_toml())
        .ok()
        .and_then(|t| toml::from_str::<crate::provider::RelayToml>(&t).ok())
        .map(|r| r.port)
        .unwrap_or(4791)
}

pub async fn healthy(base: &str) -> bool {
    reqwest::Client::new()
        .get(format!("{base}/health"))
        .timeout(Duration::from_secs(2))
        .send()
        .await
        .map(|r| r.status().is_success())
        .unwrap_or(false)
}

/// Start `relay serve` in the background (no window) if nothing answers.
pub async fn ensure_service(base: &str) -> Result<()> {
    ensure_service_with(base, &std::env::current_exe()?).await
}

pub async fn ensure_service_with(base: &str, exe: &std::path::Path) -> Result<()> {
    if healthy(base).await {
        return Ok(());
    }
    let exe = exe.to_path_buf();
    // The service must not inherit our stdio pipes, or the client that spawned
    // us never sees them close (it would hang after we exit).
    #[cfg(windows)]
    unsafe {
        use windows::Win32::Foundation::{HANDLE_FLAG_INHERIT, HANDLE_FLAGS, SetHandleInformation};
        use windows::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};
        for h in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            if let Ok(handle) = GetStdHandle(h) {
                if !handle.is_invalid() {
                    let _ = SetHandleInformation(handle, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0));
                }
            }
        }
    }
    let mut c = std::process::Command::new(exe);
    c.arg("serve").stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        c.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | crate::spawn::CREATE_NO_WINDOW);
    }
    c.spawn().context("can't start `relay serve`")?;
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(200)).await;
        if healthy(base).await {
            return Ok(());
        }
    }
    bail!("started `relay serve` but it did not answer on {base}")
}

fn rpc_error(id: &Value, msg: &str) -> String {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32000, "message": msg}}).to_string()
}

#[derive(Clone)]
struct Conn {
    client: reqwest::Client,
    url: String,
    key: String,
    session: Arc<Mutex<Option<String>>>,
    proto: Arc<Mutex<Option<String>>>,
    /// The client's initialize request, replayed when the service forgot the session.
    init: Arc<Mutex<Option<Value>>>,
    tx: mpsc::UnboundedSender<String>,
    /// How long to wait for a service that's away.
    patience: Duration,
}

/// How long an agent waits for the service to be back.
const AWAY: Duration = Duration::from_secs(600);

pub async fn run(paths: Paths) -> Result<()> {
    let of_agent = std::env::var("RELAY_AGENT_URL").ok().zip(std::env::var("RELAY_AGENT_KEY").ok()).filter(|(u, k)| !u.is_empty() && !k.is_empty());
    let patience = if of_agent.is_some() { AWAY } else { Duration::ZERO };
    let (url, key) = match of_agent {
        Some(a) => a,
        None => {
            let base = format!("http://127.0.0.1:{}", port(&paths));
            let key = std::fs::read_to_string(paths.stdio_key())
                .map(|s| s.trim().to_string())
                .with_context(|| format!("no stdio key at {} (run: relay install)", paths.stdio_key().display()))?;
            ensure_service(&base).await?;
            (format!("{base}/mcp"), key)
        }
    };
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let conn = Conn {
        client: crate::portowner::client(&url),
        url,
        key,
        session: Arc::new(Mutex::new(None)),
        proto: Arc::new(Mutex::new(None)),
        init: Arc::new(Mutex::new(None)),
        tx,
        patience,
    };
    let writer = tokio::spawn(async move {
        let mut out = tokio::io::stdout();
        while let Some(line) = rx.recv().await {
            if out.write_all(line.as_bytes()).await.is_err() || out.write_all(b"\n").await.is_err() {
                break;
            }
            let _ = out.flush().await;
        }
    });
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                let _ = conn.tx.send(json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":format!("parse error: {e}")}}).to_string());
                continue;
            }
        };
        if msg.get("method").and_then(|m| m.as_str()) == Some("initialize") {
            *conn.init.lock().unwrap() = Some(msg.clone());
            // Wait for initialize so later requests carry its session/version.
            forward(&conn, msg).await;
        } else {
            let c = conn.clone();
            tokio::spawn(async move { forward(&c, msg).await });
        }
    }
    // stdin closed: let in-flight replies drain briefly.
    tokio::time::sleep(Duration::from_millis(300)).await;
    drop(conn);
    let _ = tokio::time::timeout(Duration::from_secs(2), writer).await;
    Ok(())
}

async fn post(conn: &Conn, msg: &Value) -> reqwest::Result<reqwest::Response> {
    let mut req = conn
        .client
        .post(&conn.url)
        .header("authorization", format!("Bearer {}", conn.key))
        .header("accept", "application/json, text/event-stream")
        .header("content-type", "application/json")
        .body(msg.to_string());
    if msg.get("method").and_then(|m| m.as_str()) != Some("initialize") {
        if let Some(s) = conn.session.lock().unwrap().clone() {
            req = req.header("mcp-session-id", s);
        }
        if let Some(v) = conn.proto.lock().unwrap().clone() {
            req = req.header("mcp-protocol-version", v);
        }
    }
    let resp = req.send().await?;
    if let Some(s) = resp.headers().get("mcp-session-id").and_then(|h| h.to_str().ok()) {
        *conn.session.lock().unwrap() = Some(s.to_string());
    }
    Ok(resp)
}

/// The service forgot our session (it restarted, or the session expired):
/// replay the client's initialize quietly and get a new one.
async fn reconnect(conn: &Conn) -> bool {
    let Some(mut init) = conn.init.lock().unwrap().clone() else { return false };
    init["id"] = json!("relay-shim-reconnect");
    *conn.session.lock().unwrap() = None;
    let Ok(r) = post(conn, &init).await else { return false };
    if !r.status().is_success() {
        return false;
    }
    let body = r.text().await.unwrap_or_default();
    let parsed = body
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l.strip_prefix("data:").unwrap_or(l).trim()).ok())
        .find(|v| v.get("result").is_some());
    if let Some(pv) = parsed.as_ref().and_then(|v| v.pointer("/result/protocolVersion")).and_then(|p| p.as_str()) {
        *conn.proto.lock().unwrap() = Some(pv.to_string());
    }
    let _ = post(conn, &json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).await;
    true
}

/// As `post`, waiting for a service that isn't there. A message that may have arrived isn't sent twice.
async fn post_patiently(conn: &Conn, msg: &Value) -> reqwest::Result<reqwest::Response> {
    let until = tokio::time::Instant::now() + conn.patience;
    loop {
        match post(conn, msg).await {
            Err(e) if e.is_connect() && tokio::time::Instant::now() < until => tokio::time::sleep(Duration::from_millis(500)).await,
            r => return r,
        }
    }
}

/// What to send when the service went away before it answered `msg`; None: it can't be sent again.
fn once_more(msg: &Value) -> Option<Value> {
    if msg.get("method")?.as_str()? != "tools/call" {
        return Some(msg.clone());
    }
    let mut again = msg.clone();
    match msg.pointer("/params/name")?.as_str()? {
        // The parts are handed out: without any, it waits for their reports.
        "assign" => again["params"]["arguments"] = json!({}),
        "approve" | "team" | "whoami" => {}
        _ => return None,
    }
    Some(again)
}

async fn forward(conn: &Conn, msg: Value) {
    let mut msg = msg;
    while let Some(lost) = forward_once(conn, &msg).await {
        // The service went away while it worked on this one.
        match once_more(&msg).filter(|_| !conn.patience.is_zero()) {
            Some(again) => msg = again,
            None => {
                if let Some(id) = msg.get("id") {
                    let _ = conn.tx.send(rpc_error(id, &format!("the connection to Relay was lost before it answered ({lost}); this may or may not have been done")));
                }
                return;
            }
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// Some(why): the connection was lost before the answer was in.
async fn forward_once(conn: &Conn, msg: &Value) -> Option<String> {
    let id = msg.get("id").cloned();
    let tx = &conn.tx;
    let is_init = msg.get("method").and_then(|m| m.as_str()) == Some("initialize");
    let mut resp = match post_patiently(conn, msg).await {
        Ok(r) => r,
        Err(e) if !e.is_connect() && id.is_some() => return Some(e.to_string()),
        Err(e) => {
            if let Some(id) = id {
                let _ = tx.send(rpc_error(&id, &format!("relay service unreachable: {}", crate::portowner::full(&e))));
            }
            return None;
        }
    };
    if resp.status().as_u16() == 404 && !is_init && reconnect(conn).await {
        match post(conn, msg).await {
            Ok(r) => resp = r,
            Err(e) if id.is_some() => return Some(e.to_string()),
            Err(_) => return None,
        }
    }
    let status = resp.status();
    let ctype = resp.headers().get("content-type").and_then(|h| h.to_str().ok()).unwrap_or("").to_string();
    if status.as_u16() == 202 {
        return None;
    }
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        if let Some(id) = id {
            let _ = tx.send(rpc_error(&id, &format!("relay: HTTP {status}: {}", body.trim())));
        }
        return None;
    }
    let proto = &conn.proto;
    let note_version = |v: &Value| {
        if let Some(pv) = v.pointer("/result/protocolVersion").and_then(|p| p.as_str()) {
            *proto.lock().unwrap() = Some(pv.to_string());
        }
    };
    if ctype.starts_with("text/event-stream") {
        use futures::StreamExt;
        let mut stream = resp.bytes_stream();
        // Split on bytes, decode whole lines: a character split across two
        // network chunks (streamed non-ASCII text) stays intact.
        let mut buf: Vec<u8> = Vec::new();
        let mut data = String::new();
        let mut answered = false;
        while let Some(Ok(chunk)) = stream.next().await {
            buf.extend_from_slice(&chunk);
            while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
                let line = String::from_utf8_lossy(&buf[..pos]).trim_end_matches('\r').to_string();
                buf.drain(..=pos);
                if line.is_empty() {
                    if !data.is_empty() {
                        if let Ok(v) = serde_json::from_str::<Value>(&data) {
                            note_version(&v);
                            answered |= id.is_some() && v.get("id") == id.as_ref();
                        }
                        let _ = tx.send(std::mem::take(&mut data));
                    }
                } else if let Some(d) = line.strip_prefix("data:") {
                    if !data.is_empty() {
                        data.push('\n');
                    }
                    data.push_str(d.trim_start());
                }
            }
        }
        // Cut off inside a message: what came of it is no JSON.
        if let Ok(v) = serde_json::from_str::<Value>(&data) {
            answered |= id.is_some() && v.get("id") == id.as_ref();
            let _ = tx.send(data);
        }
        if id.is_some() && !answered {
            return Some("the stream ended".into());
        }
    } else {
        let body = resp.text().await.unwrap_or_default();
        if body.trim().is_empty() {
            return None;
        }
        if let Ok(v) = serde_json::from_str::<Value>(&body) {
            note_version(&v);
            let _ = tx.send(v.to_string());
        }
    }
    None
}
