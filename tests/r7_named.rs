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
