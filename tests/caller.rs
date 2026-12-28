//! What a caller brings with its own request: MCP servers, fewer tools, a clean run.

mod common;
use common::*;
use serde_json::{Value, json};
use std::path::Path;

const KEY: &str = "caller-key-0123456789";

const CALLER: &str = r#"
[needs_input]
mode = "permission-prompt-tool"
args = ["--approve", "x", "--mcp-config", "{relay_mcp_config}"]
[agents]
team = ["--mcp-config", "{relay_mcp_config}"]
[caller]
mcp = ["--caller-mcp", "{path}"]
allow = "--allow"
deny = "--deny"
tools = "--tools"
clean = ["--clean"]
"#;

fn servers() -> Value {
    json!({"mine": {"url": "http://127.0.0.1:9/mcp", "headers": {"Authorization": format!("Bearer {KEY}")}, "modes": ["auto"], "allow": ["find"]},
           "look": {"url": "http://127.0.0.1:9/look", "headers": {"X-Key": KEY}, "modes": ["readonly"], "allow": true}})
}

/// Files under `dir` with the key in them.
fn with_key(dir: &Path) -> Vec<String> {
    let mut all = vec![];
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if e.path().is_dir() {
            all.extend(with_key(&e.path()));
        } else if std::fs::read(e.path()).is_ok_and(|b| b.windows(KEY.len()).any(|w| w == KEY.as_bytes())) {
            all.push(e.file_name().to_string_lossy().into_owned());
        }
    }
    all.sort();
    all
}

async fn start() -> H {
    H::start(&[("full", json_provider("full", &[], CALLER)), ("plain", json_provider("plain", &[], ""))], "[route.main]\nchain = [\"plain\", \"full\"]\n").await
}

async fn done(h: &H, v: &Value) -> Value {
    h.call("task_result", json!({"task_id": v["task_id"], "wait_s": 30})).await.1
}

#[tokio::test(flavor = "multi_thread")]
async fn an_ask_brings_its_own_and_nothing_stays() {
    let h = start().await;
    let (ok, v) = h.call("ask", json!({"provider": "full", "prompt": "ARGS", "mcp_servers": servers(), "clean": true, "tools": ["Read"]})).await;
    assert!(ok, "{v}");
    let args = v["answer"].as_str().unwrap();
    assert!(args.contains("--caller-mcp") && args.contains("caller-mcp.json") && args.contains("mcp__mine__find") && args.contains("--clean") && !args.contains("look"), "{args}");
    assert!(!args.contains(KEY));
    assert_eq!((&v["mcp_servers"], &v["tools"], &v["clean"]), (&json!(["mine"]), &json!(["Read"]), &json!(true)));
    let (_, v) = h.call("ask", json!({"provider": "full", "prompt": "ARGS", "mode": "readonly", "mcp_servers": servers()})).await;
    assert_eq!(v["mcp_servers"], json!(["look"]));
    // Another app's request has none of it.
    let (_, v) = h.call("ask", json!({"provider": "full", "prompt": "ARGS"})).await;
    assert!(!v["answer"].as_str().unwrap().contains("caller-mcp") && v["mcp_servers"] == json!([]) && v["clean"] == json!(false), "{v}");
    assert_eq!(with_key(&h.dir), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn one_that_cannot_is_passed_over_or_says_so() {
    let h = start().await;
    let (ok, v) = h.call("ask", json!({"provider": "plain", "prompt": "hi", "mcp_servers": servers()})).await;
    assert!(!ok && v["error"]["message"].as_str().unwrap().starts_with("no_mcp_servers: plain"), "{v}");
    let (ok, v) = h.call("ask", json!({"provider": "plain", "prompt": "hi", "mcp_servers": servers(), "optional": ["mcp_servers"]})).await;
    assert!(ok && v["mcp_servers"] == json!([]), "{v}");
    // A route goes on to one that can.
    let (ok, v) = h.call("ask", json!({"prompt": "hi", "tools": []})).await;
    assert!(ok && v["provider"] == "full" && v["tools"] == json!([]), "{v}");
    let (ok, v) = h.call("run_task", json!({"provider": "plain", "cwd": h.dir, "prompt": "hi", "clean": true})).await;
    assert!(!ok && v.to_string().contains("no_clean_run: plain"), "{v}");
    for (tool, more) in [("ask", json!({"mode": "answer"})), ("schedule", json!({"cwd": h.dir, "at": "in 30m"}))] {
        let mut a = json!({"provider": "full", "prompt": "hi", "mcp_servers": servers()});
        a.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        let (ok, v) = h.call(tool, a).await;
        assert!(!ok && v.to_string().contains("mcp_servers"), "{tool}: {v}");
    }
    let (_, v) = h.call("providers", json!({})).await;
    let has = |n: &str| v["providers"].as_array().unwrap().iter().find(|p| p["name"] == n).unwrap()["features"].to_string().contains("mcp_servers");
    assert!(has("full") && !has("plain"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_task_keeps_them_for_its_turns_but_not_their_keys() {
    let h = start().await;
    let (_, t) = h.call("run_task", json!({"provider": "full", "cwd": h.dir, "prompt": "SLEEP:3 ARGS", "notify": false, "mcp_servers": servers(), "tools": ["Read"]})).await;
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    assert_eq!(with_key(&h.dir), ["caller-mcp.json", "caller.json"], "while it runs");
    let v = done(&h, &t).await;
    assert_eq!((&v["state"], &v["mcp_servers"], &v["tools"]), (&json!("done"), &json!(["mine"]), &json!(["Read"])), "{v}");
    assert_eq!(with_key(&h.dir), Vec::<String>::new());
    let go_on = |more: Value| {
        let mut a = json!({"task_id": t["task_id"], "prompt": "ARGS"});
        a.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        h.call("continue_task", a)
    };
    assert!(go_on(json!({})).await.0);
    assert!(done(&h, &t).await["answer"].as_str().unwrap().contains("--caller-mcp"));
    // More tools than it had: no.
    assert!(go_on(json!({"tools": ["Read", "Bash"]})).await.0);
    assert_eq!(done(&h, &t).await["tools"], json!(["Read"]));
    // As after a restart: Relay has forgotten the keys.
    h.app.brought.lock().unwrap().clear();
    let (ok, v) = go_on(json!({})).await;
    assert!(!ok && v.to_string().contains("send `mcp_servers` again"), "{v}");
    assert!(go_on(json!({"mcp_servers": servers()})).await.0);
    let v = done(&h, &t).await;
    assert!(v["mcp_servers"] == json!(["mine"]) && v["tools"] == json!(["Read"]), "{v}");
    assert_eq!(with_key(&h.dir), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_brings_none_and_its_tasks_have_its_limits() {
    let h = start().await;
    let call = |args: Value| format!("MCP {}", json!({"tool": "run_task", "args": args}));
    let child = json!({"provider": "full", "cwd": h.dir, "prompt": "ARGS", "notify": false});
    let mut own = child.clone();
    own["mcp_servers"] = servers();
    let (_, t) = h.call("run_task", json!({"provider": "full", "cwd": h.dir, "prompt": format!("go\n{}\n{}", call(own), call(child)), "notify": false, "tools": ["Read"], "clean": true})).await;
    let v = done(&h, &t).await;
    assert!(v["answer"].as_str().unwrap().contains("an agent can't bring"), "{v}");
    let (_, s) = h.call("task_status", json!({"task_id": t["task_id"]})).await;
    let kid = done(&h, &s["children"][0]).await;
    assert!(kid["tools"] == json!(["Read"]) && kid["clean"] == json!(true), "{kid}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_team_has_what_the_ask_brought() {
    let h = start().await;
    let assign = json!({"tool": "assign", "args": {"parts": [{"agent": "Maya", "title": "t", "task": "ARGS"}, {"agent": "Plain", "title": "t", "task": "hello"}]}});
    let team = json!([{"name": "Maya", "role": "Reader", "mode": "readonly"}, {"name": "Plain", "role": "Other", "provider": "plain"}]);
    let (ok, v) = h.call("ask", json!({"provider": "full", "cwd": h.dir, "prompt": format!("lead\nMCP {assign}"), "team": team, "mcp_servers": servers()})).await;
    assert!(ok, "{v}");
    let said = v["answer"].as_str().unwrap();
    // Each in its own mode; one whose CLI can't take them works without.
    assert!(said.contains("mcp__look") && !said.contains("mcp__mine") && said.contains("hello"), "{said}");
    assert_eq!(with_key(&h.dir), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_files_own_servers_stay_out_or_are_told() {
    let own = tmpdir("own-mcp").join("own.json");
    std::fs::write(&own, r#"{"mcpServers": {"tracker": {"type": "http", "url": "http://127.0.0.1:9/t"}}}"#).unwrap();
    let flags = ["--mcp-config", &*own.to_string_lossy().replace('\\', "/")];
    let caller = CALLER.replace("mcp = [\"--caller-mcp\", \"{path}\"]", "mcp = [\"--mcp-config\", \"{path}\"]\nown_mcp = [\"--strict\"]");
    let h = H::start(&[("full", json_provider("full", &flags, &caller)), ("plain", json_provider("plain", &flags, ""))], "").await;
    let ask = |p: &str, more: Value| {
        let mut a = json!({"provider": p, "prompt": "ARGS"});
        a.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        h.call("ask", a)
    };
    let (_, v) = ask("full", json!({})).await;
    assert!(v["answer"].as_str().unwrap().contains("own.json") && v["mcp_servers"] == json!(["tracker"]), "{v}");
    for (more, had) in [(json!({"mcp_servers": {}}), json!([])), (json!({"clean": true}), json!([])), (json!({"mcp_servers": servers()}), json!(["mine"]))] {
        let (ok, v) = ask("full", more).await;
        let args = v["answer"].as_str().unwrap();
        assert!(ok && !args.contains("own.json") && args.contains("--strict") && v["mcp_servers"] == had, "{v}");
    }
    // One without a way to leave them out.
    for (more, why) in [(json!({"mcp_servers": {}}), "no_mcp_servers: plain"), (json!({"clean": true}), "no_clean_run: plain")] {
        let (ok, v) = ask("plain", more.clone()).await;
        assert!(!ok && v["error"]["message"].as_str().unwrap().starts_with(why), "{v}");
        let mut more = more;
        more["optional"] = json!(["mcp_servers", "clean"]);
        let (ok, v) = ask("plain", more).await;
        assert!(ok && v["mcp_servers"] == json!(["tracker"]) && v["clean"] == false, "{v}");
    }
    // An agent's turns too.
    let (_, t) = h.call("run_task", json!({"provider": "full", "cwd": h.dir, "prompt": "ARGS", "notify": false, "mcp_servers": {}})).await;
    for _ in 0..2 {
        let v = done(&h, &t).await;
        assert!(!v["answer"].as_str().unwrap().contains("own.json") && v["mcp_servers"] == json!([]), "{v}");
        assert!(h.call("continue_task", json!({"task_id": t["task_id"], "prompt": "ARGS"})).await.0);
    }
    done(&h, &t).await;
}
