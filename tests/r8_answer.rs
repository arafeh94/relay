//! `ask` in mode "answer" (the prompt may hold a stranger's text), and the keys that may do nothing else.

mod common;
use common::*;
use serde_json::{Value, json};

/// `name` with an [answer] command: fake-cli with `flags`, writing its calls to `log`.
fn answering(name: &str, flags: &[&str], log: &std::path::Path) -> String {
    let flags: String = flags.iter().map(|f| format!(", \"{f}\"")).collect();
    let more = format!(
        "[btw]\nargs = [\"--fork\"]\n[agents]\nargs = [\"--agents\"]\n[attach]\nimages = \"stdin-jsonl\"\nfiles = \"inline\"\n\
         [answer]\nrun = ['{}', \"--format\", \"jsonl\", \"--stdin-jsonl\", \"--mode\", \"answer\", \"--tools\", \"\"{flags}]\nenv = {{ ANSWERING = \"yes\" }}\n",
        fake()
    );
    // What `run` turns on must not come along.
    json_provider(name, &["--mcp-config", "agent.json"], &more).replace("[model]", &format!("[env]\nFAKE_LOG = '{}'\n[model]", log.display())).replacen("[env]\n", "[env]\nBOTH = \"1\"\n", 1)
}

async fn harness() -> (H, std::path::PathBuf) {
    let log = tmpdir("answer").join("calls.log");
    let plain = json_provider("plain", &[], "").replace("[model]", &format!("[env]\nFAKE_LOG = '{}'\n[model]", log.display()));
    let h = H::start(
        &[
            ("safe", answering("safe", &[], &log)),
            ("tooled", answering("tooled", &["--init-tool", "Read"], &log)),
            ("served", answering("served", &["--init-mcp", "crew"], &log)),
            ("schemad", answering("schemad", &["--init-tool", "StructuredOutput"], &log).replace("[answer]", "[schema]\nargs = [\"--json-schema\", \"{schema_json}\"]\nresult = \"type=result:structured_output\"\n[answer]")),
            ("plain", plain),
        ],
        "[route.main]\nchain = [\"plain\", \"safe\"]\n[route.none]\nchain = [\"plain\"]\n[route.broken]\nchain = [\"tooled\", \"plain\"]\n",
    )
    .await;
    (h, log)
}

/// How often it was asked something.
fn calls(log: &std::path::Path) -> usize {
    std::fs::read_to_string(log).map_or(0, |t| t.lines().filter(|l| l.contains("--format")).count())
}

#[tokio::test]
async fn answer_runs_its_own_command() {
    let (h, _) = harness().await;
    let (ok, v) = h.call("ask", json!({"prompt": "ARGS", "provider": "safe", "mode": "answer", "model": "m1"})).await;
    assert!(ok && v["mode"] == "answer", "{v}");
    let args: Vec<String> = serde_json::from_str(v["answer"].as_str().unwrap()).unwrap();
    assert_eq!(args, ["--format", "jsonl", "--stdin-jsonl", "--mode", "answer", "--tools", "", "--model", "m1"], "nothing of `run`, and the empty argument is kept");
    let (_, v) = h.call("ask", json!({"prompt": "ENV:ANSWERING", "provider": "safe", "mode": "answer"})).await;
    assert_eq!(v["answer"], "env ANSWERING=yes");
    let (_, v) = h.call("ask", json!({"prompt": "ENV:BOTH", "provider": "safe", "mode": "answer"})).await;
    assert_eq!(v["answer"], "env BOTH=1");
    // Without the mode it runs as ever.
    let (_, v) = h.call("ask", json!({"prompt": "ARGS", "provider": "safe"})).await;
    assert!(v["mode"] == "auto" && v["answer"].as_str().unwrap().contains("agent.json"), "{v}");
    let (_, v) = h.call("ask", json!({"prompt": "ENV:ANSWERING", "provider": "safe"})).await;
    assert_eq!(v["answer"], "env ANSWERING=");
    // The CLI gets no command, whatever the text begins with (fake-cli's echo trims).
    let (ok, v) = h.call("ask", json!({"prompt": "/help me", "provider": "safe", "mode": "answer"})).await;
    assert!(ok && v["answer"] == "echo: /help me", "{v}");

    let (_, v) = h.call("providers", json!({})).await;
    let has = |n: &str| v["providers"].as_array().unwrap().iter().find(|p| p["name"] == n).unwrap()["features"].as_array().unwrap().contains(&json!("answer"));
    assert!(has("safe") && !has("plain"));
}

#[tokio::test]
async fn answer_is_refused_where_it_is_not_defined() {
    let (h, log) = harness().await;
    let (ok, v) = h.call("ask", json!({"prompt": "x", "provider": "plain", "mode": "answer"})).await;
    assert!(!ok && v.as_str().unwrap().starts_with("no_answer_mode: plain"), "{v}");
    let (ok, v) = h.call("ask", json!({"prompt": "x", "route": "none", "mode": "answer"})).await;
    assert!(!ok && v.as_str().unwrap().contains("no_answer_mode: plain"), "{v}");
    assert_eq!(calls(&log), 0, "no CLI was started");
    let (ok, v) = h.call("ask", json!({"prompt": "x", "route": "main", "mode": "answer"})).await;
    assert!(ok && v["provider"] == "safe" && v["mode"] == "answer", "{v}");
    assert!(v["skipped"][0]["reason"].as_str().unwrap().starts_with("no_answer_mode"), "{v}");
    assert_eq!(calls(&log), 1);
    // A failed one falls to nothing looser.
    let (ok, v) = h.call("ask", json!({"prompt": "FAIL", "route": "main", "mode": "answer"})).await;
    assert!(!ok && calls(&log) == 2, "{v}");
}

#[tokio::test]
async fn a_cli_with_tools_is_stopped() {
    let (h, log) = harness().await;
    for (p, what) in [("tooled", "Read"), ("served", "crew")] {
        let (ok, v) = h.call("ask", json!({"prompt": "hello", "provider": p, "mode": "answer"})).await;
        let e = v["error"]["message"].as_str().unwrap();
        assert!(!ok && e.starts_with("not_answer_only") && e.contains(what), "{v}");
        assert_eq!(v["answer"], "", "{v}");
    }
    let (ok, v) = h.call("ask", json!({"prompt": "TOOL", "provider": "safe", "mode": "answer"})).await;
    assert!(!ok && v["error"]["message"].as_str().unwrap().contains("used a tool"), "{v}");
    let before = calls(&log);
    let (ok, v) = h.call("ask", json!({"prompt": "hello", "route": "broken", "mode": "answer"})).await;
    assert!(!ok && v.as_str().unwrap().contains("no_answer_mode: plain") && calls(&log) == before + 1, "{v}");
    // The tool a schema'd answer is given with, and only then.
    let schema = json!({"type": "object", "properties": {"name": {"type": "string"}}, "required": ["name"]});
    let (ok, v) = h.call("ask", json!({"prompt": "SCHEMA_GOOD", "provider": "schemad", "mode": "answer", "schema": schema})).await;
    assert!(ok && v["json"]["name"] == "relay", "{v}");
    let (ok, v) = h.call("ask", json!({"prompt": "hello", "provider": "schemad", "mode": "answer"})).await;
    assert!(!ok && v["error"]["message"].as_str().unwrap().contains("StructuredOutput"), "{v}");
}

#[tokio::test]
async fn a_cli_that_does_not_say_what_it_has_is_stopped() {
    let log = tmpdir("answer").join("calls.log");
    let text = text_provider("text", &[], &format!("[answer]\nrun = ['{}', \"--format\", \"text\"]", fake()));
    let h = H::start(&[("silent", answering("silent", &["--no-init"], &log)), ("vague", answering("vague", &["--init-bare"], &log)), ("text", text)], "").await;
    for p in ["silent", "vague", "text"] {
        let (ok, v) = h.call("ask", json!({"prompt": "hello", "provider": p, "mode": "answer"})).await;
        let e = v["error"]["message"].as_str().unwrap();
        assert!(!ok && e.starts_with("not_answer_only") && e.contains("which tools") && v["answer"] == "", "{p}: {v}");
    }
    // Why it failed is still told.
    let (_, v) = h.call("ask", json!({"prompt": "FAIL", "provider": "vague", "mode": "answer"})).await;
    assert!(v["error"]["message"].as_str().unwrap().contains("which tools"), "{v}");
}

/// The process whose id is in `f`, once it is there, and until it is gone: how long that took.
async fn gone(f: &std::path::Path) -> std::time::Duration {
    let start = std::time::Instant::now();
    let pid = std::fs::read_to_string(f).unwrap();
    while std::process::Command::new("tasklist").args(["/fi", &format!("PID eq {pid}"), "/nh"]).output().is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("fake-cli")) {
        assert!(start.elapsed().as_secs() < 10, "{pid} still runs");
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    start.elapsed()
}

#[cfg(windows)]
#[tokio::test(flavor = "multi_thread")]
async fn it_stops_when_the_caller_is_gone() {
    let (h, _) = harness().await;
    let http = reqwest::Client::new();
    let post = |session: Option<&str>, body: Value| {
        let mut r = http.post(format!("{}/mcp", h.base)).bearer_auth(&h.key).header("accept", "application/json, text/event-stream").json(&body);
        if let Some(s) = session {
            r = r.header("mcp-session-id", s).header("mcp-protocol-version", "2025-06-18");
        }
        r.send()
    };
    let init = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}});
    let r = post(None, init).await.unwrap();
    let session = r.headers()["mcp-session-id"].to_str().unwrap().to_string();
    let _ = r.text().await;
    let _ = post(Some(&session), json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).await;
    let dir = tmpdir("gone");
    let ask = |n: i64, mode: &str| json!({"jsonrpc": "2.0", "id": n, "method": "tools/call", "params": {"name": "ask", "arguments": {"prompt": format!("PIDFILE:{}", dir.join(n.to_string()).display()), "provider": "safe", "mode": mode}}});
    let started = |n: i64| {
        let f = dir.join(n.to_string());
        async move {
            while std::fs::read_to_string(&f).unwrap_or_default().is_empty() {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            f
        }
    };
    let (answer, work) = (post(Some(&session), ask(2, "answer")).await.unwrap(), post(Some(&session), ask(3, "auto")).await.unwrap());
    let (f, other) = (started(2).await, started(3).await);
    drop((answer, work));
    println!("gone after {:?}", gone(&f).await);
    // The other modes go on, as ever: their caller may come back.
    let pid = std::fs::read_to_string(&other).unwrap();
    let list = std::process::Command::new("tasklist").args(["/fi", &format!("PID eq {pid}"), "/nh"]).output().unwrap();
    assert!(String::from_utf8_lossy(&list.stdout).contains("fake-cli"));
    let _ = post(Some(&session), json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 3}})).await;
    gone(&other).await;
    assert_eq!(rows(&h, "SELECT error FROM calls WHERE ok = 0 ORDER BY id LIMIT 1"), ["cancelled"]);
    assert!(rows(&h, "SELECT reason FROM bench").is_empty());
}

#[tokio::test]
async fn an_answer_has_its_own_time_in_all() {
    let log = tmpdir("answer").join("calls.log");
    let h = H::start(&[("quick", answering("quick", &[], &log).replace("[answer]\n", "[answer]\ntimeout_s = 2\n"))], "").await;
    // It keeps writing: that doesn't give it more time here.
    let start = std::time::Instant::now();
    let (ok, v) = h.call("ask", json!({"prompt": "DRIP:300", "provider": "quick", "mode": "answer"})).await;
    assert!(!ok && v["error"]["kind"] == "timeout" && v["error"]["message"] == "took longer than 2s", "{v}");
    assert!(start.elapsed().as_secs_f32() < 5.0);
    assert!(rows(&h, "SELECT reason FROM bench").is_empty());
}

#[tokio::test]
async fn signed_out_is_said_and_remembered() {
    let log = tmpdir("answer").join("calls.log");
    let out = log.with_file_name("out");
    let p = answering("safe", &[], &log).replacen("[env]\n", &format!("[env]\nFAKE_AUTH_OUT = '{}'\n", out.display()), 1).replace("[answer]\n", "[answer]\nsigned_out = [\"not logged in\"]\n");
    let h = H::start(&[("safe", p)], "").await;
    let state = || async { h.call("providers", json!({})).await.1["providers"][0]["auth"]["state"].as_str().unwrap().to_string() };
    let ask = |t: &'static str| h.call("ask", json!({"prompt": t, "provider": "safe", "mode": "answer"}));
    let said = "not signed in (sign in with: fake login)";
    assert_eq!(state().await, "signed_in");
    std::fs::write(&out, "").unwrap();
    let (ok, v) = ask("FAIL").await;
    assert!(!ok && v["error"]["kind"] == "auth" && v["error"]["message"] == said, "{v}");
    assert_eq!(state().await, "signed_out");

    // Its own command still says yes, but the CLI says no.
    std::fs::remove_file(&out).unwrap();
    assert_eq!(ask("FAIL").await.1["error"]["kind"], "error");
    assert_eq!(state().await, "signed_in");
    let (_, v) = ask("NO_LOGIN").await;
    assert!(v["error"]["kind"] == "auth" && v["error"]["message"] == said, "{v}");
    assert_eq!(state().await, "signed_out");
    // Not when only the model wrote it.
    assert_eq!(ask("WRITE_THEN_FAIL not logged in").await.1["error"]["kind"], "error");
    assert_eq!(state().await, "signed_in");
    assert_eq!(rows(&h, "SELECT error FROM calls"), ["auth", "error", "auth", "error"]);
    assert!(rows(&h, "SELECT reason FROM bench").is_empty());
}

fn rows(h: &H, q: &str) -> Vec<String> {
    h.app.db.with(|c| c.prepare(q)?.query_map([], |r| r.get(0))?.collect()).unwrap()
}

#[tokio::test]
async fn a_failed_question_leaves_no_text_and_no_bench() {
    let log = tmpdir("answer").join("calls.log");
    let schemad = answering("schemad", &[], &log).replace("[answer]", "[schema]\nargs = [\"--json-schema\", \"{schema_json}\"]\n[answer]");
    let h = H::start(&[("safe", answering("safe", &[], &log)), ("schemad", schemad)], "[route.main]\nchain = [\"safe\"]\n[route.two]\nchain = [\"schemad\"]\n").await;
    let schema = json!({"type": "object", "properties": {"formal": {"type": "string"}}, "required": ["formal"]});
    let (ok, v) = h.call("ask", json!({"prompt": "PRIVATE_WORDS", "provider": "schemad", "mode": "answer", "schema": schema})).await;
    assert!(!ok && v["error"]["message"].as_str().unwrap().contains("after 1 retry"), "{v}");
    assert_eq!(calls(&log), 2, "one question is asked twice at most");
    assert!(!h.call("ask", json!({"prompt": "FAIL PRIVATE_WORDS", "provider": "safe", "mode": "answer"})).await.0);
    assert_eq!(rows(&h, "SELECT error FROM calls"), ["error", "error"]);
    assert!(rows(&h, "SELECT reason FROM bench").is_empty());
    // Other work goes on, with its error and its bench as ever.
    for route in ["main", "two"] {
        let (ok, v) = h.call("ask", json!({"prompt": "my own", "route": route})).await;
        assert!(ok, "{v}");
    }
    assert!(!h.call("ask", json!({"prompt": "FAIL", "provider": "safe"})).await.0);
    assert_eq!(rows(&h, "SELECT error FROM calls WHERE ok = 0").last().unwrap(), "error: boom");
    assert_eq!(rows(&h, "SELECT reason FROM bench"), ["error: boom"]);
    let before = calls(&log);
    assert!(!h.call("ask", json!({"prompt": "PRIVATE_WORDS", "provider": "schemad", "schema": schema})).await.0);
    assert_eq!(calls(&log), before + 3);

    // Words about a limit in what the model wrote are none.
    h.app.db.bench_clear("safe", None).unwrap();
    let (ok, v) = h.call("ask", json!({"prompt": "WRITE_THEN_FAIL usage limit reached, resets in 90h", "provider": "safe", "mode": "answer"})).await;
    assert!(!ok && v["error"]["kind"] == "error", "{v}");
    assert!(rows(&h, "SELECT reason FROM bench WHERE provider = 'safe'").is_empty());

    // A limit is one for everybody. What is kept of it is no text either.
    assert!(!h.call("ask", json!({"prompt": "LIMIT PRIVATE_WORDS", "provider": "safe", "mode": "answer"})).await.0);
    assert_eq!(rows(&h, "SELECT error FROM calls WHERE ok = 0").last().unwrap(), "limit");
    assert!(rows(&h, "SELECT reason FROM bench WHERE provider = 'safe'").iter().all(|r| r.starts_with("limit: in mode")));
    let mut files = vec![h.dir.clone()];
    while let Some(d) = files.pop() {
        for f in std::fs::read_dir(d).unwrap().flatten().map(|f| f.path()) {
            if f.is_dir() {
                files.push(f);
            } else if !f.extension().is_some_and(|e| e == "db-shm") {
                let found = String::from_utf8_lossy(&std::fs::read(&f).unwrap()).contains("LIMIT PRIVATE_WORDS");
                assert!(!found, "{}", f.display());
            }
        }
    }
}

#[tokio::test]
async fn its_cli_is_checked_before_it_is_used_and_after_an_update() {
    let log = tmpdir("answer").join("calls.log");
    let version = log.with_file_name("version.txt");
    std::fs::write(&version, "1.0").unwrap();
    let v_arg = version.to_string_lossy().replace('\\', "/");
    let with = |name: &str, flags: &[&str]| answering(name, &[flags, &["--init-version", &v_arg]].concat(), &log).replace("ANSWERING = \"yes\" }", "ANSWERING = \"yes\" }\ncheck = { CHECK_URL = \"{check_url}\" }");
    let h = H::start(&[("good", with("good", &[])), ("reader", with("reader", &["--reads-mentions"])), ("minded", with("minded", &["--reads-memory"])), ("deaf", with("deaf", &[]).replace("CHECK_URL", "OTHER"))], "[route.main]\nchain = [\"reader\", \"good\"]\n").await;
    let ask = |p: &'static str| h.call("ask", json!({"prompt": "hello", "provider": p, "mode": "answer"}));
    let (ok, v) = ask("good").await;
    assert!(ok && v["answer"] == "echo: hello", "{v}");
    assert_eq!(calls(&log), 2, "the check, then the question");
    assert!(ask("good").await.0);
    assert_eq!(calls(&log), 3, "checked once");

    for (p, why) in [("reader", "a file that the prompt only names"), ("minded", "CLAUDE.md"), ("deaf", "didn't ask the address")] {
        let before = calls(&log);
        for _ in 0..2 {
            let (ok, v) = ask(p).await;
            assert!(!ok && v.as_str().unwrap().starts_with("answer_check_failed") && v.as_str().unwrap().contains(why), "{v}");
        }
        assert_eq!(calls(&log), before + 1, "never asked the question, nor checked again at once");
        // Its other modes are as they were.
        assert!(h.call("ask", json!({"prompt": "hello", "provider": p})).await.0);
    }
    let (ok, v) = h.call("ask", json!({"prompt": "hello", "route": "main", "mode": "answer"})).await;
    assert!(ok && v["provider"] == "good" && v["skipped"][0]["reason"].as_str().unwrap().starts_with("answer_check_failed"), "{v}");

    // An update Relay can't see on the disk: the version it tells is another one.
    std::fs::write(&version, "1.1").unwrap();
    let (ok, v) = ask("good").await;
    assert!(!ok && v["error"]["message"].as_str().unwrap().contains("version 1.1 and Relay had checked 1.0"), "{v}");
    let before = calls(&log);
    assert!(ask("good").await.0);
    assert_eq!(calls(&log), before + 2, "checked again");
    // One it can: the provider's file, or the program.
    let file = h.app.paths.providers().join("good.toml");
    std::fs::write(&file, std::fs::read_to_string(&file).unwrap().replace("\"--mode\", \"answer\"", "\"--mode\", \"answer\", \"--reads-mentions\"")).unwrap();
    let (ok, v) = ask("good").await;
    assert!(!ok && v.as_str().unwrap().starts_with("answer_check_failed"), "{v}");
    assert!(std::fs::read_dir(h.app.paths.tasks()).unwrap().flatten().all(|d| !d.file_name().to_string_lossy().starts_with("check-")), "cleaned up");
}

#[tokio::test]
async fn answer_goes_with_nothing_that_gives_more() {
    let (h, log) = harness().await;
    let dir = tmpdir("cwd");
    for (k, x) in [
        ("cwd", json!(dir)),
        ("session", json!("sess-1")),
        ("btw", json!("sess-1")),
        ("agents", json!(2)),
        ("team", json!([{"name": "Maya", "role": "Reader"}])),
        ("questions", json!(true)),
        ("isolate", json!(true)),
        ("job", json!("12345678-a")),
    ] {
        let mut a = json!({"prompt": "x", "provider": "safe", "mode": " Answer"});
        a[k] = x;
        let (ok, v) = h.call("ask", a).await;
        assert!(!ok && v.as_str().unwrap().contains(&format!("`{k}`")), "{k}: {v}");
    }
    let (ok, v) = h.call("run_task", json!({"prompt": "x", "cwd": dir, "provider": "safe", "mode": "answer"})).await;
    assert!(!ok && v.as_str().unwrap().contains("only for a plain `ask`"), "{v}");
    let team = json!([{"name": "Maya", "role": "Reader", "mode": "answer"}]);
    assert!(!h.call("ask", json!({"prompt": "x", "provider": "safe", "team": team})).await.0);
    assert_eq!(calls(&log), 0);
    // Relay reads what is attached: the model needs no tool for it.
    let (txt, png) = (dir.join("a.txt"), dir.join("a.png"));
    std::fs::write(&txt, "inside").unwrap();
    std::fs::write(&png, "x").unwrap();
    let (ok, v) = h.call("ask", json!({"prompt": "see", "provider": "safe", "mode": "answer", "attachments": [{"path": txt}, {"path": png}]})).await;
    let a = v["answer"].as_str().unwrap_or_default();
    assert!(ok && a.contains("inside") && a.contains("images:1"), "{v}");
}

#[tokio::test]
async fn an_answer_only_key_does_nothing_else() {
    let (h, log) = harness().await;
    let key = relay::install::new_key();
    h.app.db.add_key("my-apps", &key, relay::server::ANSWER_KEY, None).unwrap();
    let c = connect(&h.base, &key).await.unwrap();
    let tools: Vec<String> = c.list_all_tools().await.unwrap().iter().map(|t| t.name.to_string()).collect();
    assert_eq!(tools, ["ask"]);
    // Every other tool is refused, by name, listed or not.
    for t in h.client.list_all_tools().await.unwrap().iter().map(|t| t.name.to_string()).chain(["assign".into()]).filter(|t| t != "ask") {
        let r = c.call_tool(rmcp::model::CallToolRequestParams::new(t.clone()).with_arguments(Default::default())).await;
        assert!(r.unwrap_err().to_string().contains("not for this key"), "{t}");
    }
    let (ok, v) = call_with(&c, "ask", json!({"prompt": "hi", "provider": "safe"})).await;
    assert!(ok && v["mode"] == "answer" && v["answer"] == "echo: hi", "the mode is its default: {v}");
    let before = calls(&log);
    for mode in ["readonly", "ask", "auto", "allow"] {
        let (ok, v) = call_with(&c, "ask", json!({"prompt": "hi", "provider": "safe", "mode": mode})).await;
        assert!(!ok && v.as_str().unwrap().contains("may only ask"), "{v}");
    }
    assert!(!call_with(&c, "ask", json!({"prompt": "hi", "provider": "plain"})).await.0);
    assert!(!call_with(&c, "ask", json!({"prompt": "hi", "provider": "safe", "job": "12345678-a"})).await.0);
    let file = tmpdir("private").join("a.txt");
    std::fs::write(&file, "private").unwrap();
    let (ok, v) = call_with(&c, "ask", json!({"prompt": "hi", "provider": "safe", "attachments": [{"path": file}]})).await;
    assert!(!ok && v.as_str().unwrap().contains("can't attach"), "{v}");
    let both = json!({"path": file, "data": "x", "media_type": "image/png"});
    assert!(!call_with(&c, "ask", json!({"prompt": "hi", "provider": "safe", "attachments": [both]})).await.0);
    assert_eq!(calls(&log), before);

    // A picture it carries itself, bigger than rmcp's own limit for a request.
    let png = |n: usize| {
        let b = [b"\x89PNG\r\n\x1a\n".to_vec(), vec![0; n]].concat();
        json!({"data": base64::Engine::encode(&base64::engine::general_purpose::STANDARD, b), "media_type": "image/png"})
    };
    let (ok, v) = call_with(&c, "ask", json!({"prompt": "see", "provider": "safe", "attachments": [png(10), png(4 << 20)]})).await;
    assert!(ok && v["answer"] == "echo: see images:2", "{v}");
    let before = calls(&log);
    let (ok, v) = call_with(&c, "ask", json!({"prompt": "see", "provider": "safe", "attachments": [png(6 << 20)]})).await;
    assert!(!ok && v.as_str().unwrap().contains("over 5 MB") && calls(&log) == before, "{v}");
    let (ok, v) = h.call("run_task", json!({"prompt": "see", "cwd": file.parent(), "provider": "safe", "attachments": [png(10)]})).await;
    assert!(!ok && v.as_str().unwrap().contains("only for a plain `ask`"), "{v}");

    let http = reqwest::Client::new();
    let status = |r: reqwest::RequestBuilder| async { r.bearer_auth(&key).send().await.unwrap().status().as_u16() };
    assert_eq!(status(http.get(format!("{}/events", h.base))).await, 403);
    assert_eq!(status(http.get(format!("{}/events?task=x", h.base))).await, 403);
    assert_eq!(status(http.post(format!("{}/admin/restart?force=1", h.base))).await, 403);

    // In a session a full key opened, the key of the request is what counts.
    let post = |key: String, session: Option<String>, body: Value| {
        let mut r = http.post(format!("{}/mcp", h.base)).bearer_auth(key).header("accept", "application/json, text/event-stream").json(&body);
        if let Some(s) = session {
            r = r.header("mcp-session-id", s).header("mcp-protocol-version", "2025-06-18");
        }
        r.send()
    };
    let init = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}});
    let r = post(h.key.clone(), None, init).await.unwrap();
    let session = r.headers()["mcp-session-id"].to_str().unwrap().to_string();
    let _ = r.text().await;
    let _ = post(h.key.clone(), Some(session.clone()), json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).await;
    let list = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "tasks", "arguments": {}}});
    let t = post(key.clone(), Some(session), list).await.unwrap().text().await.unwrap();
    assert!(t.contains("not for this key"), "{t}");

    // It is listed and revoked like the others.
    assert!(h.app.db.list_keys().unwrap().iter().any(|(n, k, _)| n == "my-apps" && k == relay::server::ANSWER_KEY));
    assert_eq!(h.app.db.revoke_client_key("my-apps").unwrap(), 1);
    assert!(connect(&h.base, &key).await.is_err());
}

/// One that doesn't say what tools it has, as Codex: its own list of models is changed, and the check vouches for it.
fn items(name: &str, set: &str, flags: &[&str], more: &str) -> String {
    let flags: String = flags.iter().map(|f| format!(", \"{f}\"")).collect();
    let fake = fake();
    format!(
        r#"name = "{name}"
run = ['{fake}', "--format", "items", "--stdin", "{{args}}"]
prompt = "stdin"
[model]
args = ["--model", "{{model}}"]
default = "m1"
[output]
format = "jsonl"
done = "type=turn.completed"
text = "item.type=agent_message:item.text"
[attach]
images = "args"
image_args = ["--picture", "{{path}}"]
[answer]
run = ['{fake}', "--format", "items", "--stdin", "--catalog", "{{catalog}}"{flags}, "{{args}}"]
catalog = {{ run = ['{fake}', "catalog"], models = "models[].slug", set = '{set}' }}
check_args = ["--api", "{{check_url}}/v1"]
events = ["type=thread.started", "type=turn.completed", "item.type=agent_message"]
images = true
{more}
"#
    )
}

#[tokio::test]
async fn one_that_never_says_its_tools_is_vouched_for_by_the_check() {
    let dir = tmpdir("answer-adds");
    let own = dir.join("AGENTS.md");
    let adds = format!("adds = [\"${{RELAY_TEST_NOWHERE:-{}}}/AGENTS.md\"]", dir.to_string_lossy().replace('\\', "/"));
    let none = r#"{"tool": null}"#;
    let h = H::start(&[("good", items("good", none, &[], &adds)), ("armed", items("armed", "{}", &[], "")), ("wordy", items("wordy", none, &["--wordy"], ""))], "").await;
    let ask = |p: &str, m: &str, prompt: &str| h.call("ask", json!({"prompt": prompt, "provider": p, "model": m, "mode": "answer"}));
    for m in ["m1", "m2"] {
        let (ok, v) = ask("good", m, "hello").await;
        assert!(ok && v["answer"] == "echo: hello", "{v}");
    }
    let lists: Vec<Value> = std::fs::read_dir(h.app.paths.catalogs()).unwrap().flatten().map(|f| serde_json::from_str(&std::fs::read_to_string(f.path()).unwrap()).unwrap()).collect();
    assert!(lists.len() == 2 && lists.iter().all(|l| l["models"].as_array().unwrap().len() == 1 && l["models"][0]["tool"].is_null()), "{lists:?}");
    for (p, m, why) in [("armed", "m1", "gives the model tools"), ("wordy", "m1", "more than the prompt"), ("good", "m9", "doesn't know m9")] {
        let (ok, v) = ask(p, m, "hello").await;
        assert!(!ok && v.as_str().unwrap().starts_with("answer_check_failed") && v.as_str().unwrap().contains(why), "{v}");
    }
    // It does something else than answer: stopped at once.
    let start = std::time::Instant::now();
    let (ok, v) = ask("good", "m1", "TOOL").await;
    let e = v["error"]["message"].as_str().unwrap();
    assert!(!ok && e.starts_with("not_answer_only") && e.contains("command_execution") && start.elapsed().as_secs() < 15, "{v}");

    // A picture goes by its name alone, not with the user's folder.
    let png = dir.join("holiday.png");
    std::fs::write(&png, b"\x89PNG\r\n\x1a\n1234").unwrap();
    let (ok, v) = h.call("ask", json!({"prompt": "x", "provider": "good", "model": "m1", "mode": "answer", "attachments": [{"path": png}]})).await;
    assert!(ok && v["answer"] == "picture attached-1.png 12", "{v}");

    // A file that no option of it leaves out.
    std::fs::write(&own, "mine").unwrap();
    let (ok, v) = ask("good", "m1", "hello").await;
    assert!(!ok && v.as_str().unwrap().contains("AGENTS.md"), "{v}");
    std::fs::remove_file(&own).unwrap();
    assert!(ask("good", "m1", "hello").await.0);

    // The list was changed behind Relay's back: made and checked anew.
    for f in std::fs::read_dir(h.app.paths.catalogs()).unwrap().flatten() {
        std::fs::write(f.path(), r#"{"models": [{"slug": "m1", "tool": "shell"}]}"#).unwrap();
    }
    assert!(ask("good", "m1", "hello").await.0);
    // Without a check nothing vouches for it.
    let unchecked = items("good", none, &[], "").replace("check_args = [\"--api\", \"{check_url}/v1\"]\n", "");
    assert!(relay::provider::parse_provider(&unchecked, None).is_err());
}
