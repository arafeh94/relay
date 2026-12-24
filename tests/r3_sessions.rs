//! R3 integration tests: structured output, attachments, steer, btw, slash,
//! handoff, transcripts, sessions, auto-compact, usage.

mod common;
use common::*;
use serde_json::{Value, json};
use std::time::Duration;

const SCHEMA_NATIVE: &str = "[schema]\nargs = [\"--json-schema\", \"{schema_json}\"]\nresult = \"type=result:structured_output\"\n";

fn schema() -> Value {
    json!({"type": "object", "properties": {"name": {"type": "string"}, "ok": {"type": "boolean"}}, "required": ["name", "ok"]})
}

async fn harness() -> H {
    let extra = format!(
        "[attach]\nimages = \"stdin-jsonl\"\nfiles = \"inline\"\n[slash]\nmode = \"prompt\"\n[btw]\nargs = [\"--resume\", \"{{session}}\", \"--fork\"]\n[context]\nwindow = 1000\ncompact = \"/compact\"\n[usage]\nrun = ['{}', \"usage\"]\nparse = \"opencode-stats\"\n",
        fake()
    );
    let sess_glob = tmpdir("sessions");
    std::fs::write(
        sess_glob.join("s-111.jsonl"),
        format!(
            "{}\n{}\n{}\n",
            json!({"type": "mode", "sessionId": "s-111"}),
            json!({"type": "user", "cwd": "C:\\work\\proj", "message": {"role": "user", "content": "fix the bug please"}}),
            json!({"type": "assistant", "message": {"role": "assistant", "content": [{"type": "text", "text": "fixed it"}, {"type": "tool_use", "name": "Edit"}]}})
        ),
    )
    .unwrap();
    let files_src = format!(
        "[sessions]\nsource = \"files\"\nglob = '{}/*.jsonl'\n[transcript]\nsource = \"files\"\n",
        sess_glob.to_string_lossy().replace('\\', "/")
    );
    H::start(
        &[
            ("fj", json_provider("fj", &[], &format!("{extra}{SCHEMA_NATIVE}"))),
            ("plain", json_provider("plain", &[], "")),
            ("ft", text_provider("ft", &[], "")),
            ("hist", json_provider("hist", &[], &files_src)),
        ],
        "[route.main]\nchain = [\"plain\"]\n",
    )
    .await
}

async fn start(h: &H, args: Value) -> String {
    let (ok, v) = h.call("run_task", args).await;
    assert!(ok, "run_task: {v}");
    v["task_id"].as_str().unwrap().to_string()
}

async fn result(h: &H, id: &str) -> Value {
    for _ in 0..100 {
        let (_, v) = h.call("task_result", json!({"task_id": id, "wait_s": 30})).await;
        if !matches!(v["state"].as_str(), Some("queued" | "running")) {
            return v;
        }
    }
    panic!("task {id} never finished");
}

fn cwd() -> String {
    tmpdir("cwd").to_string_lossy().to_string()
}

#[tokio::test]
async fn structured_output_native_prompted_and_retry() {
    let h = harness().await;
    let (ok, v) = h.call("ask", json!({"prompt": "SCHEMA_GOOD", "provider": "fj", "schema": schema()})).await;
    assert!(ok, "{v}");
    assert_eq!(v["json"], json!({"name": "relay", "ok": true}));
    // Claude Code is told to answer through its tool, not to write the JSON first.
    let (_, v) = h.call("ask", json!({"prompt": "hi", "provider": "fj", "schema": {"type": "string"}})).await;
    assert!(v["error"]["message"].as_str().unwrap().contains("schema_invalid"), "{v}");
    assert!(v["answer"].as_str().unwrap().contains("StructuredOutput tool, once"), "{v}");
    // no native flag: schema goes in the prompt, answer validated
    let (ok, v) = h.call("ask", json!({"prompt": "SCHEMA_GOOD", "provider": "plain", "schema": schema()})).await;
    assert!(ok, "{v}");
    assert_eq!(v["json"]["name"], "relay");
    let t = std::time::Instant::now();
    let (ok, v) = h.call("ask", json!({"prompt": "SCHEMA_BAD", "provider": "plain", "schema": schema()})).await;
    assert!(!ok);
    assert!(v["error"]["message"].as_str().unwrap().starts_with("schema_invalid after 2 retries"), "{v}");
    assert!(t.elapsed() < Duration::from_secs(30));
    let (ok, v) = h.call("ask", json!({"prompt": "x", "provider": "plain", "schema": {"type": 12}})).await;
    assert!(!ok && v.as_str().unwrap().contains("not a valid JSON Schema"), "{v}");

    // tasks: invalid answers get retried in the session, then fail
    let id = start(&h, json!({"prompt": "SCHEMA_BAD", "cwd": cwd(), "provider": "plain", "schema": schema()})).await;
    let v = result(&h, &id).await;
    assert_eq!(v["state"], "failed", "{v}");
    assert!(v["error"].as_str().unwrap().contains("schema_invalid"), "{v}");
    let (_, st) = h.call("task_status", json!({"task_id": id})).await;
    assert_eq!(st["turns"], 3, "1 turn + 2 retries: {st}");
    let id = start(&h, json!({"prompt": "SCHEMA_GOOD", "cwd": cwd(), "provider": "fj", "schema": schema()})).await;
    let v = result(&h, &id).await;
    assert_eq!(v["json"]["ok"], true, "{v}");
}

#[tokio::test]
async fn attachments_inline_and_images() {
    let h = harness().await;
    let dir = tmpdir("att");
    let txt = dir.join("notes.txt");
    std::fs::write(&txt, "the secret word is mango").unwrap();
    let png = dir.join("pic.png");
    std::fs::write(&png, [0x89u8, b'P', b'N', b'G', 0, 1, 2, 3]).unwrap();
    let (ok, v) = h.call("ask", json!({"prompt": "read this", "provider": "ft", "attachments": [{"path": txt.to_string_lossy()}]})).await;
    assert!(ok, "{v}");
    assert!(v["answer"].as_str().unwrap().contains("mango"), "{v}");
    let (ok, v) = h.call("ask", json!({"prompt": "look", "provider": "fj", "attachments": [{"path": png.to_string_lossy()}]})).await;
    assert!(ok, "{v}");
    assert!(v["answer"].as_str().unwrap().contains("images:1"), "{v}");
    let (ok, v) = h.call("ask", json!({"prompt": "look", "provider": "ft", "attachments": [{"path": png.to_string_lossy()}]})).await;
    assert!(!ok);
    assert!(v["error"]["message"].as_str().unwrap().contains("images are not supported by ft"), "{v}");
}

#[tokio::test]
async fn steer_btw_slash() {
    let h = harness().await;
    let id = start(&h, json!({"prompt": "WAIT_STEER", "cwd": cwd(), "provider": "fj"})).await;
    for _ in 0..100 {
        let (_, st) = h.call("task_status", json!({"task_id": id})).await;
        if st["state"] == "running" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (ok, v) = h.call("steer", json!({"task_id": id, "message": "also add tests"})).await;
    assert!(ok, "{v}");
    assert_eq!(v["delivered"], "now");
    let v = result(&h, &id).await;
    assert!(v["answer"].as_str().unwrap().contains("steered: also add tests"), "{v}");

    // queued steer goes into the next turn
    let (_, v) = h.call("steer", json!({"task_id": id, "message": "remember X"})).await;
    assert_eq!(v["delivered"], "queued for the next continue_task");
    h.call("continue_task", json!({"task_id": id, "prompt": "next"})).await;
    let v = result(&h, &id).await;
    assert!(v["answer"].as_str().unwrap().contains("remember X"), "{v}");

    // btw with [btw]: forked session args
    let (ok, v) = h.call("btw", json!({"task_id": id, "question": "ARGS"})).await;
    assert!(ok, "{v}");
    assert!(v["answer"].as_str().unwrap().contains("--fork") && v["via"] == "forked session", "{v}");
    // btw without [btw]: fresh ask with the task's output
    let id2 = start(&h, json!({"prompt": "plain work", "cwd": cwd(), "provider": "plain"})).await;
    result(&h, &id2).await;
    let (ok, v) = h.call("btw", json!({"task_id": id2, "question": "what happened?"})).await;
    assert!(ok, "{v}");
    assert!(v["answer"].as_str().unwrap().contains("Another agent is working on this task"), "{v}");

    let (ok, v) = h.call("slash", json!({"task_id": id, "command": "/compact"})).await;
    assert!(ok, "{v}");
    let v = result(&h, &id).await;
    assert_eq!(v["answer"], "echo: /compact", "{v}");
    let (ok, _) = h.call("slash", json!({"task_id": id2, "command": "/compact"})).await;
    assert!(!ok, "plain has no [slash]");
}

#[tokio::test]
async fn handoff_transcript_sessions() {
    let h = harness().await;
    let dir = cwd();
    let id = start(&h, json!({"prompt": "EDIT:a.txt build feature", "cwd": dir, "provider": "plain"})).await;
    result(&h, &id).await;
    let (ok, t) = h.call("transcript", json!({"task_id": id})).await;
    assert!(ok);
    let t = t.as_str().unwrap();
    assert!(t.contains("[user] EDIT:a.txt build feature") && t.contains("[assistant] echo:"), "{t}");

    let (ok, v) = h.call("handoff", json!({"task_id": id, "provider": "ft", "prompt": "write docs"})).await;
    assert!(ok, "{v}");
    assert_eq!(v["handoff_from"], id.as_str());
    let nid = v["task_id"].as_str().unwrap().to_string();
    let r = result(&h, &nid).await;
    let a = r["answer"].as_str().unwrap();
    assert!(a.contains("taking over") && a.contains("a.txt") && a.contains("write docs"), "{a}");
    let (_, st) = h.call("task_status", json!({"task_id": nid})).await;
    assert_eq!(st["parent"], id.as_str());

    let (ok, s) = h.call("sessions", json!({"provider": "hist"})).await;
    assert!(ok, "{s}");
    assert_eq!(s[0]["id"], "s-111");
    assert_eq!(s[0]["cwd"], "C:\\work\\proj");
    assert_eq!(s[0]["first_prompt"], "fix the bug please");
    let (_, s) = h.call("sessions", json!({"provider": "hist", "cwd": "c:/work/proj/"})).await;
    assert_eq!(s.as_array().unwrap().len(), 1, "cwd filter is case/slash-insensitive");
    let (_, s) = h.call("sessions", json!({"provider": "hist", "cwd": "C:\\other"})).await;
    assert!(s.as_array().unwrap().is_empty());
    let (ok, t) = h.call("transcript", json!({"provider": "hist", "session": "s-111", "format": "json"})).await;
    assert!(ok, "{t}");
    assert_eq!(t[1]["text"], "fixed it\n[tool: Edit]");
    let (ok, _) = h.call("sessions", json!({"provider": "plain"})).await;
    assert!(!ok, "not supported by plain");

    // adopt a session as a task
    let (ok, v) = h.call("resume_session", json!({"provider": "hist", "session": "s-111", "prompt": "ARGS", "cwd": dir})).await;
    assert!(ok, "{v}");
    let r = result(&h, v["task_id"].as_str().unwrap()).await;
    assert!(r["answer"].as_str().unwrap().contains("s-111"), "{r}");
}

#[tokio::test]
async fn auto_compact_and_usage() {
    let h = harness().await;
    // fj reports 1017 context tokens against a 1000 window: compact runs after the turn
    let id = start(&h, json!({"prompt": "big job", "cwd": cwd(), "provider": "fj", "auto_compact": true})).await;
    let mut st = json!({});
    for _ in 0..200 {
        st = h.call("task_status", json!({"task_id": id})).await.1;
        if st["state"] == "done" && st["turns"] == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(st["turns"], 2, "{st}");
    let r = result(&h, &id).await;
    assert_eq!(r["answer"], "echo: big job", "result is the real turn, not the compact: {r}");
    let (_, tr) = h.call("transcript", json!({"task_id": id})).await;
    assert!(tr.as_str().unwrap().contains("/compact"));

    let (ok, u) = h.call("usage", json!({})).await;
    assert!(ok, "{u}");
    let fj = u["providers"].as_array().unwrap().iter().find(|p| p["provider"] == "fj").unwrap();
    assert!(fj["report"]["rows"].as_array().unwrap().iter().any(|r| r[0] == "cost" && r[1] == "$0.25"), "{u}");
    assert!(u["relay"]["by_model"].as_array().unwrap().iter().any(|r| r["provider"] == "fj"), "{u}");
}
