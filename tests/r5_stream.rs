//! Live streaming: `ask` progress notifications and `/events?task=` text.

mod common;
use common::*;
use futures::StreamExt;
use rmcp::{
    ClientHandler, ServiceExt,
    model::{CallToolRequestParams, ProgressNotificationParam},
    service::{NotificationContext, RoleClient},
    transport::{StreamableHttpClientTransport, streamable_http_client::StreamableHttpClientTransportConfig},
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Records the progress notifications it receives.
#[derive(Clone, Default)]
struct Rec(Arc<Mutex<Vec<(f64, String)>>>);

impl ClientHandler for Rec {
    #[allow(refining_impl_trait)]
    fn on_progress(&self, p: ProgressNotificationParam, _: NotificationContext<RoleClient>) -> impl std::future::Future<Output = ()> + Send + '_ {
        self.0.lock().unwrap().push((p.progress, p.message.unwrap_or_default()));
        std::future::ready(())
    }
}

async fn harness() -> H {
    H::start(&[("fj", json_provider("fj", &[], ""))], "").await
}

const DRIPPED: &str = "thinking about it. w0 w1 w2 w3 w4 w5 w6 w7 w8 w9 w10 w11 w12 w13 w14 w15 w16 w17 w18 w19 ";

#[tokio::test]
async fn ask_streams_progress_only_when_asked() {
    let h = harness().await;
    let rec = Rec::default();
    let t = StreamableHttpClientTransport::from_config(StreamableHttpClientTransportConfig::with_uri(format!("{}/mcp", h.base)).auth_header(h.key.clone()));
    let client = rec.clone().serve(t).await.expect("connect");

    // rmcp's client puts a progress token on every call: `stream` is the switch.
    let args = |p: &str, stream: bool| json!({"prompt": p, "provider": "fj", "stream": stream}).as_object().unwrap().clone();
    let r = client.call_tool(CallToolRequestParams::new("ask").with_arguments(args("DRIP:20", true))).await.expect("ask");
    let v: Value = serde_json::from_str(&r.content[0].as_text().unwrap().text).unwrap();
    assert_eq!(v["answer"], "echo: DRIP:20", "{v}");
    tokio::time::sleep(Duration::from_millis(300)).await;

    let got = rec.0.lock().unwrap().clone();
    let text: String = got.iter().map(|(_, m)| m.as_str()).collect();
    assert_eq!(text, DRIPPED, "progress messages join into the streamed text: {got:?}");
    assert!(got.len() >= 2 && got.len() < 21, "grouped, not one per piece: {} messages", got.len());
    assert!(got.windows(2).all(|w| w[0].0 < w[1].0), "progress only goes up: {got:?}");
    assert_eq!(got.last().unwrap().0 as usize, DRIPPED.len());

    // Without stream=true: no progress messages (though the call has a token), same answer.
    rec.0.lock().unwrap().clear();
    let r = client.call_tool(CallToolRequestParams::new("ask").with_arguments(args("DRIP:3", false))).await.expect("ask");
    assert!(r.content[0].as_text().unwrap().text.contains("echo: DRIP:3"));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(rec.0.lock().unwrap().is_empty());
}

/// SSE blocks as (event, data).
fn sse_events(raw: &str) -> Vec<(String, Value)> {
    raw.replace("\r\n", "\n")
        .split("\n\n")
        .filter_map(|b| {
            let ev = b.lines().find_map(|l| l.strip_prefix("event:")).map(|s| s.trim().to_string())?;
            let data = b.lines().find_map(|l| l.strip_prefix("data:"))?.trim();
            Some((ev, serde_json::from_str(data).ok()?))
        })
        .collect()
}

async fn open(h: &H, path: &str) -> reqwest::Response {
    let r = reqwest::Client::new().get(format!("{}{path}", h.base)).header("authorization", format!("Bearer {}", h.key)).send().await.unwrap();
    assert!(r.status().is_success());
    r
}

#[tokio::test]
async fn task_text_on_events_with_task_filter_only() {
    let h = harness().await;
    let cwd = tmpdir("cwd").to_string_lossy().to_string();
    let other = h.call("run_task", json!({"prompt": "DRIP:5", "cwd": cwd, "provider": "fj", "notify": false})).await.1["task_id"].as_str().unwrap().to_string();
    let (ok, v) = h.call("run_task", json!({"prompt": "HOLD:2 DRIP:20", "cwd": cwd, "provider": "fj", "notify": false})).await;
    assert!(ok, "{v}");
    let id = v["task_id"].as_str().unwrap().to_string();
    let (mine, plain) = (open(&h, &format!("/events?task={id}")).await, open(&h, "/events").await);

    let read = |resp: reqwest::Response, until: Vec<String>| async move {
        let mut s = resp.bytes_stream();
        let mut seen = String::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        while !until.iter().all(|u| seen.contains(u)) {
            match tokio::time::timeout_at(deadline, s.next()).await {
                Ok(Some(Ok(b))) => seen.push_str(&String::from_utf8_lossy(&b)),
                _ => break,
            }
        }
        seen
    };
    let done = format!("\"state\":\"done\",\"summary\":\"echo: HOLD:2 DRIP:20\"");
    let (mine, plain) = tokio::join!(read(mine, vec!["w19 ".into(), done.clone()]), read(plain, vec![done.clone()]));

    let evs = sse_events(&mine);
    assert!(evs.iter().all(|(_, v)| v["task_id"] == id.as_str()), "only this task: {mine}");
    assert!(evs.iter().any(|(e, v)| e == "task" && v["state"] == "done"), "{mine}");
    let text: Vec<&Value> = evs.iter().filter(|(e, _)| e == "text").map(|(_, v)| v).collect();
    assert!(text.len() >= 2 && text.len() < 21, "grouped: {} text events", text.len());
    assert!(text.windows(2).all(|w| w[0]["next"] == w[1]["offset"]), "positions follow on: {mine}");

    // The streamed text is exactly that stretch of output.log.
    let (_, log) = h.call("task_log", json!({"task_id": id})).await;
    let log = log["text"].as_str().unwrap();
    let (from, to) = (text[0]["offset"].as_u64().unwrap() as usize, text.last().unwrap()["next"].as_u64().unwrap() as usize);
    let joined: String = text.iter().map(|v| v["text"].as_str().unwrap()).collect();
    assert_eq!(&log[from..to], joined);
    assert!(log.contains(DRIPPED), "{log}");

    // Plain listeners: task notices as before, no text.
    let pevs = sse_events(&plain);
    assert!(pevs.iter().all(|(e, _)| e == "task"), "{plain}");
    assert!(pevs.iter().any(|(_, v)| v["task_id"] == id.as_str() && v["state"] == "done"), "{plain}");
    let _ = other;
}
