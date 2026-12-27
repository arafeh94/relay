//! R1 integration tests against fake-cli over real HTTP MCP.

mod common;
use common::*;
use serde_json::json;

const ROUTES: &str = r#"
[route.main]
chain = ["missing", "limited", "fj"]
[route.toolfail]
chain = ["toolfail", "fj"]
[route.free]
chain = ["fj:fake/*-free"]
"#;

async fn harness() -> H {
    H::start(
        &[
            ("fj", json_provider("fj", &[], "")),
            ("ft", text_provider("ft", &[], "")),
            ("limited", json_provider("limited", &["--force-limit"], "")),
            ("toolfail", json_provider("toolfail", &["--force-toolfail"], "")),
            ("missing", text_provider("missing", &[], "").replace(&fake(), "C:\\nope\\no-such-cli.exe")),
        ],
        ROUTES,
    )
    .await
}

#[tokio::test]
async fn ask_text_and_stream_json() {
    let h = harness().await;
    let (ok, v) = h.call("ask", json!({"prompt": "hello there", "provider": "ft"})).await;
    assert!(ok, "{v}");
    assert!(v["answer"].as_str().unwrap().starts_with("echo: hello there"), "{v}");
    assert!(v["answer"].as_str().unwrap().contains("mode auto"), "default mode is auto: {v}");
    assert_eq!(v["mode"], "auto");

    let t = std::time::Instant::now();
    let (ok, v) = h.call("ask", json!({"prompt": "hi json", "provider": "fj", "model": "m1"})).await;
    assert!(ok, "{v}");
    assert_eq!(v["answer"], "echo: hi json");
    assert_eq!(v["model"], "m1");
    assert_eq!(v["tokens_in"], 12 + 2000 + 20);
    assert_eq!(v["tokens_out"], 34);
    // stdin is closed on the `done` event, so the CLI exits right away
    assert!(t.elapsed().as_secs() < 10);
}

#[tokio::test]
async fn ask_carries_on_a_session_and_counts_calls() {
    let h = harness().await;
    let (ok, v) = h.call("ask", json!({"prompt": "TOOL first", "provider": "fj"})).await;
    assert!(ok, "{v}");
    assert_eq!((&v["calls"], &v["tokens_cached"], &v["context"]), (&json!(2), &json!(2000), &json!(1017)), "{v}");
    let session = v["session"].as_str().unwrap().to_string();

    let (ok, v) = h.call("ask", json!({"prompt": "ARGS", "provider": "fj", "session": session})).await;
    assert!(ok, "{v}");
    assert_eq!(v["session"], json!(session), "{v}");
    assert!(v["answer"].as_str().unwrap().contains(&format!("\"--resume\",\"{session}\"")), "{v}");

    // It belongs to one provider, one that can resume, and its id is an id.
    let (ok, v) = h.call("ask", json!({"prompt": "x", "session": session})).await;
    assert!(!ok && v.to_string().contains("session needs `provider`"), "{v}");
    let (ok, v) = h.call("ask", json!({"prompt": "x", "provider": "ft", "session": session})).await;
    assert!(!ok && v.to_string().contains("no [resume] section"), "{v}");
    let (ok, v) = h.call("ask", json!({"prompt": "x", "provider": "fj", "session": "--model"})).await;
    assert!(!ok && v.to_string().contains("not a session id"), "{v}");
}

#[tokio::test]
async fn route_falls_back_and_benches() {
    let h = harness().await;
    let (ok, v) = h.call("ask", json!({"prompt": "route me"})).await;
    assert!(ok, "{v}");
    assert_eq!(v["provider"], "fj");
    let skipped = v["skipped"].as_array().unwrap();
    assert!(skipped.iter().any(|s| s["target"] == "missing" && s["reason"].as_str().unwrap().contains("unreachable")), "{v}");
    assert!(skipped.iter().any(|s| s["target"] == "limited" && s["reason"].as_str().unwrap().starts_with("limit")), "{v}");

    // limited is benched until the parsed reset (~2h); unreachable is not benched
    let b = h.app.bench_active("limited", "fake-default").expect("benched");
    let until = relay::db::parse_time(&b.until).unwrap();
    let mins = (until - chrono::Utc::now()).num_minutes();
    assert!((100..=121).contains(&mins), "bench until reset: {mins} min");
    assert!(h.app.bench_active("missing", "fake-default").is_none());

    // second call skips the benched provider without running it
    let (ok, v) = h.call("ask", json!({"prompt": "again"})).await;
    assert!(ok);
    assert!(v["skipped"].as_array().unwrap().iter().any(|s| s["reason"].as_str().unwrap().starts_with("benched until")), "{v}");

    // naming a benched provider runs it anyway, with a note
    let (ok, v) = h.call("ask", json!({"prompt": "direct", "provider": "limited"})).await;
    assert!(!ok);
    assert!(v["note"].as_str().unwrap().contains("benched"), "{v}");

    let (ok, v) = h.call("unbench", json!({"provider": "limited"})).await;
    assert!(ok && v["cleared"] == 1, "{v}");
    assert!(h.app.bench_active("limited", "fake-default").is_none());
}

#[tokio::test]
async fn no_fallback_after_a_tool_action() {
    let h = harness().await;
    let (ok, v) = h.call("ask", json!({"prompt": "edit stuff", "route": "toolfail"})).await;
    assert!(!ok, "must fail, not fall back: {v}");
    assert_eq!(v["provider"], "toolfail");
    assert!(v["skipped"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn direct_unreachable_and_modes() {
    let h = harness().await;
    let (ok, v) = h.call("ask", json!({"prompt": "x", "provider": "missing"})).await;
    assert!(!ok);
    assert!(v.as_str().unwrap().starts_with("provider_unreachable: missing:"), "{v}");

    let (ok, v) = h.call("ask", json!({"prompt": "x", "provider": "ft", "mode": "readonly"})).await;
    assert!(!ok);
    assert!(v.as_str().unwrap().starts_with("no_readonly_mode: ft"), "{v}");

    let (ok, v) = h.call("ask", json!({"prompt": "ARGS", "provider": "fj", "mode": "allow"})).await;
    assert!(ok, "{v}");
    // allow is capped at max = auto
    assert_eq!(v["mode"], "auto");
    assert!(v["answer"].as_str().unwrap().contains("\"auto\""), "{v}");

    let (ok, v) = h.call("ask", json!({"prompt": "ARGS", "provider": "fj", "mode": "readonly"})).await;
    assert!(ok, "{v}");
    assert!(v["answer"].as_str().unwrap().contains("readonly"), "{v}");
}

#[tokio::test]
async fn models_and_globs() {
    let h = harness().await;
    let (ok, v) = h.call("models", json!({"provider": "fj"})).await;
    assert!(ok, "{v}");
    let names: Vec<&str> = v[0]["models"].as_array().unwrap().iter().map(|m| m["model"].as_str().unwrap()).collect();
    assert_eq!(names, vec!["fake/alpha-free", "fake/gamma-free", "fake/beta"], "free first");
    assert_eq!(v[0]["models"][0]["free"], true);

    let (ok, v) = h.call("ask", json!({"prompt": "free please", "route": "free"})).await;
    assert!(ok, "{v}");
    assert_eq!(v["model"], "fake/alpha-free");
}

#[tokio::test]
async fn auth_test_and_save() {
    let h = harness().await;
    let (ok, v) = h.call("auth_status", json!({"provider": "fj"})).await;
    assert!(ok);
    assert_eq!(v[0]["auth"]["state"], "signed_in", "{v}");

    let out = json_provider("fj-out", &[], "").replace("\"auth\"]", "\"auth\", \"out\"]");
    h.write_provider("fj-out", &out);
    let (_, v) = h.call("auth_status", json!({"provider": "fj-out"})).await;
    assert_eq!(v[0]["auth"]["state"], "signed_out", "{v}");
    assert_eq!(v[0]["auth"]["login_hint"], "fake login");

    let (ok, v) = h.call("provider_test", json!({"provider": "fj"})).await;
    assert!(ok, "{v:#}");
    let steps = v["steps"].as_array().unwrap();
    for name in ["binary", "reachable", "auth", "prompt", "session", "tokens", "context"] {
        assert!(steps.iter().any(|s| s["step"] == name && s["status"] == "ok"), "step {name}: {v:#}");
    }

    let (ok, v) = h.call("provider_save", json!({"name": "new1", "toml": text_provider("new1", &[], "")})).await;
    assert!(ok, "{v}");
    let (ok, _) = h.call("ask", json!({"prompt": "saved works", "provider": "new1"})).await;
    assert!(ok);
    let (ok, v) = h.call("provider_save", json!({"name": "bad", "toml": "name = \"bad\"\nrun = [\"x\", \"{oops}\"]"})).await;
    assert!(!ok);
    assert!(v.as_str().unwrap().contains("unknown placeholder"), "{v}");
    let (ok, v) = h.call("provider_save", json!({"name": "other", "toml": text_provider("new2", &[], "")})).await;
    assert!(!ok, "{v}");
}

#[tokio::test]
async fn timeout_secrets_and_check() {
    let h = harness().await;
    let slow = text_provider("slow", &[], "").replace("timeout_s = 60", "timeout_s = 2");
    h.write_provider("slow", &slow);
    let t = std::time::Instant::now();
    let (ok, v) = h.call("ask", json!({"prompt": "SLOW", "provider": "slow"})).await;
    assert!(!ok);
    assert_eq!(v["error"]["kind"], "timeout", "{v}");
    assert!(t.elapsed().as_secs() < 15);

    let sec = text_provider("sec", &[], "[env]\nMY_TOKEN = \"cred:test/foo\"\n");
    h.write_provider("sec", &sec);
    let (ok, v) = h.call("ask", json!({"prompt": "ENV:MY_TOKEN", "provider": "sec"})).await;
    assert!(ok, "{v}");
    assert!(v["answer"].as_str().unwrap().contains("env MY_TOKEN=s3cret-value"));

    let down = text_provider("down", &[], &format!("[env]\nFAKE_DOWN = \"1\"\n[check]\nrun = ['{}', \"check\"]\n", fake()));
    h.write_provider("down", &down);
    let (ok, v) = h.call("ask", json!({"prompt": "x", "provider": "down"})).await;
    assert!(!ok);
    assert!(v.as_str().unwrap().contains("provider_unreachable: down: check command failed: server down"), "{v}");
    let (_, v) = h.call("providers", json!({})).await;
    let down = v["providers"].as_array().unwrap().iter().find(|p| p["name"] == "down").unwrap();
    assert_eq!(down["reachable"], false);
}

#[tokio::test]
async fn keys_are_required() {
    let h = harness().await;
    assert!(connect(&h.base, "rk_wrong").await.is_err());
    let r = reqwest::Client::new().get(format!("{}/health", h.base)).send().await.unwrap();
    assert!(r.status().is_success());
}

#[tokio::test]
async fn session_delete_is_204() {
    // The Python MCP SDK only accepts 200/204 when it ends a session (rmcp says 202).
    let h = harness().await;
    let http = reqwest::Client::new();
    let init = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "0"}}});
    let r = http
        .post(format!("{}/mcp", h.base))
        .bearer_auth(&h.key)
        .header("accept", "application/json, text/event-stream")
        .json(&init)
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success(), "{}", r.status());
    let sid = r.headers()["mcp-session-id"].to_str().unwrap().to_string();
    drop(r);
    let r = http
        .delete(format!("{}/mcp", h.base))
        .bearer_auth(&h.key)
        .header("mcp-session-id", &sid)
        .header("mcp-protocol-version", "2025-06-18")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), reqwest::StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn templates_need_an_endpoint() {
    let h = harness().await;
    let tmpl = "name = \"oll\"\nrunner = \"ollama-api\"\n[models]\nurl = \"{endpoint}/api/tags\"\nparse = \"json:models[].name\"\n";
    h.write_provider("oll", tmpl);
    let (_, v) = h.call("providers", json!({})).await;
    assert!(v["templates"].as_array().unwrap().iter().any(|t| t["name"] == "oll"), "{v}");
    let (ok, v) = h.call("ask", json!({"prompt": "x", "provider": "oll"})).await;
    assert!(!ok);
    assert!(v.as_str().unwrap().contains("template"), "{v}");
    // with an endpoint where nothing listens: loud, immediate failure
    h.write_provider("oll", &tmpl.replace("runner", "endpoint = \"http://127.0.0.1:9\"\nrunner"));
    let t = std::time::Instant::now();
    let (ok, v) = h.call("ask", json!({"prompt": "x", "provider": "oll", "model": "m"})).await;
    assert!(!ok);
    assert!(v.as_str().unwrap().starts_with("provider_unreachable: oll: nothing listening on 127.0.0.1:9"), "{v}");
    assert!(t.elapsed().as_secs() < 10);
}

#[tokio::test]
async fn profile_extends_its_base_provider() {
    let h = harness().await;
    h.write_provider("base", &text_provider("base", &[], "[env]\nSHARED = \"yes\"\n"));
    // A profile: three lines on top of the base, saved through the MCP tool.
    let profile = "name = \"base-work\"\nextends = \"base\"\n[env]\nPROFILE_DIR = \"{home}/.base-work\"\n";
    let (ok, v) = h.call("provider_save", json!({"name": "base-work", "toml": profile})).await;
    assert!(ok, "{v}");
    let (_, v) = h.call("providers", json!({})).await;
    let list = v["providers"].as_array().unwrap();
    let feat = |n: &str| list.iter().find(|p| p["name"] == n).map(|p| p["features"].clone());
    assert!(feat("base-work").is_some(), "{v}");
    assert_eq!(feat("base-work"), feat("base"));
    // The profile's env reaches the CLI, {home} filled in; the base's env too.
    let home = dirs::home_dir().unwrap().to_string_lossy().into_owned();
    let (ok, v) = h.call("ask", json!({"prompt": "ENV:PROFILE_DIR", "provider": "base-work"})).await;
    assert!(ok, "{v}");
    assert!(v["answer"].as_str().unwrap().contains(&format!("env PROFILE_DIR={home}/.base-work")), "{v}");
    let (_, v) = h.call("ask", json!({"prompt": "ENV:SHARED", "provider": "base-work"})).await;
    assert!(v["answer"].as_str().unwrap().contains("env SHARED=yes"), "{v}");
    // A missing base is reported, not saved.
    let (ok, v) = h.call("provider_save", json!({"name": "orphan", "toml": "name = \"orphan\"\nextends = \"nope\"\n"})).await;
    assert!(!ok);
    assert!(v.as_str().unwrap().contains("no nope.toml"), "{v}");
}

#[tokio::test]
async fn a_starter_without_its_cli_waits_with_a_hint() {
    let h = harness().await;
    let waiting = "# Not active\nname = \"nocli\"\nrun = [\"relay-test-no-such-cli\", \"-p\"]\n";
    std::fs::create_dir_all(h.app.paths.templates()).unwrap();
    std::fs::write(h.app.paths.templates().join("nocli.toml"), waiting).unwrap();
    let (_, v) = h.call("providers", json!({})).await;
    let t = v["templates"].as_array().unwrap().iter().find(|t| t["name"] == "nocli").cloned().unwrap();
    let note = t["note"].as_str().unwrap();
    assert!(note.contains("`relay-test-no-such-cli` is not installed") && note.contains("relay install"), "{note}");
    let (ok, v) = h.call("ask", json!({"prompt": "x", "provider": "nocli"})).await;
    assert!(!ok);
    assert!(v.as_str().unwrap().contains("is not installed"), "{v}");
}

#[test]
fn starter_files_parse() {
    for (name, text) in relay::install::STARTERS.iter().chain(relay::install::TEMPLATES) {
        let stem = name.trim_end_matches(".toml");
        let (p, template) = relay::provider::parse_provider(text, Some(stem)).unwrap_or_else(|e| panic!("{name}: {e:#}"));
        let is_template = relay::install::TEMPLATES.iter().any(|(n, _)| n == name);
        assert_eq!(template, is_template, "{name}");
        assert!(!p.name.is_empty());
    }
    let r: relay::provider::RoutesToml = toml::from_str(relay::install::ROUTES_TOML).unwrap();
    assert!(r.route.contains_key("quick"));
}

#[tokio::test]
async fn a_provider_whose_cli_is_gone_leaves_the_lists() {
    let h = harness().await;
    h.write_provider("gone", &text_provider("gone", &[], "").replace(&fake(), "no-such-cli-anywhere"));
    let (ok, v) = h.call("models", json!({"refresh": true})).await;
    assert!(ok, "{v}");
    let names: Vec<&str> = v.as_array().unwrap().iter().filter_map(|p| p["provider"].as_str()).collect();
    assert!(names.contains(&"fj") && !names.contains(&"gone"), "{names:?}");
    let (_, v) = h.call("providers", json!({})).await;
    assert!(!v["providers"].as_array().unwrap().iter().any(|p| p["name"] == "gone"), "{v}");
    assert_eq!(v["not_installed"], json!([{"name": "gone", "command": "no-such-cli-anywhere"}]));
    // Named, it still says why it can't run.
    let (ok, v) = h.call("ask", json!({"prompt": "hi", "provider": "gone"})).await;
    assert!(!ok && v.to_string().contains("command not found: no-such-cli-anywhere"), "{v}");
}
