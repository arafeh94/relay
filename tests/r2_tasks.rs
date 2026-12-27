//! R2 integration tests: tasks, queues, needs_input, cancel, continue,
//! changes, worktrees, child tasks, events.

mod common;
use common::*;
use serde_json::{Value, json};
use std::time::Duration;

const NI: &str = "[needs_input]\nmode = \"permission-prompt-tool\"\nargs = [\"--mcp-config\", \"{relay_mcp_config}\"]\n";

async fn harness() -> H {
    let cancel_toml = format!("[cancel]\nrun = ['{}', \"touch\", \"{{task}}.cancelled\"]\n", fake());
    let one = json_provider("one", &[], &format!("{NI}{cancel_toml}")).replace("concurrency = 2", "concurrency = 1");
    let solo = json_provider("solo", &[], NI).replace("concurrency = 2", "concurrency = 1\nparallel = false");
    H::start(
        &[
            ("fj", json_provider("fj", &[], NI)),
            ("one", one),
            ("solo", solo),
            ("ft", text_provider("ft", &[], "")),
        ],
        "[route.main]\nchain = [\"fj\"]\n",
    )
    .await
}

async fn start(h: &H, args: Value) -> String {
    let (ok, v) = h.call("run_task", args).await;
    assert!(ok, "run_task: {v}");
    v["task_id"].as_str().unwrap().to_string()
}

async fn wait_state(h: &H, id: &str, want: &[&str], secs: u64) -> Value {
    let deadline = std::time::Instant::now() + Duration::from_secs(secs);
    loop {
        let (_, v) = h.call("task_status", json!({"task_id": id})).await;
        if want.contains(&v["state"].as_str().unwrap_or("")) {
            return v;
        }
        assert!(std::time::Instant::now() < deadline, "task {id} never reached {want:?}: {v}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn cwd() -> String {
    tmpdir("cwd").to_string_lossy().to_string()
}

#[tokio::test]
async fn run_result_log_and_list() {
    let h = harness().await;
    let id = start(&h, json!({"prompt": "do the thing", "cwd": cwd(), "provider": "fj"})).await;
    let (ok, v) = h.call("task_result", json!({"task_id": id, "wait_s": 30})).await;
    assert!(ok, "{v}");
    assert_eq!(v["state"], "done", "{v}");
    assert_eq!(v["answer"], "echo: do the thing");
    assert_eq!(v["tokens_out"], 34);
    assert_eq!(v["mode"], "auto");
    let (_, log) = h.call("task_log", json!({"task_id": id})).await;
    assert!(log["text"].as_str().unwrap().contains("thinking about it."), "{log}");
    let next = log["next"].as_u64().unwrap();
    let (_, log2) = h.call("task_log", json!({"task_id": id, "since": next})).await;
    assert_eq!(log2["text"], "");
    let (_, st) = h.call("task_status", json!({"task_id": id})).await;
    assert_eq!(st["context"]["used"], 7 + 1000 + 10, "{st}");
    assert_eq!(st["context"]["window"], Value::Null);
    let (_, list) = h.call("tasks", json!({})).await;
    assert!(list.as_array().unwrap().iter().any(|t| t["task_id"] == id));
}

#[tokio::test]
async fn changes_in_plain_folder_and_git() {
    let h = harness().await;
    let plain = cwd();
    std::fs::write(format!("{plain}/old.txt"), "x").unwrap();
    let id = start(&h, json!({"prompt": "EDIT:new.txt", "cwd": plain, "provider": "fj"})).await;
    h.call("task_result", json!({"task_id": id, "wait_s": 30})).await;
    let (ok, v) = h.call("task_changes", json!({"task_id": id})).await;
    assert!(ok, "{v}");
    assert_eq!(v["added"], json!(["new.txt"]), "{v}");

    let repo = cwd();
    let g = |args: &[&str]| relay::changes::git(std::path::Path::new(&repo), args).unwrap();
    g(&["init", "-q"]);
    std::fs::write(format!("{repo}/a.txt"), "one\n").unwrap();
    std::fs::write(format!("{repo}/untracked.txt"), "u\n").unwrap();
    g(&["add", "a.txt"]);
    g(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "init"]);
    let id = start(&h, json!({"prompt": "EDIT:a.txt EDIT:b.txt", "cwd": repo, "provider": "fj"})).await;
    h.call("task_result", json!({"task_id": id, "wait_s": 30})).await;
    let (ok, v) = h.call("task_changes", json!({"task_id": id, "diff": true})).await;
    assert!(ok, "{v}");
    assert_eq!(v["modified"], json!(["a.txt"]), "{v}");
    assert!(v["diff"].as_str().unwrap().contains("edited by fake-cli"));
    assert!(!v["modified"].as_array().unwrap().iter().any(|f| f == "untracked.txt"), "pre-existing untracked file unchanged");
}

#[tokio::test]
async fn queue_cancel_and_cancel_command() {
    let h = harness().await;
    let dir = cwd();
    let a = start(&h, json!({"prompt": "SLEEP:30", "cwd": dir, "provider": "one"})).await;
    wait_state(&h, &a, &["running"], 15).await;
    let b = start(&h, json!({"prompt": "second", "cwd": dir, "provider": "one"})).await;
    let st = wait_state(&h, &b, &["queued"], 5).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (_, st2) = h.call("task_status", json!({"task_id": b})).await;
    assert_eq!(st2["queue_position"], 1, "{st} {st2}");

    let t = std::time::Instant::now();
    let (ok, v) = h.call("cancel", json!({"task_id": a})).await;
    assert!(ok, "{v}");
    assert!(t.elapsed().as_secs() < 10, "cancel must kill, not wait for the sleep");
    let st = wait_state(&h, &a, &["cancelled"], 10).await;
    assert_eq!(st["state"], "cancelled");
    // [cancel] command ran (writes <task>.cancelled in the temp dir it runs in)
    let marker = std::env::temp_dir().join(format!("{a}.cancelled"));
    for _ in 0..50 {
        if marker.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(marker.exists(), "[cancel] command should have run");
    // b gets the slot
    let (_, v) = h.call("task_result", json!({"task_id": b, "wait_s": 30})).await;
    assert_eq!(v["state"], "done", "{v}");
}

#[tokio::test]
async fn continue_resumes_the_session() {
    let h = harness().await;
    let id = start(&h, json!({"prompt": "first", "cwd": cwd(), "provider": "fj", "model": "m-x"})).await;
    let (_, v) = h.call("task_result", json!({"task_id": id, "wait_s": 30})).await;
    let session = v["session"].as_str().unwrap().to_string();
    let (ok, v) = h.call("continue_task", json!({"task_id": id, "prompt": "ARGS"})).await;
    assert!(ok, "{v}");
    assert_eq!(v["turn"], 2);
    let (_, v) = h.call("task_result", json!({"task_id": id, "wait_s": 30})).await;
    let ans = v["answer"].as_str().unwrap();
    assert!(ans.contains("--resume") && ans.contains(&session), "{ans}");
    assert!(ans.contains("m-x"), "pinned to the model that ran: {ans}");
    // running tasks can't be continued
    let id2 = start(&h, json!({"prompt": "SLEEP:5", "cwd": cwd(), "provider": "fj"})).await;
    wait_state(&h, &id2, &["running"], 10).await;
    let (ok, v) = h.call("continue_task", json!({"task_id": id2, "prompt": "x"})).await;
    assert!(!ok, "{v}");
}

#[tokio::test]
async fn needs_input_allow_deny_timeout() {
    let h = harness().await;
    let id = start(&h, json!({"prompt": "ASK_PERMISSION", "cwd": cwd(), "provider": "fj"})).await;
    let st = wait_state(&h, &id, &["needs_input"], 20).await;
    assert_eq!(st["pending_question"]["tool"], "Bash", "{st}");
    let (ok, v) = h.call("respond", json!({"task_id": id, "answer": "allow"})).await;
    assert!(ok, "{v}");
    // respond returns only once the task has left needs_input
    let (_, st) = h.call("task_status", json!({"task_id": id})).await;
    assert_ne!(st["state"], "needs_input", "{st}");
    let (_, v) = h.call("task_result", json!({"task_id": id, "wait_s": 30})).await;
    assert!(v["answer"].as_str().unwrap().contains("permission: allow"), "{v}");

    let id = start(&h, json!({"prompt": "ASK_PERMISSION", "cwd": cwd(), "provider": "fj"})).await;
    wait_state(&h, &id, &["needs_input"], 20).await;
    h.call("respond", json!({"task_id": id, "answer": "use git status instead"})).await;
    let (_, v) = h.call("task_result", json!({"task_id": id, "wait_s": 30})).await;
    assert!(v["answer"].as_str().unwrap().contains("permission: deny"), "{v}");

    std::fs::write(h.app.paths.relay_toml(), "port = 0\nneeds_input_timeout_s = 1\n").unwrap();
    let id = start(&h, json!({"prompt": "ASK_PERMISSION", "cwd": cwd(), "provider": "fj"})).await;
    wait_state(&h, &id, &["done"], 30).await;
    let (_, v) = h.call("task_result", json!({"task_id": id})).await;
    assert!(v["answer"].as_str().unwrap_or("").contains("permission: deny"), "{v}");
    let (_, d) = h.call("task_decisions", json!({"task_id": id})).await;
    assert!(d[0]["answered_by"].as_str().unwrap().starts_with("timeout"), "{d}");

    // approve is only for task keys
    let (ok, _) = h.call("approve", json!({"tool_name": "Bash"})).await;
    assert!(!ok);
}

#[tokio::test]
async fn child_tasks_lineage_slots_and_cancel() {
    let h = harness().await;
    // parent on `one` (concurrency 1) starts a child on `one`: it runs in the parent's slot
    let id = start(&h, json!({"prompt": "CHILD:one/SLEEP:20 CHILD_WAIT", "cwd": cwd(), "provider": "one"})).await;
    let child = {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            let (_, st) = h.call("task_status", json!({"task_id": id})).await;
            if let Some(c) = st["children"].as_array().and_then(|a| a.first()) {
                break c["task_id"].as_str().unwrap().to_string();
            }
            assert!(std::time::Instant::now() < deadline, "no child: {st}");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    };
    let cst = wait_state(&h, &child, &["running"], 10).await;
    assert_eq!(cst["parent"], id.as_str());
    let (ok, v) = h.call("cancel", json!({"task_id": id})).await;
    assert!(ok, "{v}");
    assert_eq!(v["cancelled"].as_array().unwrap().len(), 2, "{v}");
    wait_state(&h, &child, &["cancelled"], 10).await;

    // a CLI that can't run twice: the child is refused at once
    let id = start(&h, json!({"prompt": "CHILD:solo/x", "cwd": cwd(), "provider": "solo"})).await;
    let (_, v) = h.call("task_result", json!({"task_id": id, "wait_s": 30})).await;
    assert!(v["answer"].as_str().unwrap().contains("would_deadlock"), "{v}");
}

#[tokio::test]
async fn worktree_isolation_merge_and_discard() {
    let h = harness().await;
    let repo = cwd();
    let g = |args: &[&str]| relay::changes::git(std::path::Path::new(&repo), args).unwrap();
    g(&["init", "-q", "-b", "main"]);
    std::fs::write(format!("{repo}/a.txt"), "one\n").unwrap();
    g(&["add", "."]);
    g(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "init"]);

    let (ok, v) = h.call("run_task", json!({"prompt": "EDIT:new.txt", "cwd": repo, "provider": "fj", "isolate": true})).await;
    assert!(ok, "{v}");
    let id = v["task_id"].as_str().unwrap().to_string();
    assert_eq!(v["branch"], format!("relay/{id}"));
    let (_, r) = h.call("task_result", json!({"task_id": id, "wait_s": 30})).await;
    assert_eq!(r["changes"]["added"], json!(["new.txt"]), "{r}");
    assert!(!std::path::Path::new(&format!("{repo}/new.txt")).exists(), "original untouched");
    let (ok, v) = h.call("task_merge", json!({"task_id": id})).await;
    assert!(ok, "{v}");
    assert!(std::path::Path::new(&format!("{repo}/new.txt")).exists(), "merged: {v}");

    let (_, v) = h.call("run_task", json!({"prompt": "EDIT:other.txt", "cwd": repo, "provider": "fj", "isolate": true})).await;
    let id = v["task_id"].as_str().unwrap().to_string();
    h.call("task_result", json!({"task_id": id, "wait_s": 30})).await;
    let (ok, v) = h.call("task_discard", json!({"task_id": id})).await;
    assert!(ok, "{v}");
    assert!(!std::path::Path::new(&format!("{repo}/other.txt")).exists());
    assert!(!g(&["branch"]).contains(&format!("relay/{id}")));

    let plain = cwd();
    let (ok, v) = h.call("run_task", json!({"prompt": "x", "cwd": plain, "provider": "fj", "isolate": true})).await;
    assert!(!ok && v.as_str().unwrap().contains("git repo"), "{v}");
}

#[tokio::test]
async fn events_stream_and_restart_recovery() {
    let h = harness().await;
    let resp = reqwest::Client::new()
        .get(format!("{}/events", h.base))
        .header("authorization", format!("Bearer {}", h.key))
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success());
    let id = start(&h, json!({"prompt": "evt", "cwd": cwd(), "provider": "fj", "notify": false})).await;
    let mut stream = resp.bytes_stream();
    let mut seen = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    use futures::StreamExt;
    while !seen.contains("\"done\"") {
        match tokio::time::timeout_at(deadline, stream.next()).await {
            Ok(Some(Ok(b))) => seen.push_str(&String::from_utf8_lossy(&b)),
            _ => break,
        }
    }
    assert!(seen.contains(&id) && seen.contains("\"done\""), "{seen}");
    let unauth = reqwest::Client::new().get(format!("{}/events", h.base)).send().await.unwrap();
    assert_eq!(unauth.status(), 401);

    // a task left "running" by a dead service is marked failed at startup
    let row = relay::tasks::TaskRow { id: "stale1".into(), created: relay::db::now(), updated: relay::db::now(), state: "running".into(), cwd: ".".into(), orig_cwd: ".".into(), ..Default::default() };
    h.app.db.task_insert(&row).unwrap();
    relay::tasks::on_start(&h.app).await;
    let r = h.app.db.task_get("stale1").unwrap().unwrap();
    assert_eq!(r.state, "failed");
    assert!(r.error.unwrap().contains("restarted"));
}

#[tokio::test]
async fn session_id_from_stderr_text() {
    let tp = text_provider("tx", &[], "[output]
format = \"text\"
session_regex = \"session (sess-[0-9]+)\"
[resume]
args = [\"--resume\", \"{session}\"]
");
    let h = H::start(&[("tx", tp)], "").await;
    let id = start(&h, json!({"prompt": "hello", "cwd": cwd(), "provider": "tx"})).await;
    let (_, v) = h.call("task_result", json!({"task_id": id, "wait_s": 30})).await;
    let session = v["session"].as_str().expect("session parsed from stderr").to_string();
    assert!(session.starts_with("sess-"), "{v}");
    h.call("continue_task", json!({"task_id": id, "prompt": "ARGS"})).await;
    let (_, v) = h.call("task_result", json!({"task_id": id, "wait_s": 30})).await;
    assert!(v["answer"].as_str().unwrap().contains(&session), "{v}");
}

#[tokio::test]
async fn session_from_newest_file_and_continue_without_id() {
    let sdir = tmpdir("sessfiles");
    let pat = format!("{}/*.jsonl", sdir.to_string_lossy().replace('\\', "/"));
    let sf = text_provider("sf", &[], &format!(
        "[env]
FAKE_SESSION_DIR = '{}'
[output]
format = \"text\"
session_file = '{pat}'
[resume]
args = [\"--resume\", \"{{session}}\"]
",
        sdir.to_string_lossy()));
    let cont = text_provider("cont", &[], "[continue]
args = [\"--continue-last\"]
");
    let h = H::start(&[("sf", sf), ("cont", cont)], "").await;
    // stale file from before the run must not be picked
    std::fs::write(sdir.join("old-session.jsonl"), "{}").unwrap();
    let t = std::time::SystemTime::now() - Duration::from_secs(3600);
    let f = std::fs::File::options().write(true).open(sdir.join("old-session.jsonl")).unwrap();
    f.set_modified(t).unwrap();
    drop(f);
    let id = start(&h, json!({"prompt": "hi", "cwd": cwd(), "provider": "sf"})).await;
    let (_, v) = h.call("task_result", json!({"task_id": id, "wait_s": 30})).await;
    let s = v["session"].as_str().expect("session from file").to_string();
    assert!(s.starts_with("sess-"), "{v}");
    h.call("continue_task", json!({"task_id": id, "prompt": "ARGS"})).await;
    let (_, v) = h.call("task_result", json!({"task_id": id, "wait_s": 30})).await;
    assert!(v["answer"].as_str().unwrap().contains(&format!("\"--resume\",\"{s}\"")), "{v}");

    // no session id at all: [continue] is used
    let id = start(&h, json!({"prompt": "hi", "cwd": cwd(), "provider": "cont"})).await;
    h.call("task_result", json!({"task_id": id, "wait_s": 30})).await;
    let (ok, v) = h.call("continue_task", json!({"task_id": id, "prompt": "ARGS"})).await;
    assert!(ok, "{v}");
    let (_, v) = h.call("task_result", json!({"task_id": id, "wait_s": 30})).await;
    assert!(v["answer"].as_str().unwrap().contains("--continue-last"), "{v}");
    // neither: a clear error
    let ft = text_provider("plainx", &[], "");
    h.write_provider("plainx", &ft);
    let id = start(&h, json!({"prompt": "hi", "cwd": cwd(), "provider": "plainx"})).await;
    h.call("task_result", json!({"task_id": id, "wait_s": 30})).await;
    let (ok, v) = h.call("continue_task", json!({"task_id": id, "prompt": "x"})).await;
    assert!(!ok && v.as_str().unwrap().contains("no session id"), "{v}");
}

#[tokio::test]
async fn session_saved_mid_turn_and_safe_restart() {
    let h = harness().await;
    let id = start(&h, json!({"prompt": "HOLD:20", "cwd": cwd(), "provider": "fj"})).await;
    // The session id is stored while the turn is still running.
    let mut st = json!({});
    for _ in 0..100 {
        st = h.call("task_status", json!({"task_id": id})).await.1;
        if st["session"].is_string() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(st["state"], "running", "{st}");
    assert!(st["session"].as_str().unwrap().starts_with("sess-"), "{st}");

    // A restart is refused while it runs...
    let c = reqwest::Client::new();
    let r = c.post(format!("{}/admin/restart", h.base)).bearer_auth(&h.key).send().await.unwrap();
    assert_eq!(r.status(), 409);
    let v: Value = r.json().await.unwrap();
    assert!(v["active_tasks"][0].as_str().unwrap().starts_with(&id), "{v}");
    assert!(!h.app.shutdown.is_cancelled());
    // ...and goes ahead with force.
    let r = c.post(format!("{}/admin/restart?force=1", h.base)).bearer_auth(&h.key).send().await.unwrap();
    assert!(r.status().is_success());
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert!(h.app.shutdown.is_cancelled());
    assert!(h.app.restart_requested.load(std::sync::atomic::Ordering::SeqCst));
}

#[tokio::test]
async fn lowered_mode_is_reported_while_running() {
    let h = harness().await;
    let id = start(&h, json!({"prompt": "HOLD:3", "cwd": cwd(), "provider": "fj", "mode": "allow"})).await;
    let st = wait_state(&h, &id, &["running"], 15).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (_, st2) = h.call("task_status", json!({"task_id": id})).await;
    assert_eq!(st2["mode"], "auto", "effective mode set at start: {st} {st2}");
    assert_eq!(st2["mode_requested"], "allow");
    assert_eq!(st2["turn_state"], "running");
    h.call("task_result", json!({"task_id": id, "wait_s": 30})).await;
    let (_, log) = h.call("task_log", json!({"task_id": id})).await;
    assert!(log["text"].as_str().unwrap().contains("mode allow was requested; fj runs with auto (its max is auto)"), "{log}");
}

#[tokio::test]
async fn two_questions_at_once_are_answered_one_after_the_other() {
    let h = harness().await;
    let id = start(&h, json!({"prompt": "ASK_BOTH", "cwd": cwd(), "provider": "fj"})).await;
    let mut seen = vec![];
    for _ in 0..2 {
        let st = wait_state(&h, &id, &["needs_input"], 20).await;
        seen.push(st["pending_question"]["tool"].as_str().unwrap().to_string());
        assert!(h.call("respond", json!({"task_id": id, "answer": "allow"})).await.0);
    }
    seen.sort();
    assert_eq!(seen, ["Bash", "Edit"]);
    let (_, r) = h.call("task_result", json!({"task_id": id, "wait_s": 30})).await;
    assert!(r["answer"].as_str().unwrap().contains("allow allow"), "{r}");
}

/// A repo with one commit.
fn repo() -> String {
    let repo = cwd();
    let g = |args: &[&str]| relay::changes::git(std::path::Path::new(&repo), args).unwrap();
    g(&["init", "-q", "-b", "main"]);
    g(&["config", "user.name", "t"]);
    g(&["config", "user.email", "t@t"]);
    std::fs::write(format!("{repo}/a.txt"), "one\n").unwrap();
    g(&["add", "."]);
    g(&["commit", "-qm", "init"]);
    repo
}

#[tokio::test]
async fn a_merge_takes_commits_on_a_branch_the_agent_made_and_never_drops_any() {
    let h = harness().await;
    let repo = repo();
    let isolated = async || {
        let id = start(&h, json!({"prompt": "hi", "cwd": repo, "provider": "fj", "isolate": true})).await;
        wait_state(&h, &id, &["done"], 30).await;
        let (_, st) = h.call("task_status", json!({"task_id": id})).await;
        let wt = std::path::PathBuf::from(st["cwd"].as_str().unwrap());
        (id, wt)
    };
    let commit = |wt: &std::path::Path, f: &str| {
        std::fs::write(wt.join(f), "x\n").unwrap();
        relay::changes::git(wt, &["add", "."]).unwrap();
        relay::changes::git(wt, &["commit", "-qm", f]).unwrap();
    };
    let (id, wt) = isolated().await;
    relay::changes::git(&wt, &["switch", "-qc", "mine"]).unwrap();
    commit(&wt, "new.txt");
    let (ok, v) = h.call("task_merge", json!({"task_id": id})).await;
    assert!(ok && std::path::Path::new(&format!("{repo}/new.txt")).exists(), "{v}");
    // Two lines of work: it says so, and both are still there.
    let (id, wt) = isolated().await;
    relay::changes::git(&wt, &["switch", "-qc", "other"]).unwrap();
    commit(&wt, "b.txt");
    relay::changes::git(&wt, &["switch", "-q", &format!("relay/{id}")]).unwrap();
    commit(&wt, "c.txt");
    relay::changes::git(&wt, &["switch", "-q", "other"]).unwrap();
    let (ok, v) = h.call("task_merge", json!({"task_id": id})).await;
    assert!(!ok && v.as_str().unwrap().contains("left its branch") && wt.join("b.txt").exists(), "{v}");
}

#[tokio::test]
async fn a_folder_another_task_works_in_stays() {
    let h = harness().await;
    let id = start(&h, json!({"prompt": "hi", "cwd": repo(), "provider": "fj", "isolate": true})).await;
    wait_state(&h, &id, &["done"], 30).await;
    let (_, st) = h.call("task_status", json!({"task_id": id})).await;
    let next = start(&h, json!({"prompt": "SLOW", "cwd": st["cwd"], "provider": "fj"})).await;
    wait_state(&h, &next, &["running"], 30).await;
    for tool in ["task_merge", "task_discard"] {
        let (ok, v) = h.call(tool, json!({"task_id": id})).await;
        assert!(!ok && v.as_str().unwrap().contains(&next), "{tool}: {v}");
    }
    h.call("cancel", json!({"task_id": next})).await;
    let (ok, v) = h.call("task_discard", json!({"task_id": id})).await;
    assert!(ok, "{v}");
    let (_, st) = h.call("task_status", json!({"task_id": next})).await;
    assert!(std::path::Path::new(st["cwd"].as_str().unwrap()).is_dir(), "it goes on where the folder came from: {st}");
}

#[tokio::test]
async fn a_restart_waits_for_questions_too() {
    let h = harness().await;
    let q = h.call("ask", json!({"prompt": "SLEEP:3", "provider": "fj"}));
    let restart = async {
        tokio::time::sleep(Duration::from_millis(1200)).await;
        reqwest::Client::new().post(format!("{}/admin/restart", h.base)).bearer_auth(&h.key).send().await.unwrap()
    };
    let ((ok, v), r) = tokio::join!(q, restart);
    assert!(ok, "{v}");
    assert_eq!(r.status(), 409);
    assert!(r.text().await.unwrap().contains("a question to fj from"));
}

#[test]
fn a_snapshot_sees_staged_edited_and_new_files_but_no_ignored_ones() {
    let repo = repo();
    let p = std::path::Path::new(&repo);
    let w = |f: &str, t: &str| std::fs::write(p.join(f), t).unwrap();
    w(".gitignore", "skip.txt\n");
    let before = relay::changes::snapshot(p).unwrap();
    w("a.txt", "two\n"); // as long as before
    w("new.txt", "x");
    w("staged.txt", "x");
    w("skip.txt", "x");
    relay::changes::git(p, &["add", "staged.txt"]).unwrap();
    let staged = relay::changes::git(p, &["status", "--porcelain"]).unwrap();
    let c = relay::changes::compare(&before, &relay::changes::snapshot(p).unwrap(), true).unwrap();
    assert_eq!((c.modified, c.added), (vec!["a.txt".to_string()], vec!["new.txt".to_string(), "staged.txt".into()]));
    assert_eq!(relay::changes::git(p, &["status", "--porcelain"]).unwrap(), staged, "the repo's own index is untouched");
}
