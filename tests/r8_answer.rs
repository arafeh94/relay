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
            ("schemad", answering("schemad", &["--init-tool", "StructuredOutput"], &log)),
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
    let (ok, v) = h.call("ask", json!({"prompt": "hello", "provider": "schemad", "mode": "answer"})).await;
    assert!(ok, "{v}");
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
