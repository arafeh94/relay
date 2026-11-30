//! Tasks survive a Relay restart: a real `relay serve` is killed and started
//! again; the running task is reattached, the queued one starts, and cancel
//! still works on a reattached task.

mod common;
use common::*;
use serde_json::{Value, json};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn serve(home: &std::path::Path) -> Child {
    Command::new(env!("CARGO_BIN_EXE_relay"))
        .arg("serve")
        .env("RELAY_HOME", home)
        .env("RELAY_EXE", env!("CARGO_BIN_EXE_relay"))
        .env("RELAY_NO_TOAST", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

async fn wait_health(base: &str) {
    for _ in 0..100 {
        if relay::shim::healthy(base).await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("service did not come up");
}

async fn status(c: &rmcp::service::RunningService<rmcp::RoleClient, rmcp::model::ClientConfig>, id: &str) -> Value {
    call_with(c, "task_status", json!({"task_id": id})).await.1
}

#[tokio::test(flavor = "multi_thread")]
async fn tasks_survive_a_service_restart() {
    let home = tmpdir("restart-home");
    let paths = relay::paths::Paths::at(&home);
    relay::install::init_data(&paths).unwrap();
    // Only our fake provider.
    for f in std::fs::read_dir(paths.providers()).unwrap().flatten() {
        if f.path().extension().is_some_and(|e| e == "toml") {
            std::fs::remove_file(f.path()).unwrap();
        }
    }
    let port = free_port();
    std::fs::write(paths.relay_toml(), format!("port = {port}\nnotify = false\n")).unwrap();
    std::fs::write(paths.routes_toml(), "").unwrap();
    let one = json_provider("one", &[], "").replace("concurrency = 2", "concurrency = 1");
    std::fs::write(paths.providers().join("one.toml"), one).unwrap();
    let key = relay::install::new_key();
    relay::db::Db::open(&paths.db()).unwrap().add_key("test", &key, "client", None).unwrap();
    let base = format!("http://127.0.0.1:{port}");

    let mut first = serve(&home);
    wait_health(&base).await;
    let c = connect(&base, &key).await.unwrap();
    let cwd = tmpdir("restart-cwd").to_string_lossy().to_string();
    let (_, a) = call_with(&c, "run_task", json!({"prompt": "HOLD:6 first", "cwd": cwd, "provider": "one"})).await;
    let a = a["task_id"].as_str().unwrap().to_string();
    let (_, b) = call_with(&c, "run_task", json!({"prompt": "second", "cwd": cwd, "provider": "one"})).await;
    let b = b["task_id"].as_str().unwrap().to_string();
    for _ in 0..100 {
        let s = status(&c, &a).await;
        if s["state"] == "running" && s["session"].is_string() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(status(&c, &b).await["state"], "queued");

    // Hard kill, like a crash or an update.
    first.kill().unwrap();
    let _ = first.wait();
    drop(c);
    tokio::time::sleep(Duration::from_millis(500)).await;

    let mut second = serve(&home);
    wait_health(&base).await;
    let c = connect(&base, &key).await.unwrap();
    let (_, ra) = call_with(&c, "task_result", json!({"task_id": a, "wait_s": 40})).await;
    assert_eq!(ra["state"], "done", "reattached task finishes: {ra}");
    assert_eq!(ra["answer"], "echo: HOLD:6 first");
    assert!(ra["tokens_in"].as_i64().unwrap() > 0, "{ra}");
    let (_, log) = call_with(&c, "task_log", json!({"task_id": a})).await;
    let text = log["text"].as_str().unwrap();
    assert!(text.contains("reattached"), "{text}");
    assert_eq!(text.matches("thinking about it.").count(), 1, "old output isn't logged twice: {text}");
    let (_, rb) = call_with(&c, "task_result", json!({"task_id": b, "wait_s": 40})).await;
    assert_eq!(rb["state"], "done", "queued task was started again: {rb}");
    assert_eq!(rb["answer"], "echo: second");

    // Cancel works on a task picked up after a restart.
    let (_, d) = call_with(&c, "run_task", json!({"prompt": "HOLD:60 long", "cwd": cwd, "provider": "one"})).await;
    let d = d["task_id"].as_str().unwrap().to_string();
    for _ in 0..100 {
        if status(&c, &d).await["state"] == "running" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    second.kill().unwrap();
    let _ = second.wait();
    drop(c);
    let mut third = serve(&home);
    wait_health(&base).await;
    let c = connect(&base, &key).await.unwrap();
    for _ in 0..50 {
        if status(&c, &d).await["state"] == "running" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let t = std::time::Instant::now();
    let (ok, v) = call_with(&c, "cancel", json!({"task_id": d})).await;
    assert!(ok, "{v}");
    assert_eq!(status(&c, &d).await["state"], "cancelled");
    assert!(t.elapsed() < Duration::from_secs(10));
    let host_pid: u32 = std::fs::read_to_string(paths.task_dir(&d).join("turn-1").join("host").join("child.pid")).unwrap().trim().parse().unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!relay::host::pid_alive(host_pid), "the agent was stopped");

    third.kill().unwrap();
    let _ = third.wait();
}
