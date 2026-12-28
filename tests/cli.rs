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

#[tokio::test(flavor = "multi_thread")]
async fn apps_changes_who_answers_apps() {
    let safe = |n: &str| {
        let more = format!("[answer]\nrun = ['{}', \"--format\", \"jsonl\", \"--stdin-jsonl\", \"--mode\", \"answer\"]\n", fake());
        json_provider(n, &[], &more).replacen("[models]\n", "[models]\nstatic = [\"m1\", \"m2\"]\n", 1)
    };
    let routes = "# mine\r\n[route.main] # first\r\nchain = [\"plain\"]\r\n";
    let h = H::start(&[("safe", safe("safe")), ("plain", json_provider("plain", &[], "").replacen("[models]\n", "[models]\nstatic = [\"p1\"]\n", 1))], routes).await;
    wire(&h);
    let file = h.app.paths.routes_toml();
    let text = || std::fs::read_to_string(&file).unwrap();

    let o = relay(&h, &["apps"]).await;
    assert!(o.ok && o.stdout.starts_with("Apps have no model yet") && o.stdout.contains("  safe:m1\n") && o.stdout.contains("  plain:p1  (full key)\n") && o.stdout.contains("no answer-only mode"), "{}{}", o.stdout, o.stderr);
    assert_eq!(text(), routes, "looking changes nothing");

    let asked = async |h: &H| h.call("ask", serde_json::json!({"prompt": "ARGS", "route": "apps", "mode": "answer"})).await.1;
    for m in ["m2", "m1"] {
        let o = relay(&h, &["apps", &format!("safe:{m}")]).await;
        assert!(o.ok && o.stdout.contains(&format!("safe:{m}")), "{}{}", o.stdout, o.stderr);
        assert!(text().starts_with(routes), "{}", text());
        let v = asked(&h).await;
        assert!(v["model"] == m && v["provider"] == "safe" && v["mode"] == "answer", "the next question, without a restart: {v}");
    }
    let o = relay(&h, &["apps"]).await;
    assert!(o.stdout.contains("safe:m1  (now)"), "{}", o.stdout);
    let o = relay(&h, &["--json", "apps", "safe:m2"]).await;
    let v: serde_json::Value = serde_json::from_str(&o.stdout).unwrap();
    assert!(v["chain"][0] == "safe:m2" && v["changed"] == true && v["models"].as_array().unwrap().iter().any(|m| m["model"] == "m1"), "{v}");

    let before = text();
    for (bad, why) in [("safe:nope", "has no model 'nope'"), ("nobody:m1", "no provider 'nobody'"), ("plain:m1", "has no model 'm1'"), ("safe", "give provider:model"), ("safe:", "give provider:model"), ("safe:*", "has no model"), ("2", "give provider:model")] {
        let o = relay(&h, &["apps", bad]).await;
        assert!(!o.ok && o.stderr.starts_with("relay: ") && o.stderr.contains(why), "{bad}: {}{}", o.stdout, o.stderr);
        assert_eq!(text(), before, "{bad}");
    }
    // One without the mode "answer" can be chosen too: a full key asks it in another mode, "answer" stays refused.
    let o = relay(&h, &["apps", "plain:p1"]).await;
    assert!(o.ok && o.stdout.contains("no answer-only mode"), "{}{}", o.stdout, o.stderr);
    let v = h.call("ask", serde_json::json!({"prompt": "hi", "route": "apps", "mode": "readonly"})).await.1;
    assert!(v["provider"] == "plain" && v["model"] == "p1", "{v}");
    let (ok, v) = h.call("ask", serde_json::json!({"prompt": "hi", "route": "apps", "mode": "answer"})).await;
    assert!(!ok && v.as_str().unwrap().contains("no_answer_mode: plain"), "{v}");
    let v: serde_json::Value = serde_json::from_str(&relay(&h, &["--json", "apps"]).await.stdout).unwrap();
    let can = |m: &str| v["models"].as_array().unwrap().iter().find(|x| x["model"] == m).unwrap()["answer"].clone();
    assert!(can("p1") == false && can("m1") == true, "{v}");
    // Two at once: one of them, whole.
    let (a, b) = tokio::join!(relay(&h, &["apps", "safe:m1"]), relay(&h, &["apps", "safe:m2"]));
    assert!(a.ok && b.ok && text().starts_with(routes) && text().matches("[route.apps]").count() == 1, "{}", text());

    std::fs::write(&file, "[route.apps\n").unwrap();
    let o = relay(&h, &["apps", "safe:m1"]).await;
    assert!(!o.ok && o.stderr.contains("is broken") && text() == "[route.apps\n", "{}", o.stderr);
    std::fs::remove_file(&file).unwrap();
    let o = relay(&h, &["apps", "safe:m1"]).await;
    assert!(o.ok && text().contains("[route.quick]") && asked(&h).await["model"] == "m1", "{}{}", o.stdout, o.stderr);
}

/// An agent or a script starts it with an input that is open, says nothing and never ends.
#[tokio::test(flavor = "multi_thread")]
async fn an_input_that_never_ends_is_an_error() {
    use std::io::Write;
    use std::process::Stdio;
    let h = H::start(&[("fj", json_provider("fj", &[], ""))], "[route.main]\nchain = [\"fj\"]\n").await;
    wire(&h);
    let start = |wait: &str, args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_relay"))
            .args(args)
            .env("RELAY_HOME", &h.dir)
            .env("RELAY_INPUT_WAIT_S", wait)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let begun = std::time::Instant::now();
    for args in [["ask", "-r", "main", "ready"], ["ask", "-p", "fj", "ready"], ["run", "-p", "fj", "ready"]] {
        let mut c = start("1", &args);
        let open = c.stdin.take();
        let o = tokio::task::spawn_blocking(move || c.wait_with_output().unwrap()).await.unwrap();
        let e = String::from_utf8_lossy(&o.stderr).to_string();
        assert!(!o.status.success() && e.starts_with("relay: the piped input was silent for 1s") && o.stdout.is_empty(), "{args:?}: {e}");
        drop(open);
    }
    assert!(begun.elapsed().as_secs() < 30);
    // A slow one is waited for, and all of it is asked.
    let mut c = start("20", &["ask", "-p", "fj", "review"]);
    let mut pipe = c.stdin.take().unwrap();
    for part in ["one ", "two"] {
        tokio::time::sleep(std::time::Duration::from_millis(1700)).await;
        pipe.write_all(part.as_bytes()).unwrap();
    }
    drop(pipe);
    let o = tokio::task::spawn_blocking(move || c.wait_with_output().unwrap()).await.unwrap();
    let out = String::from_utf8_lossy(&o.stdout).to_string();
    assert!(o.status.success() && out.contains("review") && out.contains("one two"), "{out}{}", String::from_utf8_lossy(&o.stderr));
}
