//! `relay stdio` keeps working when the service forgets its session
//! (service restart or idle expiry): it reconnects and retries.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

#[tokio::test(flavor = "multi_thread")]
async fn shim_reconnects_after_service_restart() {
    let dir = std::env::temp_dir().join(format!("relay-test-shim-{}", uuid::Uuid::new_v4().simple()));
    let paths = relay::paths::Paths::at(&dir);
    relay::install::init_data(&paths).unwrap();
    let port = free_port();
    std::fs::write(paths.relay_toml(), format!("port = {port}\n")).unwrap();

    let app = relay::app::App::open(paths.clone()).unwrap();
    let (_, h1) = relay::server::start(app.clone(), port).await.unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_relay"))
        .arg("stdio")
        .env("RELAY_HOME", &dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let (tx, rx) = mpsc::channel::<Value>();
    let out = child.stdout.take().unwrap();
    std::thread::spawn(move || {
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            if let Ok(v) = serde_json::from_str(&line) {
                let _ = tx.send(v);
            }
        }
    });
    let mut send = |v: Value| writeln!(stdin, "{v}").unwrap();
    let recv = |id: i64| loop {
        let v = rx.recv_timeout(Duration::from_secs(20)).expect("reply");
        if v["id"] == id {
            return v;
        }
    };
    send(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}}));
    assert!(recv(1)["result"].is_object());
    send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    send(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "whoami", "arguments": {}}}));
    let r = recv(2);
    assert!(r["result"]["content"][0]["text"].as_str().unwrap().contains("stdio"), "{r}");

    // Restart the service: every session is gone.
    app.shutdown.cancel();
    let _ = h1.await;
    let app2 = relay::app::App::open(paths.clone()).unwrap();
    let (_, _h2) = relay::server::start(app2.clone(), port).await.unwrap();

    send(json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "whoami", "arguments": {}}}));
    let r = recv(3);
    assert!(r.get("error").is_none(), "should reconnect, got {r}");
    assert!(r["result"]["content"][0]["text"].as_str().unwrap().contains("stdio"), "{r}");
    let _ = child.kill();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agents_shim_waits_for_a_service_that_is_away() {
    let dir = std::env::temp_dir().join(format!("relay-test-shim-{}", uuid::Uuid::new_v4().simple()));
    let paths = relay::paths::Paths::at(&dir);
    relay::install::init_data(&paths).unwrap();
    let port = free_port();
    let app = relay::app::App::open(paths.clone()).unwrap();
    app.db.add_key("agent", "agent-key", "client", None).unwrap();
    let (_, h1) = relay::server::start(app.clone(), port).await.unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_relay"))
        .arg("stdio")
        .env("RELAY_HOME", &dir)
        .env("RELAY_AGENT_URL", format!("http://127.0.0.1:{port}/mcp"))
        .env("RELAY_AGENT_KEY", "agent-key")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let (tx, rx) = mpsc::channel::<Value>();
    let out = child.stdout.take().unwrap();
    std::thread::spawn(move || {
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            let _ = serde_json::from_str(&line).map(|v| tx.send(v));
        }
    });
    let mut send = |v: Value| writeln!(stdin, "{v}").unwrap();
    send(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}}));
    assert!(rx.recv_timeout(Duration::from_secs(20)).unwrap()["result"].is_object());
    send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    app.shutdown.cancel();
    let _ = h1.await;

    send(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "whoami", "arguments": {}}}));
    assert!(rx.recv_timeout(Duration::from_secs(3)).is_err(), "it holds on");
    let app2 = relay::app::App::open(paths.clone()).unwrap();
    let (_, _h2) = relay::server::start(app2.clone(), port).await.unwrap();
    let r = rx.recv_timeout(Duration::from_secs(20)).unwrap();
    assert!(r["result"]["content"][0]["text"].as_str().is_some_and(|t| t.contains("agent")), "{r}");
    let _ = child.kill();
    let _ = std::fs::remove_dir_all(&dir);
}
