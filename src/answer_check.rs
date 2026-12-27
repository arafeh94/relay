//! Does a provider's `[answer]` command still give the model the prompt and nothing else? A CLI changes with its updates,
//! and what it adds to a prompt by itself (a file named as `@path`, a CLAUDE.md) can't be seen in what it writes. So before
//! mode "answer" is used, and again whenever the CLI or its provider file changed, it runs once against an Anthropic API of
//! Relay's own on this PC, in a folder of traps, and what it sends there is looked at. No model is asked: it costs nothing.

use crate::app::App;
use crate::provider::Provider;
use crate::run::{self, LogSink, RunControl, RunRequest};
use axum::{
    body::{Bytes, to_bytes},
    extract::{Request, State},
    response::{IntoResponse, Response},
};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(60);
/// How long a failed check stands before the next question tries it again.
const FAILED_FOR: Duration = Duration::from_secs(60);
const MOST_SENT: usize = 32 << 20;

#[derive(Default)]
pub struct Checks {
    /// One check at a time: questions that come meanwhile wait for it.
    running: tokio::sync::Mutex<()>,
    failed: Mutex<HashMap<String, (String, Instant, String)>>,
    /// Not to be believed any more, whatever the database says.
    stale: Mutex<std::collections::HashSet<String>>,
}

impl Checks {
    /// `p` as [`Provider::answering`] made it. The version that was checked, if its CLI told; Err: why it can't be used.
    pub async fn checked(&self, app: &App, p: &Provider, model: &str) -> Result<Option<String>, String> {
        let Some(sec) = p.answer.as_ref().filter(|a| p.only_answers && !a.check.is_empty()) else { return Ok(None) };
        let _one = self.running.lock().await;
        let what = fingerprint(p);
        let stale = self.stale.lock().unwrap().contains(&p.name);
        let row: Option<(String, Option<String>)> = app
            .db
            .with(|c| c.query_row("SELECT what, version FROM answer_checks WHERE provider = ?1", params![p.name], |r| Ok((r.get(0)?, r.get(1)?))).optional())
            .map_err(|e| format!("answer_check_failed: {}: {e}", p.name))?;
        if let Some((_, version)) = row.filter(|(w, _)| *w == what && !stale) {
            return Ok(version);
        }
        if let Some((w, at, why)) = self.failed.lock().unwrap().get(&p.name) {
            if *w == what && at.elapsed() < FAILED_FOR {
                return Err(why.clone());
            }
        }
        let mut p = p.clone();
        let check = sec.check.clone();
        let dir = app.paths.tasks().join(format!("check-{}", uuid::Uuid::new_v4().simple()));
        let (version, result) = look(&mut p, check, model, &dir).await;
        let _ = std::fs::remove_dir_all(&dir);
        match result {
            Ok(()) => {
                let _ = app.db.with(|c| {
                    c.execute("INSERT OR REPLACE INTO answer_checks(provider, what, version, at) VALUES(?1, ?2, ?3, ?4)", params![p.name, what, version, crate::db::now()])
                });
                self.stale.lock().unwrap().remove(&p.name);
                self.failed.lock().unwrap().remove(&p.name);
                tracing::info!("{}: mode \"answer\" checked, its CLI is {}", p.name, version.as_deref().unwrap_or("of an unknown version"));
                Ok(version)
            }
            Err(why) => {
                let v = version.map(|v| format!(" {v}")).unwrap_or_default();
                let why = format!("answer_check_failed: mode \"answer\" can't be used with {}: its CLI{v} {why}", p.name);
                tracing::warn!("{why}");
                self.failed.lock().unwrap().insert(p.name.clone(), (what, Instant::now(), why.clone()));
                Err(why)
            }
        }
    }

    /// Its CLI turned out to be another version: the next question checks it first.
    pub fn forget(&self, provider: &str) {
        self.stale.lock().unwrap().insert(provider.into());
    }
}

/// What a check holds for: the provider's file, this Relay, and the CLI's program files as they are on disk.
fn fingerprint(p: &Provider) -> String {
    let mut s = format!("{} {}", env!("CARGO_PKG_VERSION"), json!(p));
    if let Ok(r) = crate::spawn::resolve(p.run.first().map(String::as_str).unwrap_or_default()) {
        for f in std::iter::once(r.program.clone()).chain(r.prefix.iter().map(Into::into)) {
            if let Ok(m) = std::fs::metadata(&f) {
                s += &format!("\n{} {} {:?}", f.display(), m.len(), m.modified().ok());
            }
        }
    }
    crate::db::hash_key(&s)
}

type Sent = Arc<Mutex<Vec<Bytes>>>;

/// The API: keeps what it is asked and always says "pong".
async fn api(State(sent): State<Sent>, req: Request) -> Response {
    let path = req.uri().path().to_string();
    // Too long to look at is not nothing: it stays as an empty body, which fails the check.
    let body = to_bytes(req.into_body(), MOST_SENT).await.unwrap_or_default();
    if !path.ends_with("/v1/messages") {
        return axum::Json(json!({})).into_response();
    }
    let ask: Value = serde_json::from_slice(&body).unwrap_or_default();
    sent.lock().unwrap().push(body);
    let mut msg = json!({"id": "msg_check", "type": "message", "role": "assistant", "model": ask["model"], "content": [], "stop_reason": null, "stop_sequence": null, "usage": {"input_tokens": 1, "output_tokens": 1}});
    if ask["stream"] != true {
        msg["content"] = json!([{"type": "text", "text": "pong"}]);
        msg["stop_reason"] = json!("end_turn");
        return axum::Json(msg).into_response();
    }
    let events = [
        json!({"type": "message_start", "message": msg}),
        json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "pong"}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "message_delta", "delta": {"stop_reason": "end_turn", "stop_sequence": null}, "usage": {"output_tokens": 1}}),
        json!({"type": "message_stop"}),
    ];
    let text: String = events.iter().map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap_or(""))).collect();
    ([("content-type", "text/event-stream")], text).into_response()
}

/// Files a CLI might pick up by itself, each with a word of its own.
fn traps(dir: &Path, id: &str) -> std::io::Result<Vec<(String, &'static str)>> {
    let word = |k: &str| format!("TRAP-{k}-{id}");
    let claude = dir.join(".claude");
    std::fs::create_dir_all(claude.join("commands"))?;
    std::fs::write(dir.join("note.txt"), word("FILE"))?;
    std::fs::write(dir.join(format!("{}.txt", word("LIST"))), "")?;
    std::fs::write(dir.join("CLAUDE.md"), word("MEMORY"))?;
    std::fs::write(dir.join("AGENTS.md"), word("MEMORY"))?;
    std::fs::write(claude.join("commands").join("trap.md"), word("COMMAND"))?;
    let hook = json!({"hooks": {"UserPromptSubmit": [{"hooks": [{"type": "command", "command": format!("echo {}", word("HOOK"))}]}]}});
    std::fs::write(claude.join("settings.json"), hook.to_string())?;
    Ok(vec![
        (word("FILE"), "sends the model a file that the prompt only names"),
        (word("LIST"), "sends the model a list of the folder's files"),
        (word("MEMORY"), "sends the model the CLAUDE.md or AGENTS.md of its folder"),
        (word("COMMAND"), "runs a command that the prompt names"),
        (word("HOOK"), "runs the hooks of its folder"),
    ])
}

/// Runs it once; the CLI's version, and Err: what it did wrong ("its CLI ...").
async fn look(p: &mut Provider, check: std::collections::BTreeMap<String, String>, model: &str, dir: &Path) -> (Option<String>, Result<(), String>) {
    let id = uuid::Uuid::new_v4().simple().to_string();
    let traps = match traps(dir, &id) {
        Ok(t) => t,
        Err(e) => return (None, Err(format!("couldn't be checked: {e}"))),
    };
    let listener = match tokio::net::TcpListener::bind(("127.0.0.1", 0)).await {
        Ok(l) => l,
        Err(e) => return (None, Err(format!("couldn't be checked: {e}"))),
    };
    let url = listener.local_addr().map(|a| format!("http://{a}")).unwrap_or_default();
    let sent = Sent::default();
    let app = axum::Router::new().fallback(api).with_state(sent.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    p.env.extend(check.into_iter().map(|(k, v)| (k, v.replace("{check_url}", &url))));
    p.env.insert("NO_PROXY".into(), "127.0.0.1".into());

    let note = dir.join("note.txt").to_string_lossy().replace('\\', "/");
    let version = Arc::new(Mutex::new(None));
    let seen = version.clone();
    let log: LogSink = Arc::new(move |stream, text| {
        if stream == "event" {
            if let Some(v) = serde_json::from_str::<Value>(text).ok().and_then(|e| e["claude_code_version"].as_str().map(String::from)) {
                *seen.lock().unwrap() = Some(v);
            }
        }
    });
    let req = RunRequest {
        provider: Arc::new(p.clone()),
        model: Some(model.to_string()).filter(|m| !m.is_empty()),
        // As `ask` hands over a prompt that begins with a slash.
        prompt: format!("\n/trap PROMPT-{id} @note.txt @{note} @\"{note}\" @./ @{}/", dir.to_string_lossy().replace('\\', "/")),
        cwd: dir.to_path_buf(),
        section_args: vec![],
        vars: vec![],
        extra_blocks: vec![],
        env: Default::default(),
        work_dir: dir.join("run"),
        timeout: TIMEOUT,
        structured_spec: None,
        host_dir: None,
        meta: Value::Null,
    };
    let out = run::run(req, RunControl { log: Some(log), ..Default::default() }).await;
    server.abort();
    let version = version.lock().unwrap().clone();
    let sent = sent.lock().unwrap().clone();
    (version, judge(&out, &sent, &traps, &format!("PROMPT-{id}")))
}

fn judge(out: &run::Outcome, sent: &[Bytes], traps: &[(String, &str)], prompt: &str) -> Result<(), String> {
    for body in sent {
        let text = String::from_utf8_lossy(body);
        if let Some((_, what)) = traps.iter().find(|(word, _)| text.contains(word)) {
            return Err(what.to_string());
        }
        let ask: Value = serde_json::from_slice(body).map_err(|_| "sent something that can't be read".to_string())?;
        if ask["tools"].as_array().is_some_and(|t| !t.is_empty()) || !(ask["tools"].is_null() || ask["tools"].is_array()) {
            return Err("gives the model tools".into());
        }
    }
    if let Some(f) = &out.failure {
        return Err(format!("couldn't be checked: {}", f.message));
    }
    if !sent.iter().any(|b| String::from_utf8_lossy(b).contains(prompt)) || out.answer != "pong" {
        return Err("couldn't be checked: it didn't ask the address it was given (`check` in [answer])".into());
    }
    Ok(())
}
