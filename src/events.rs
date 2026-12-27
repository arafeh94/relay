//! Completion notices: `GET /events` (SSE) for apps like Mochi, and a Windows
//! toast (click opens the task log).

use crate::app::App;
use axum::{
    Router,
    extract::State,
    response::sse::{Event, KeepAlive, Sse},
    routing::get,
};
use futures::Stream;
use serde_json::Value;
use std::convert::Infallible;
use std::sync::Arc;
use tokio::sync::broadcast;

pub fn channel() -> broadcast::Sender<Value> {
    broadcast::channel(256).0
}

fn sse(v: &Value) -> Event {
    let kind = v.get("event").and_then(|e| e.as_str()).unwrap_or("task").to_string();
    Event::default().event(kind).data(v.to_string())
}

/// `GET /events`: task notices for every task. `GET /events?task=<id>`: that
/// task's notices plus its live text (`text` events with `offset`/`next` byte
/// positions in its output.log), and a `lagged` event if some were missed.
async fn events(
    State(app): State<Arc<App>>,
    axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let mut rx = app.ext.events.subscribe();
    let only = q.get("task").cloned();
    // Subscribed now, before the response starts, so nothing in between is lost.
    let mut text = only.as_ref().map(|_| app.ext.text.subscribe());
    let stream = async_stream(move |tx| async move {
        let mine = |v: &Value| only.as_deref().is_none_or(|id| v.get("task_id").and_then(|t| t.as_str()) == Some(id));
        loop {
            let (r, from_text) = tokio::select! {
                r = rx.recv() => (r, false),
                r = async { match text.as_mut() { Some(t) => t.recv().await, None => std::future::pending().await } } => (r, true),
            };
            let ev = match r {
                Ok(v) if mine(&v) => sse(&v),
                Ok(_) => continue,
                Err(broadcast::error::RecvError::Lagged(n)) => match &only {
                    Some(id) => sse(&serde_json::json!({"event": "lagged", "task_id": id, "missed": n, "text": from_text})),
                    None => continue,
                },
                Err(_) => break,
            };
            if tx.send(Ok(ev)).await.is_err() {
                break;
            }
        }
    });
    Sse::new(stream).keep_alive(KeepAlive::default())
}

/// A tiny channel-backed stream (avoids another dependency).
fn async_stream<F, Fut>(f: F) -> impl Stream<Item = Result<Event, Infallible>>
where
    F: FnOnce(tokio::sync::mpsc::Sender<Result<Event, Infallible>>) -> Fut,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let (tx, rx) = tokio::sync::mpsc::channel(64);
    tokio::spawn(f(tx));
    tokio_stream_from(rx)
}

fn tokio_stream_from<T>(mut rx: tokio::sync::mpsc::Receiver<T>) -> impl Stream<Item = T> {
    futures::stream::poll_fn(move |cx| rx.poll_recv(cx))
}

async fn restart(
    State(app): State<Arc<App>>,
    axum::Extension(caller): axum::Extension<crate::server::Caller>,
    axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    if caller.kind != "client" {
        return (axum::http::StatusCode::FORBIDDEN, "only client keys can restart Relay").into_response();
    }
    let active: Vec<String> = crate::tasks::ACTIVE
        .iter()
        .flat_map(|s| app.db.task_list(Some(s), 1000).unwrap_or_default())
        .map(|t| format!("{} ({}, {})", t.id, t.state, t.provider.unwrap_or_default()))
        // They run inside Relay itself: a restart ends them, a task's agent it doesn't.
        .chain(app.asks.lock().unwrap().values().cloned())
        .collect();
    if !active.is_empty() && q.get("force").map(String::as_str) != Some("1") {
        return (axum::http::StatusCode::CONFLICT, axum::Json(serde_json::json!({"restarted": false, "active_tasks": active}))).into_response();
    }
    app.restart_requested.store(true, std::sync::atomic::Ordering::SeqCst);
    let a = app.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        a.shutdown.cancel();
    });
    axum::Json(serde_json::json!({"restarted": true, "killed_tasks": active})).into_response()
}

pub fn routes(app: Arc<App>) -> Router {
    Router::new()
        .route("/events", get(events))
        .route("/admin/restart", axum::routing::post(restart))
        .with_state(app)
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&apos;")
}

/// Show a Windows toast (fire and forget). Uses PowerShell's registered app id,
/// so no Start-menu shortcut is needed; clicking opens `open_path`.
pub fn toast(title: &str, body: &str, open_path: Option<&std::path::Path>) {
    if std::env::var("RELAY_NO_TOAST").is_ok() {
        return;
    }
    let launch = open_path
        .map(|p| format!(" activationType=\"protocol\" launch=\"{}\"", xml_escape(&format!("file:///{}", p.to_string_lossy().replace('\\', "/")))))
        .unwrap_or_default();
    let xml = format!(
        "<toast{launch}><visual><binding template=\"ToastGeneric\"><text>{}</text><text>{}</text></binding></visual></toast>",
        xml_escape(title),
        xml_escape(body)
    );
    let script = format!(
        "[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] | Out-Null;\
         [Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom.XmlDocument, ContentType = WindowsRuntime] | Out-Null;\
         $x = New-Object Windows.Data.Xml.Dom.XmlDocument; $x.LoadXml('{}');\
         $t = New-Object Windows.UI.Notifications.ToastNotification $x;\
         [Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier('{{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}}\\WindowsPowerShell\\v1.0\\powershell.exe').Show($t)",
        xml.replace('\'', "''")
    );
    let mut c = std::process::Command::new("powershell.exe");
    c.args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", &script])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(crate::spawn::CREATE_NO_WINDOW);
    }
    let _ = c.spawn();
}
