//! The terminal commands (`relay ask`, `run`, `continue`, `tasks` ...) against a
//! running service: the real binary, pointed at the test data folder.

mod common;
use common::*;
use std::process::Command;

struct Out {
    ok: bool,
    stdout: String,
    stderr: String,
}

/// Point the data folder at the running test service, as `relay install` would.
fn wire(h: &H) {
    let port = h.base.rsplit(':').next().unwrap();
    std::fs::write(h.app.paths.relay_toml(), format!("port = {port}\ndefault_route = \"main\"\n")).unwrap();
    std::fs::write(h.app.paths.stdio_key(), &h.key).unwrap();
}

async fn relay(h: &H, args: &[&str]) -> Out {
    let dir = h.dir.clone();
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    tokio::task::spawn_blocking(move || {
        let o = Command::new(env!("CARGO_BIN_EXE_relay")).args(&args).env("RELAY_HOME", &dir).output().unwrap();
        Out { ok: o.status.success(), stdout: String::from_utf8_lossy(&o.stdout).into(), stderr: String::from_utf8_lossy(&o.stderr).into() }
    })
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn ask_run_continue_tasks() {
    let h = H::start(&[("fj", json_provider("fj", &[], ""))], "").await;
    wire(&h);

    let o = relay(&h, &["ask", "-p", "fj", "hello", "there"]).await;
    assert!(o.ok, "{}{}", o.stdout, o.stderr);
    // What streamed (fake-cli writes a "thinking" line first), then the answer.
    assert!(o.stdout.starts_with("thinking about it.") && o.stdout.trim_end().ends_with("echo: hello there"), "{}", o.stdout);
    assert!(o.stderr.contains("fj"), "footer names the provider: {}", o.stderr);

    let o = relay(&h, &["providers"]).await;
    assert!(o.ok && o.stdout.contains("fj") && o.stdout.contains("ready"), "{}", o.stdout);

    // A followed task, then one more turn in the same session.
    let cwd = tmpdir("cli-run");
    let o = relay(&h, &["run", "-p", "fj", "--cwd", cwd.to_str().unwrap(), "-f", "first", "turn"]).await;
    assert!(o.ok, "{}{}", o.stdout, o.stderr);
    assert!(o.stdout.contains("echo: first turn"), "{}", o.stdout);
    assert_eq!(o.stdout.matches("echo: first turn").count(), 1, "the answer is shown once: {}", o.stdout);
    let id = o.stderr.split_whitespace().nth(1).unwrap().to_string();
    assert!(o.stderr.contains(&format!("relay continue {id}")), "{}", o.stderr);

    let o = relay(&h, &["continue", &id, "ARGS"]).await;
    assert!(o.ok, "{}{}", o.stdout, o.stderr);
    assert!(o.stdout.contains("--resume"), "continues the session: {}", o.stdout);
    assert!(!o.stdout.contains("echo: first turn"), "only the new turn's output: {}", o.stdout);

    let o = relay(&h, &["tasks"]).await;
    assert!(o.ok && o.stdout.contains(&id) && o.stdout.contains("done"), "{}", o.stdout);
    let o = relay(&h, &["status", &id]).await;
    assert!(o.ok && o.stdout.contains("turns     2"), "{}", o.stdout);
    let o = relay(&h, &["--json", "result", &id]).await;
    let v: serde_json::Value = serde_json::from_str(&o.stdout).unwrap();
    assert_eq!(v["task_id"], id.as_str());

    let o = relay(&h, &["status", "nope"]).await;
    assert!(!o.ok && o.stderr.starts_with("relay: "), "{}", o.stderr);
}
