//! R7 integration tests: an `ask` with a named team. The asked model leads (its `MCP` lines call `assign`), its agents
//! run on providers of their own, and all of it ends with the ask.

mod common;
use common::*;
use rmcp::{
    ClientHandler, ServiceExt,
    model::{CallToolRequestParams, ProgressNotificationParam},
    service::{NotificationContext, RoleClient},
    transport::{StreamableHttpClientTransport, streamable_http_client::StreamableHttpClientTransportConfig},
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Default)]
struct Rec(Arc<Mutex<Vec<Value>>>);

impl ClientHandler for Rec {
    #[allow(refining_impl_trait)]
    fn on_progress(&self, p: ProgressNotificationParam, _: NotificationContext<RoleClient>) -> impl std::future::Future<Output = ()> + Send + '_ {
        if let Some(v) = p.message.as_deref().and_then(|m| m.strip_prefix('\u{1d}')).and_then(|m| serde_json::from_str(m).ok()) {
            self.0.lock().unwrap().push(v);
        }
        std::future::ready(())
    }
}

const LEAD: &str = "[agents]\nargs = [\"--own\"]\noff = [\"--own-off\"]\nteam = [\"--mcp-config\", \"{relay_mcp_config}\"]\n";
const NI: &str = "[needs_input]\nmode = \"permission-prompt-tool\"\nargs = [\"--mcp-config\", \"{relay_mcp_config}\"]\n";

async fn harness() -> H {
    H::start(&[("lead", json_provider("lead", &[], LEAD)), ("one", json_provider("one", &[], NI).replace("concurrency = 2", "concurrency = 1")), ("two", json_provider("two", &[], NI)), ("text", text_provider("text", &[], "[resume]\nargs = [\"--resume\", \"{session}\"]\n").replace("[limits]", "[output]\nsession_regex = 'session (\\S+)'\n[limits]"))], "").await
}

fn mcp(tool: &str, args: Value) -> String {
    format!("MCP {}\n", json!({"tool": tool, "args": args}))
}

fn assign(parts: &[(&str, &str)]) -> String {
    let parts: Vec<Value> = parts.iter().map(|(a, t)| json!({"agent": a, "title": format!("Part of {a}"), "task": t})).collect();
    mcp("assign", json!({"parts": parts}))
}

fn team() -> Value {
    json!([{"name": "Maya", "role": "Researcher", "about": "Reads and explains.", "provider": "one", "model": "m1", "mode": "readonly"},
           {"name": "Omar", "role": "Developer", "provider": "two", "mode": "auto"},
           {"name": "Lena", "role": "Tester"}])
}

/// The ask's answer, with the events that came while it ran.
async fn ask(h: &H, rec: &Rec, prompt: String, more: Value) -> (bool, Value) {
    let t = StreamableHttpClientTransport::from_config(StreamableHttpClientTransportConfig::with_uri(format!("{}/mcp", h.base)).auth_header(h.key.clone()));
    let client = rec.clone().serve(t).await.expect("connect");
    let mut args = json!({"prompt": prompt, "provider": "lead", "stream": true, "events": true, "mode": "auto", "team": team(), "cwd": tmpdir("cwd")});
    args.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    let r = client.call_tool(CallToolRequestParams::new("ask").with_arguments(args.as_object().unwrap().clone())).await.expect("ask");
    tokio::time::sleep(Duration::from_millis(300)).await;
    let text = r.content[0].as_text().unwrap().text.clone();
    (r.is_error != Some(true), serde_json::from_str(&text).unwrap_or(json!(text)))
}

async fn wait_for<T>(f: impl Fn() -> Option<T>) -> Option<T> {
    for _ in 0..150 {
        if let Some(v) = f() {
            return Some(v);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    None
}

fn of<'a>(events: &'a [Value], name: &str) -> Vec<&'a Value> {
    let id = &events.iter().find(|e| e["name"] == name).unwrap_or_else(|| panic!("{name} never started: {events:?}"))["agent"];
    events.iter().filter(|e| e["agent"] == *id).collect()
}

#[tokio::test]
async fn each_works_on_its_own_model_and_all_report_to_the_lead() {
    let h = harness().await;
    let rec = Rec::default();
    let (ok, v) = ask(&h, &rec, assign(&[("Maya", "ARGS"), ("omar", "TOOL look"), ("Lena", "check it")]) + "lead", json!({})).await;
    assert!(ok, "{v}");
    let a = v["answer"].as_str().unwrap();
    assert!(a.contains("## Maya (Researcher): Part of Maya") && a.contains("## Omar (Developer)") && a.contains("## Lena (Tester)"), "{a}");
    assert!(a.contains(r#""--mode","readonly""#) && a.contains(r#""--model","m1""#), "Maya only reads, on her own model: {a}");
    assert!(a.contains("you are Omar, the Developer") && a.contains("Maya (Researcher), Lena (Tester)"), "{a}");
    assert!(a.contains("you lead a team") && a.contains("- Maya, Researcher: Reads and explains. Only reads. (one m1)") && a.contains("- Lena, Tester (fake-default)"), "{a}");
    let ev = rec.0.lock().unwrap().clone();
    let maya = of(&ev, "Maya");
    assert_eq!((&maya[0]["state"], &maya[0]["role"], &maya[0]["provider"], &maya[0]["model"]), (&json!("running"), &json!("Researcher"), &json!("one"), &json!("m1")));
    assert!(maya[0]["stop"].is_string() && maya.last().unwrap()["state"] == "done" && maya.last().unwrap()["tokens"].as_u64() > Some(0), "{maya:?}");
    assert_eq!(of(&ev, "Lena")[0]["provider"], "lead", "nothing said: as the chat");
    assert!(of(&ev, "Omar").iter().any(|e| e["step"].is_string()), "{ev:?}");
}

#[tokio::test]
async fn the_asks_mode_caps_its_agents_and_its_clis_own_are_off() {
    let h = harness().await;
    let rec = Rec::default();
    let (ok, v) = ask(&h, &rec, assign(&[("Omar", "ARGS")]) + "x", json!({"mode": "readonly"})).await;
    assert!(ok && v["answer"].as_str().unwrap().contains(r#""--mode","readonly""#), "{v}");
    let (_, v) = ask(&h, &rec, "ARGS".into(), json!({"agents": 3})).await;
    let a = v["answer"].as_str().unwrap();
    assert!(a.contains("--own-off") && !a.contains("\"--own\""), "{a}");
    // A provider without `team` leads nobody: it runs as before.
    let (ok, v) = ask(&h, &rec, "hello".into(), json!({"provider": "two"})).await;
    assert_eq!((ok, v["answer"].as_str().unwrap()), (true, "echo: hello"));
}

#[tokio::test]
async fn they_run_at_the_same_time_and_a_second_part_goes_on_in_the_session() {
    let h = harness().await;
    let rec = Rec::default();
    let two = json!([{"name": "A", "role": "x", "provider": "one"}, {"name": "B", "role": "x", "provider": "one"}, {"name": "C", "role": "x", "provider": "one"}]);
    let from = Instant::now();
    let (ok, v) = ask(&h, &rec, assign(&[("A", "SLEEP:4"), ("B", "SLEEP:4"), ("C", "SLEEP:4")]) + &assign(&[("A", "ARGS again")]) + "x", json!({"team": two})).await;
    assert!(ok, "{v}");
    assert!(from.elapsed() < Duration::from_secs(12), "one after another: {:?}", from.elapsed());
    let a = v["answer"].as_str().unwrap();
    assert!(a.contains("--resume") && a.matches("## A (x)").count() == 2 && a.matches("## B (x)").count() == 1, "{a}");
}

#[tokio::test]
async fn an_agent_still_knows_its_work_in_the_conversations_next_ask() {
    let h = harness().await;
    let rec = Rec::default();
    let cwd = json!(tmpdir("conv"));
    let more = |c: &str| json!({"conversation": c, "cwd": cwd});
    let said = |v: &Value| v["answer"].as_str().unwrap().to_string();
    let (ok, v) = ask(&h, &rec, assign(&[("Maya", "look")]) + "x", more("t1")).await;
    assert!(ok && !said(&v).contains("Still knows"), "{v}");
    // On in her session, and still one of the team: her steps and report come through.
    rec.0.lock().unwrap().clear();
    let (_, v) = ask(&h, &rec, assign(&[("Maya", "ARGS"), ("Omar", "ARGS")]) + "x", more("t1")).await;
    let a = said(&v);
    assert!(a.contains("Only reads. Still knows its earlier work for you. (one m1)") && a.matches("Still knows").count() == 1, "{a}");
    assert_eq!(a.matches("--resume").count(), 1, "{a}");
    let ev = rec.0.lock().unwrap().clone();
    assert_eq!(of(&ev, "Maya").last().unwrap()["state"], "done", "{ev:?}");
    // Another conversation, none, or another model: from the start.
    let mut other = team();
    other[0]["model"] = json!("m2");
    let mut changed = more("t1");
    changed["team"] = other;
    for m in [more("t2"), json!({"cwd": cwd}), changed] {
        let (_, v) = ask(&h, &rec, assign(&[("Maya", "ARGS")]) + "x", m).await;
        assert!(!said(&v).contains("--resume"), "{v}");
    }
}

#[tokio::test]
async fn one_stopped_goes_on_in_the_next_ask() {
    let h = harness().await;
    let rec = Rec::default();
    let more = json!({"conversation": "t", "cwd": tmpdir("conv")});
    let stop = async {
        let id = wait_for(|| rec.0.lock().unwrap().iter().find(|e| e["name"] == "Omar").map(|e| e["stop"].clone())).await.expect("Omar started");
        tokio::time::sleep(Duration::from_millis(2500)).await;
        assert!(h.call("stop_agent", json!({"agent": id})).await.0);
    };
    let busy = format!("PIDFILE:{}", tmpdir("pid").join("pid").display()); // its session is known, then it hangs
    let (_, ()) = tokio::join!(ask(&h, &rec, assign(&[("Omar", &busy)]) + "x", more.clone()), stop);
    let (_, v) = ask(&h, &rec, assign(&[("Omar", "ARGS")]) + "x", more).await;
    assert!(v["answer"].as_str().unwrap().contains("--resume"), "{v}");
}

#[tokio::test]
async fn one_is_stopped_and_the_lead_is_told() {
    let h = harness().await;
    let rec = Rec::default();
    let prompt = assign(&[("Maya", "SLEEP:60"), ("Omar", "quick")]) + &assign(&[("Maya", "again")]) + "x";
    let stop = async {
        let id = wait_for(|| rec.0.lock().unwrap().iter().find(|e| e["name"] == "Maya").map(|e| e["stop"].clone())).await.expect("Maya started");
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(!h.call("stop_agent", json!({"agent": "ask-nobody-1"})).await.0);
        let (ok, v) = h.call("stop_agent", json!({"agent": id})).await;
        assert!(ok, "{v}");
        assert!(!h.call("stop_agent", json!({"agent": id})).await.0, "only once");
    };
    let ((ok, v), ()) = tokio::join!(ask(&h, &rec, prompt, json!({})), stop);
    let a = v["answer"].as_str().unwrap();
    assert!(ok && a.contains("The person stopped it") && a.contains("the person stopped Maya: leave it") && a.contains("## Omar (Developer)"), "{a}");
    let ev = rec.0.lock().unwrap().clone();
    assert_eq!(of(&ev, "Maya").iter().filter(|e| e["state"] == "stopped").count(), 1, "{ev:?}");
}

#[tokio::test]
async fn an_agent_asks_the_lead_and_another_by_name() {
    let h = harness().await;
    let rec = Rec::default();
    let maya = mcp("message", json!({"to": "lead", "text": "which branch?"})) + &mcp("inbox", json!({"wait_s": 20})) + "x";
    let prompt = assign(&[("Maya", &maya)]) + "MCP {\"sleep\": 1500}\n" + &mcp("message", json!({"to": "Maya", "text": "the dev one"})) + &assign(&[]) + "x";
    let (ok, v) = ask(&h, &rec, prompt, json!({})).await;
    let a = v["answer"].as_str().unwrap();
    assert!(ok && a.contains("Message from agent Maya (Researcher)") && a.contains("> which branch?") && a.contains("Still working: Maya."), "{a}");
    assert!(a.contains("> the dev one") && a.contains("Message from agent lead"), "{a}");
}

#[tokio::test]
async fn wrong_calls_start_nobody_and_other_tools_are_closed() {
    let h = harness().await;
    let rec = Rec::default();
    let run = mcp("run_task", json!({"prompt": "x", "cwd": "C:/", "provider": "one"}));
    let perm = "ASK_PERMISSION";
    let prompt = assign(&[("Maya", "x"), ("Bob", "x")]) + &assign(&[("Maya", "x"), ("maya", "x")]) + &run + &assign(&[("Omar", &(run.clone() + perm))]) + "x";
    let (ok, v) = ask(&h, &rec, prompt, json!({})).await;
    let a = v["answer"].as_str().unwrap();
    assert!(ok && a.contains("no agent is called Bob. Yours: Maya, Omar, Lena") && a.contains("Maya is there twice"), "{a}");
    assert_eq!(a.matches("run_task is not for an agent of an ask").count(), 2, "{a}");
    assert!(a.contains("permission: deny"), "nobody is there to ask: {a}");
    assert!(!rec.0.lock().unwrap().iter().any(|e| e["name"] == "Maya"));
    let (_, tools) = (0, h.client.list_all_tools().await.unwrap());
    assert!(!tools.iter().any(|t| t.name == "assign") && tools.iter().any(|t| t.name == "run_task"), "a client leads nobody");
    for bad in [json!([{"name": "lead", "role": "x"}]), json!([{"name": "A", "role": "x"}, {"name": "a", "role": "x"}])] {
        assert!(!ask(&h, &rec, "x".into(), json!({"team": bad})).await.0);
    }
    let (ok, v) = ask(&h, &rec, assign(&[("A", "x")]) + "x", json!({"team": [{"name": "A", "role": "x", "provider": "nope"}]})).await;
    assert!(ok && v["answer"].as_str().unwrap().contains("It failed: unknown provider 'nope'"), "{v}");
}

#[tokio::test]
async fn a_cancelled_ask_takes_its_agents_along() {
    let h = harness().await;
    let pidfile = tmpdir("pid").join("pid");
    let args = json!({"prompt": assign(&[("Omar", &format!("PIDFILE:{}", pidfile.display()))]) + "x", "provider": "lead", "mode": "auto", "team": team()});
    let req = rmcp::model::ClientRequest::CallToolRequest(rmcp::model::Request::new(CallToolRequestParams::new("ask").with_arguments(args.as_object().unwrap().clone())));
    let call = h.client.send_cancellable_request(req, Default::default()).await.expect("sent");
    let pid = wait_for(|| std::fs::read_to_string(&pidfile).ok().filter(|s| !s.is_empty())).await.expect("it runs");
    let alive = || String::from_utf8_lossy(&std::process::Command::new("tasklist").args(["/FI", &format!("PID eq {pid}"), "/NH"]).output().unwrap().stdout).contains("fake-cli");
    assert!(alive());
    call.cancel(Some("stop".into())).await.expect("cancelled");
    assert!(wait_for(|| (!alive()).then_some(())).await.is_some(), "Omar still runs after the ask was cancelled");
}

#[tokio::test]
async fn a_message_answered_after_the_part_doesnt_replace_its_report() {
    let h = harness().await;
    let rec = Rec::default();
    // Omar's message is waiting when Maya's part ends: she answers it in a turn of its own.
    let parts = [("Maya", "SLEEP:4\nthe report".to_string()), ("Omar", mcp("message", json!({"to": "Maya", "text": "a question"})) + "x")];
    let (ok, v) = ask(&h, &rec, assign(&[("Maya", &parts[0].1), ("Omar", &parts[1].1)]) + "x", json!({"team": [
        {"name": "Maya", "role": "r", "provider": "text"}, {"name": "Omar", "role": "d", "provider": "two"}]})).await;
    let a = v["answer"].as_str().unwrap();
    let (report, later) = (a.find("the report"), a.find("Later, after a message:"));
    assert!(ok && report.is_some() && later > report, "{a}");
}

#[tokio::test]
async fn one_that_failed_starts_over() {
    let h = harness().await;
    let rec = Rec::default();
    let more = json!({"conversation": "t", "cwd": tmpdir("conv")});
    let (_, v) = ask(&h, &rec, assign(&[("Omar", "FAIL")]) + &assign(&[("Omar", "ARGS")]) + "x", more.clone()).await;
    let a = v["answer"].as_str().unwrap();
    assert!(a.contains("It failed") && !a.contains("--resume"), "{a}");
    ask(&h, &rec, assign(&[("Omar", "FAIL")]) + "x", more.clone()).await;
    let (_, v) = ask(&h, &rec, assign(&[("Omar", "ARGS")]) + "x", more).await;
    assert!(!v["answer"].as_str().unwrap().contains("--resume"), "{v}");
}

#[tokio::test]
async fn two_asks_at_once_dont_share_an_agent() {
    let h = harness().await;
    let (a, b) = (Rec::default(), Rec::default());
    let more = json!({"conversation": "t", "cwd": tmpdir("conv")});
    ask(&h, &a, assign(&[("Omar", "x")]) + "x", more.clone()).await;
    let p = || assign(&[("Omar", "SLEEP:3 ARGS")]) + "x";
    let ((_, x), (_, y)) = tokio::join!(ask(&h, &a, p(), more.clone()), ask(&h, &b, p(), more));
    let on = [x, y].iter().filter(|v| v["answer"].as_str().unwrap().contains("--resume")).count();
    assert_eq!(on, 1);
}

fn repo() -> std::path::PathBuf {
    let dir = tmpdir("repo");
    let g = |a: &[&str]| relay::changes::git(&dir, a).unwrap();
    for a in [&["init", "-q", "-b", "main"][..], &["config", "user.name", "t"], &["config", "user.email", "t@t"]] {
        g(a);
    }
    std::fs::write(dir.join("a.txt"), "one\n").unwrap();
    g(&["add", "."]);
    g(&["commit", "-qm", "init"]);
    dir
}

#[tokio::test]
async fn agents_that_edit_have_their_own_copies_and_it_comes_together() {
    let h = harness().await;
    let rec = Rec::default();
    let dir = repo();
    std::fs::write(dir.join("open.txt"), "not committed\n").unwrap();
    let more = json!({"cwd": dir, "isolate": true, "conversation": "c"});
    let (ok, v) = ask(&h, &rec, assign(&[("Omar", "EDIT:omar.txt"), ("Lena", "EDIT:lena.txt"), ("Maya", "look")]) + &assign(&[("Omar", "EDIT:again.txt")]) + "x", more.clone()).await;
    let a = v["answer"].as_str().unwrap();
    assert!(ok && a.contains("its changes are in the folder: omar.txt") && a.contains("its changes are in the folder: lena.txt") && a.contains("folder: again.txt"), "{a}");
    assert_eq!(a.matches("your own copy of").count(), 2, "Maya only reads: {a}");
    for f in ["omar.txt", "lena.txt", "again.txt", "open.txt"] {
        assert!(dir.join(f).exists(), "{f}");
    }
    // What each did, by its own turns, also once its copy is gone.
    let known = |at: usize| rec.0.lock().unwrap().iter().filter(|e| e["last"].is_i64()).nth(at).cloned().unwrap();
    let mine = |e: Value| json!({"task_id": e["task"], "from_turn": e["turn"], "to_turn": e["last"], "files": true});
    let omar = (0..4).map(known).filter(|e| h.app.db.turns(e["task"].as_str().unwrap()).unwrap().len() == 2).map(mine).collect::<Vec<_>>();
    let of = |v: &Value| v["files"]["lines"].as_array().unwrap().iter().map(|l| l[0].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!(of(&h.call("task_changes", omar[0].clone()).await.1), ["omar.txt"]);
    let id = omar[1]["task_id"].as_str().unwrap();
    let wt = h.app.db.task_get(id).unwrap().unwrap().worktree.unwrap();
    std::fs::rename(&wt, format!("{wt}-away")).unwrap();
    let (ok, v) = h.call("task_changes", omar[1].clone()).await;
    assert!(ok && of(&v) == ["again.txt"], "{v}");
    std::fs::rename(format!("{wt}-away"), &wt).unwrap();
    // Same lines, different text: the one that comes second resolves it, and what it can't stays in its copy.
    let mut team = team();
    team[1]["model"] = json!("m-omar");
    team[2]["model"] = json!("m-lena");
    team[2]["provider"] = json!("one");
    let mut more = more;
    more["team"] = team;
    let (_, v) = ask(&h, &rec, assign(&[("Omar", "EDIT:same.txt"), ("Lena", "SLEEP:3 EDIT:same.txt")]) + "x", more).await;
    let a = v["answer"].as_str().unwrap();
    assert!(a.contains("its changes are in the folder: same.txt") && a.contains("NOT in the folder (others changed the same lines of same.txt)"), "{a}");
    assert_eq!(std::fs::read_to_string(dir.join("same.txt")).unwrap().trim(), "edited by fake-cli (m-omar)");
    let ev = rec.0.lock().unwrap().clone();
    assert!(ev.iter().any(|e| e["step"] == "Resolving same.txt"), "{ev:?}");
    // Done with: the copies whose changes are all in go, the other stays.
    relay::cleanup::sweep(&h.app, chrono::Utc::now() + chrono::Duration::hours(3));
    let left = std::fs::read_dir(h.app.paths.worktrees()).unwrap().flatten().filter(|e| e.path().is_dir()).count();
    assert_eq!(left, 1);
}

#[tokio::test]
async fn the_person_is_asked_what_an_agent_may_do() {
    let h = harness().await;
    let rec = Rec::default();
    let answer = async {
        let q = wait_for(|| rec.0.lock().unwrap().iter().find(|e| e["question"].is_object()).cloned()).await.expect("a question");
        assert_eq!(q["question"], json!({"tool": "Bash", "input": {"command": "echo hi"}}));
        assert!(q["agent"].is_string());
        assert!(h.call("respond", json!({"task_id": q["task"], "answer": "allow"})).await.0);
    };
    let ((ok, v), ()) = tokio::join!(ask(&h, &rec, assign(&[("Omar", "ASK_PERMISSION")]) + "x", json!({"questions": true})), answer);
    assert!(ok && v["answer"].as_str().unwrap().contains("permission: allow"), "{v}");
    assert!(rec.0.lock().unwrap().iter().any(|e| e.get("question") == Some(&Value::Null)), "answered");
}

fn job_of(rec: &Rec) -> Option<String> {
    rec.0.lock().unwrap().iter().find_map(|e| e["job"].as_str().map(String::from))
}

#[tokio::test]
async fn a_job_goes_on_without_its_caller_and_can_be_followed() {
    let h = harness().await;
    let rec = Rec::default();
    let (ok, v) = ask(&h, &rec, "TOOL hi".into(), json!({"job": "my-job-0000", "team": null})).await;
    assert!(ok && v["answer"] == "echo: TOOL hi" && v["session"].is_string() && v["tokens_out"] == 34, "{v}");
    assert!(rec.0.lock().unwrap().iter().any(|e| e["session"].is_string()));
    // The caller goes away in the middle.
    let rec = Rec::default();
    {
        let going = ask(&h, &rec, assign(&[("Omar", "SLEEP:3\nTOOL done")]) + "x", json!({"job": "my-job-0001"}));
        tokio::select! {
            _ = going => panic!("too early"),
            _ = wait_for(|| rec.0.lock().unwrap().iter().any(|e| e["task"].is_string()).then_some(())) => {}
        }
    }
    let id = job_of(&rec).unwrap();
    assert_eq!(id, "ask-my-job-0001");
    // Asked again, it isn't started twice.
    let (ok, v) = ask(&h, &Rec::default(), "something else".into(), json!({"job": "my-job-0001"})).await;
    assert!(ok && v["answer"].as_str().unwrap().contains("## Omar (Developer)"), "{v}");
    let (ok, v) = h.call("follow", json!({"job": id})).await;
    assert!(ok && v["answer"].as_str().unwrap().contains("## Omar (Developer)") && v["job"] == json!(id), "{v}");
    let (_, log) = h.call("task_log", json!({"task_id": id, "stream": "work"})).await;
    assert!(log["text"].as_str().unwrap().contains(r#"\"state\":\"done\""#), "{log}");
    assert!(!h.call("continue_task", json!({"task_id": id, "prompt": "x"})).await.0);
    // `cancel` ends one, agents and all.
    let rec = Rec::default();
    let stop = async {
        let id = wait_for(|| job_of(&rec)).await.unwrap();
        wait_for(|| rec.0.lock().unwrap().iter().any(|e| e["task"].is_string()).then_some(())).await.unwrap();
        assert!(h.call("cancel", json!({"task_id": id})).await.0);
    };
    let ((ok, v), ()) = tokio::join!(ask(&h, &rec, assign(&[("Omar", "SLOW")]) + "x", json!({"job": "my-job-0002"})), stop);
    assert!(!ok && v["error"]["kind"] == "cancelled", "{v}");
    let (_, running) = h.call("tasks", json!({"state": "running"})).await;
    assert_eq!(running, json!([]));
}

#[tokio::test]
async fn a_job_and_its_agents_outlive_a_restart_of_relay() {
    let h = harness().await;
    let rec = Rec::default();
    // The lead's own call breaks off with Relay, as a CLI's would: it goes on waiting with no parts.
    let prompt = assign(&[("Omar", "SLEEP:6\nTOOL omar is done")]) + "MCP {\"sleep\": 4000}\n" + &assign(&[]) + "the end";
    {
        let going = ask(&h, &rec, prompt, json!({"job": "my-job-0003"}));
        tokio::select! {
            _ = going => panic!("too early"),
            _ = wait_for(|| rec.0.lock().unwrap().iter().any(|e| e["task"].is_string()).then_some(())) => {}
        }
    }
    let id = job_of(&rec).unwrap();
    let port = *h.app.port.lock().unwrap();
    h.app.shutdown.cancel();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let app = relay::app::App::open(relay::paths::Paths::at(&h.dir)).unwrap();
    let mut up = None;
    for _ in 0..50 {
        match relay::server::start(app.clone(), port).await {
            Ok(x) => {
                up = Some(x);
                break;
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
    up.expect("the port is free again");
    relay::tasks::on_start(&app).await;
    let client = connect(&h.base, &h.key).await.unwrap();
    let (ok, v) = call_with(&client, "follow", json!({"job": id})).await;
    let a = v["answer"].as_str().unwrap_or_default();
    assert!(ok && a.contains("omar is done") && a.contains("## Omar (Developer): Part of Omar"), "{v}");
    let (_, log) = call_with(&client, "task_log", json!({"task_id": id, "stream": "work"})).await;
    // (Here twice: the old Relay's watcher lives on in the test's process.)
    assert!(log["text"].as_str().unwrap().contains(r#"\"state\":\"done\""#), "{log}");
}

#[tokio::test]
async fn old_work_goes_and_running_or_unmerged_work_stays() {
    let h = harness().await;
    let run = async |args: Value| h.call("run_task", args).await.1["task_id"].as_str().unwrap().to_string();
    let done = run(json!({"prompt": "TOOL", "cwd": tmpdir("cwd"), "provider": "two"})).await;
    let merged = run(json!({"prompt": "EDIT:x.txt", "cwd": repo(), "provider": "two", "isolate": true})).await;
    for id in [&done, &merged] {
        h.call("task_result", json!({"task_id": id, "wait_s": 30})).await;
    }
    let busy = run(json!({"prompt": "HOLD:30", "cwd": tmpdir("cwd"), "provider": "two"})).await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    let raw = |id: &str| h.app.paths.task_dir(id).join("turn-1/host/stdout.log");
    assert!(!raw(&done).exists(), "kept twice only while it runs");
    assert!(raw(&busy).exists());
    let (_, log) = h.call("task_log", json!({"task_id": done, "stream": "events"})).await;
    assert!(log["text"].as_str().unwrap().contains("tool_use"));
    let now = chrono::Utc::now();
    assert_eq!(relay::cleanup::sweep(&h.app, now + chrono::Duration::days(29)), 0);
    assert_eq!(relay::cleanup::sweep(&h.app, now + chrono::Duration::days(31)), 1);
    let there = async |id: &str| h.call("task_status", json!({"task_id": id})).await.0;
    assert_eq!((there(&done).await, there(&merged).await, there(&busy).await), (false, true, true));
    h.call("cancel", json!({"task_id": busy})).await;
}
