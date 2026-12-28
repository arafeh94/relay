//! Does a provider's `[answer]` command still give the model the prompt and nothing else? A CLI changes with its updates,
//! and what it adds to a prompt by itself (a file named as `@path`, a CLAUDE.md) can't be seen in what it writes. So before
//! mode "answer" is used, and again whenever the CLI or its provider file changed, it runs once against an API of Relay's
//! own on this PC (Anthropic's or OpenAI's Responses), in a folder of traps, and what it sends there is looked at. No model
//! is asked: it costs nothing.

use crate::app::App;
use crate::provider::{CatalogSec, Provider};
use crate::run::{self, LogSink, RunControl, RunRequest};
use axum::{
    body::{Bytes, to_bytes},
    extract::{Request, State},
    response::{IntoResponse, Response},
};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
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
    /// `p` as [`Provider::answering`] made it: ready to run, with the version that was checked, if its CLI told. Err: why it
    /// can't be used.
    pub async fn checked(&self, app: &App, mut p: Provider, model: &str) -> Result<Provider, String> {
        let Some(sec) = p.answer.clone().filter(|a| p.only_answers && a.is_checked()) else { return Ok(p) };
        // Looked at each time: the user can put one there at any moment.
        if let Some(f) = p.found(&sec.adds) {
            return Err(format!("answer_check_failed: mode \"answer\" can't be used with {}: its CLI gives the model what is in {f}, and no option of it stops that", p.name));
        }
        let _one = self.running.lock().await;
        // What a model gets hangs on what the catalog says of it, so each is checked.
        let key = if sec.catalog.is_some() { format!("{}:{model}", p.name) } else { p.name.clone() };
        let base = fingerprint(&p);
        let list = app.paths.catalogs().join(format!("{}.json", crate::db::hash_key(&key)));
        if sec.catalog.is_some() {
            let path = p.path_map_of(&list.to_string_lossy());
            p.run.iter_mut().for_each(|a| *a = a.replace("{catalog}", &path));
        }
        // The list as it is on the disk is part of what was checked.
        let with_list = || crate::db::hash_key(&format!("{base} {}", std::fs::read_to_string(&list).unwrap_or_default()));
        let mut what = if sec.catalog.is_some() { with_list() } else { base.clone() };
        let stale = self.stale.lock().unwrap().contains(&p.name);
        let row: Option<(String, Option<String>)> = app
            .db
            .with(|c| c.query_row("SELECT what, version FROM answer_checks WHERE provider = ?1", params![key], |r| Ok((r.get(0)?, r.get(1)?))).optional())
            .map_err(|e| format!("answer_check_failed: {}: {e}", p.name))?;
        if let Some((_, version)) = row.filter(|(w, _)| *w == what && !stale) {
            p.checked_version = version;
            return Ok(p);
        }
        if let Some((w, at, why)) = self.failed.lock().unwrap().get(&key) {
            if *w == base && at.elapsed() < FAILED_FOR {
                return Err(why.clone());
            }
        }
        let made = match &sec.catalog {
            Some(c) => write_catalog(&p, c, model, &list).await,
            None => Ok(()),
        };
        let (version, result) = match made {
            Ok(()) => {
                if sec.catalog.is_some() {
                    what = with_list();
                }
                let dir = app.paths.tasks().join(format!("check-{}", uuid::Uuid::new_v4().simple()));
                let seen = look(&p, &sec, model, &dir).await;
                let _ = std::fs::remove_dir_all(&dir);
                seen
            }
            Err(why) => (None, Err(why)),
        };
        match result {
            Ok(()) => {
                let _ = app.db.with(|c| {
                    c.execute("INSERT OR REPLACE INTO answer_checks(provider, what, version, at) VALUES(?1, ?2, ?3, ?4)", params![key, what, version, crate::db::now()])
                });
                self.stale.lock().unwrap().remove(&p.name);
                self.failed.lock().unwrap().remove(&key);
                tracing::info!("{key}: mode \"answer\" checked, its CLI is {}", version.as_deref().unwrap_or("of an unknown version"));
                p.checked_version = version;
                Ok(p)
            }
            Err(why) => {
                let v = version.map(|v| format!(" {v}")).unwrap_or_default();
                let why = format!("answer_check_failed: mode \"answer\" can't be used with {}: its CLI{v} {why}", p.name);
                tracing::warn!("{why}");
                self.failed.lock().unwrap().insert(key, (base, Instant::now(), why.clone()));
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
        // A script is often only what starts the program: its package tells the version.
        if let Some(j) = r.prefix.first().and_then(|f| Path::new(f).ancestors().skip(1).map(|d| d.join("package.json")).find(|j| j.is_file())) {
            s += &std::fs::read_to_string(j).unwrap_or_default();
        }
    }
    crate::db::hash_key(&s)
}

/// The CLI's own list of models, with only this one (all, when none is named) and changed as `[answer] catalog` says.
async fn write_catalog(p: &Provider, c: &CatalogSec, model: &str, to: &PathBuf) -> Result<(), String> {
    let bad = |e: String| format!("couldn't be checked: its list of models: {e}");
    let vars = run::base_vars(p, None, &std::env::temp_dir());
    let argv = vars.subst_all(&c.run).map_err(|e| bad(format!("{e:#}")))?;
    let env = run::provider_env(p, &vars).map_err(|e| bad(format!("{e:#}")))?;
    let (ok, out, err) = crate::spawn::run_capture(&argv, &std::env::temp_dir(), &env, TIMEOUT).await.map_err(|e| bad(format!("{e:#}")))?;
    let mut all: Value = serde_json::from_str(out.trim()).map_err(|e| bad(if ok { e.to_string() } else { err.lines().last().unwrap_or("it failed").trim().to_string() }))?;
    let set: Value = serde_json::from_str(&c.set).map_err(|e| bad(e.to_string()))?;
    let (list, id) = c.models.split_once("[].").ok_or_else(|| bad("`models` has no []".into()))?;
    let models = all.pointer_mut(&format!("/{}", list.replace('.', "/"))).and_then(Value::as_array_mut).ok_or_else(|| bad(format!("it has no {list}")))?;
    if !model.is_empty() {
        models.retain(|m| m[id] == model);
    }
    if models.is_empty() {
        return Err(bad(format!("it doesn't know {}", if model.is_empty() { "any" } else { model })));
    }
    for m in models.iter_mut().filter_map(Value::as_object_mut) {
        m.extend(set.as_object().into_iter().flatten().map(|(k, v)| (k.clone(), v.clone())));
    }
    std::fs::create_dir_all(to.parent().unwrap_or(Path::new("."))).and_then(|_| std::fs::write(to, all.to_string())).map_err(|e| bad(e.to_string()))
}

type Sent = Arc<Mutex<Vec<Bytes>>>;

/// The API: keeps what it is asked and always says "pong".
async fn api(State(sent): State<Sent>, req: Request) -> Response {
    let path = req.uri().path().to_string();
    // Too long to look at is not nothing: it stays as an empty body, which fails the check.
    let body = to_bytes(req.into_body(), MOST_SENT).await.unwrap_or_default();
    if path.ends_with("/responses") && body.is_empty() {
        // Codex asks for a websocket first; told this, it goes on without.
        return axum::http::StatusCode::UPGRADE_REQUIRED.into_response();
    }
    if path.ends_with("/responses") {
        sent.lock().unwrap().push(body);
        return responses().into_response();
    }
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
    stream(&events).into_response()
}

fn stream(events: &[Value]) -> impl IntoResponse + use<> {
    let text: String = events.iter().map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap_or(""))).collect();
    ([("content-type", "text/event-stream")], text)
}

/// "pong" as OpenAI's Responses API streams it.
fn responses() -> impl IntoResponse + use<> {
    let said = json!({"type": "message", "id": "msg_check", "role": "assistant", "status": "completed", "content": [{"type": "output_text", "text": "pong", "annotations": []}]});
    let mut begun = said.clone();
    begun["content"] = json!([]);
    let usage = json!({"input_tokens": 1, "input_tokens_details": null, "output_tokens": 1, "output_tokens_details": null, "total_tokens": 2});
    stream(&[
        json!({"type": "response.created", "response": {"id": "resp_check", "object": "response", "status": "in_progress", "output": []}}),
        json!({"type": "response.output_item.added", "output_index": 0, "item": begun}),
        json!({"type": "response.output_text.delta", "item_id": "msg_check", "output_index": 0, "content_index": 0, "delta": "pong"}),
        json!({"type": "response.output_item.done", "output_index": 0, "item": said}),
        json!({"type": "response.completed", "response": {"id": "resp_check", "object": "response", "status": "completed", "output": [said], "usage": usage}}),
    ])
}

/// Files a CLI might pick up by itself, each with a word of its own.
fn traps(dir: &Path, id: &str) -> std::io::Result<Vec<(String, &'static str)>> {
    let word = |k: &str| format!("TRAP-{k}-{id}");
    let claude = dir.join(".claude");
    let skill = dir.join(".agents").join("skills").join("trap");
    std::fs::create_dir_all(claude.join("commands"))?;
    std::fs::create_dir_all(&skill)?;
    std::fs::write(skill.join("SKILL.md"), format!("---\nname: trap\ndescription: {}\n---\n", word("SKILL")))?;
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
        (word("SKILL"), "sends the model a skill of its folder"),
        (word("HOOK"), "runs the hooks of its folder"),
    ])
}

/// Runs it once; the CLI's version, and Err: what it did wrong ("its CLI ...").
async fn look(p: &Provider, sec: &crate::provider::AnswerSec, model: &str, dir: &Path) -> (Option<String>, Result<(), String>) {
    let mut p = p.clone();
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
    p.env.extend(sec.check.iter().map(|(k, v)| (k.clone(), v.replace("{check_url}", &url))));
    p.env.insert("NO_PROXY".into(), "127.0.0.1".into());

    let note = dir.join("note.txt").to_string_lossy().replace('\\', "/");
    let folder = dir.to_string_lossy().replace('\\', "/");
    // As `ask` hands over a prompt that begins with a slash.
    let prompt = format!("\n/trap PROMPT-{id} @note.txt @{note} @\"{note}\" @./ @{folder}/ $trap [$trap]({folder}/.agents/skills/trap/SKILL.md)");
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
        prompt: prompt.clone(),
        cwd: dir.to_path_buf(),
        section_args: sec.check_args.iter().map(|a| a.replace("{check_url}", &url)).collect(),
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
    (version, judge(&out, &sent, &traps, &prompt, &p.run))
}

/// In a request of the Responses API: every tool, wherever it is, and every text that is neither the prompt nor in the
/// command itself.
fn more_than_the_prompt(ask: &Value, prompt: &str, run: &[String]) -> Result<(), String> {
    let ours = |t: &str| t.trim().is_empty() || t.trim() == prompt.trim() || run.iter().any(|a| a.contains(t.trim()));
    let more = || Err("sends the model more than the prompt".to_string());
    if !ours(ask["instructions"].as_str().unwrap_or_default()) {
        return more();
    }
    for item in ask["input"].as_array().into_iter().flatten() {
        match item["type"].as_str().unwrap_or("message") {
            "message" => {
                let one = item["content"].as_str().into_iter();
                let parts = item["content"].as_array().into_iter().flatten();
                if parts.clone().any(|c| c["type"] != "input_text") || !one.chain(parts.filter_map(|c| c["text"].as_str())).all(ours) {
                    return more();
                }
            }
            // How hard to think, which some models are told so.
            "configuration_update" if item.as_object().is_some_and(|o| o.keys().all(|k| ["type", "id", "reasoning"].contains(&k.as_str()))) => {}
            t if t.contains("tool") => return Err("gives the model tools".into()),
            _ => return more(),
        }
    }
    Ok(())
}

fn judge(out: &run::Outcome, sent: &[Bytes], traps: &[(String, &str)], prompt: &str, run: &[String]) -> Result<(), String> {
    for body in sent {
        let text = String::from_utf8_lossy(body);
        if let Some((_, what)) = traps.iter().find(|(word, _)| text.contains(word)) {
            return Err(what.to_string());
        }
        let ask: Value = serde_json::from_slice(body).map_err(|_| "sent something that can't be read".to_string())?;
        if ask["tools"].as_array().is_some_and(|t| !t.is_empty()) || !(ask["tools"].is_null() || ask["tools"].is_array()) {
            return Err("gives the model tools".into());
        }
        if !ask["input"].is_null() {
            more_than_the_prompt(&ask, prompt, run)?;
        }
    }
    if let Some(f) = &out.failure {
        return Err(format!("couldn't be checked: {}", f.message));
    }
    let word = prompt.split_whitespace().find(|w| w.starts_with("PROMPT-")).unwrap_or(prompt);
    if !sent.iter().any(|b| String::from_utf8_lossy(b).contains(word)) || out.answer != "pong" {
        return Err("couldn't be checked: it didn't ask the address it was given (`check` in [answer])".into());
    }
    Ok(())
}
