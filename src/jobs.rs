//! An `ask` that is a task (`job`): the CLI runs under its own host, so neither a Relay restart nor a caller that goes
//! away ends it, and `follow` picks it up again from its start. Its task id begins like any ask's; its named agents are
//! its children. What a caller sees while it runs is kept in the task's work log.

use crate::app::{App, ExecResult};
use crate::tasks::ACTIVE;
use crate::tools::AskArgs;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// What the ask said about its lead, beside what its task has.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Led {
    pub agents: Option<u32>,
    /// The caller answers permission questions.
    pub questions: bool,
}

impl Led {
    fn file(app: &App, id: &str) -> PathBuf {
        app.paths.task_dir(id).join("ask.json")
    }
    pub fn load(app: &App, id: &str) -> Led {
        std::fs::read_to_string(Self::file(app, id)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }
    pub fn save(&self, app: &App, id: &str) {
        let _ = std::fs::create_dir_all(app.paths.task_dir(id));
        let _ = std::fs::write(Self::file(app, id), json!(self).to_string());
    }
}

// ---------- the work log ----------

/// Whole lines, whoever writes.
static LOG: Mutex<()> = Mutex::new(());

fn work_file(app: &App, id: &str) -> PathBuf {
    app.paths.task_dir(id).join("work.jsonl")
}

/// One thing that happened in a task: "text" it wrote, a "step" it took, "agent" and "command" news, what it "said", its "session",
/// a new "turn". A line each, as `[kind, text]`.
pub fn note(app: &App, id: &str, kind: &str, text: &str) {
    let _g = LOG.lock().unwrap_or_else(|e| e.into_inner());
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(work_file(app, id)) {
        let _ = f.write_all(format!("{}\n", json!([kind, text])).as_bytes());
    }
}

/// The whole lines after `from`, at most about `most` bytes of them; and where the next ones start.
pub fn work(app: &App, id: &str, from: u64, most: u64) -> (Vec<(String, String)>, u64) {
    let mut buf = vec![];
    if let Ok(mut f) = std::fs::File::open(work_file(app, id)) {
        if f.seek(SeekFrom::Start(from)).is_ok() {
            let _ = Read::by_ref(&mut f).take(most).read_to_end(&mut buf);
            // One line longer than that: all of it.
            while !buf.is_empty() && !buf.contains(&b'\n') {
                if !matches!(Read::by_ref(&mut f).take(most).read_to_end(&mut buf), Ok(n) if n > 0) {
                    break;
                }
            }
        }
    }
    let end = buf.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    let lines = String::from_utf8_lossy(&buf[..end]).lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    (lines, from + end as u64)
}

// ---------- its end ----------

fn result_file(app: &App, id: &str) -> PathBuf {
    app.paths.task_dir(id).join("result.json")
}

/// What an ask answers.
pub fn body(res: &ExecResult, structured: Option<Value>, agents: Option<u32>) -> Value {
    let o = &res.outcome;
    json!({
        "answer": if structured.is_some() { Value::Null } else { json!(o.answer) },
        "json": structured,
        "provider": res.provider,
        "model": res.model,
        "mode": res.mode,
        "tokens_in": o.tokens_in,
        "tokens_out": o.tokens_out,
        "tokens_cached": o.tokens_cached,
        "calls": o.calls,
        "context": o.context,
        "session": o.session,
        "agents": agents,
        "duration_ms": o.duration_ms,
        "skipped": res.skipped,
        "note": res.note,
        "error": o.failure,
    })
}

pub fn ended(app: &App, id: &str, res: &Result<ExecResult, String>, structured: Option<Value>) {
    let v = match res {
        Ok(r) => {
            let mut v = body(r, structured, None);
            crate::brought::of(app, id).0.report(app.ran(&r.provider, r.mode).as_ref(), r.mode, &mut v);
            v
        }
        Err(e) => json!({"answer": null, "error": {"kind": "error", "message": e}}),
    };
    let _ = std::fs::write(result_file(app, id), v.to_string());
}

/// How a job ended; None while it runs.
fn result(app: &App, id: &str) -> Result<Option<Value>, String> {
    let row = crate::task_tools::get_row(app, id)?;
    if ACTIVE.contains(&row.state.as_str()) {
        return Ok(None);
    }
    let kept = std::fs::read_to_string(result_file(app, id)).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok());
    let mut v = kept.unwrap_or_else(|| json!({"answer": null, "error": {"kind": "error", "message": row.error.unwrap_or_else(|| row.state.clone())}}));
    v["job"] = json!(id);
    Ok(Some(v))
}

/// Passes on what a job does, from its start, until it ends. `gone`: the caller left; the job goes on.
pub async fn follow(app: &Arc<App>, id: &str, gone: tokio_util::sync::CancellationToken, tell: impl Fn(&str, &str)) -> Result<Value, String> {
    let mut at = 0;
    loop {
        // Asked first: what it wrote before it ended is read after.
        let end = result(app, id)?;
        loop {
            let (lines, next) = work(app, id, at, 256 * 1024);
            if next == at {
                break;
            }
            at = next;
            for (kind, text) in lines {
                tell(&kind, &text);
            }
        }
        if let Some(v) = end {
            return Ok(v);
        }
        tokio::select! {
            _ = gone.cancelled() => return Err(format!("no longer following {id}; it goes on")),
            _ = tokio::time::sleep(Duration::from_millis(80)) => {}
        }
    }
}

/// One starts at a time: a caller that asks again at once gets the same one.
static STARTING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Starts an ask as the job its caller calls `job`, unless it runs or ran already. Its task's id.
pub async fn start(app: &Arc<App>, job: &str, a: AskArgs, by: Option<crate::server::Caller>) -> Result<String, String> {
    use crate::task_tools::{NewTask, RunTaskArgs, start_task};
    if a.btw.is_some() {
        return Err("a side question can't be a `job`".into());
    }
    if let Some(s) = &a.session {
        if a.provider.is_none() {
            return Err("session needs `provider`: the one that session was made with".into());
        }
        if !crate::tools::session_ok(s) {
            return Err("session is not a session id".into());
        }
    }
    if !(8..=40).contains(&job.len()) || !job.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Err("`job` is an id of your own: 8 to 40 letters, digits and dashes".into());
    }
    let id = crate::named::job_id(job);
    let _one = STARTING.lock().await;
    if let Ok(row) = crate::task_tools::get_row(app, &id) {
        return if row.caller == by.as_ref().map(|c| c.name.clone()) { Ok(id) } else { Err("that job is somebody else's".into()) };
    }
    let mode = crate::tools::parse_mode(a.mode.as_deref())?;
    let cwd = a.cwd.clone().unwrap_or_else(|| app.paths.scratch().to_string_lossy().into());
    let questions = a.questions == Some(true);
    Led { agents: a.agents, questions }.save(app, &id);
    if let Some(members) = a.team.clone().filter(|t| !t.is_empty()) {
        let (app2, id2) = (app.clone(), id.clone());
        let team = crate::named::Setup { members, by: by.as_ref().map(|c| c.name.clone()), conversation: a.conversation, cwd: cwd.clone(), mode, questions, copies: a.isolate == Some(true) };
        let team = team.team(&id, Some(Arc::new(move |kind: &str, text: &str| note(&app2, &id2, kind, text))), Some(app.paths.task_dir(&id).join("team.json")))?;
        app.teams.lock().unwrap().insert(id.clone(), team);
    }
    let args = RunTaskArgs {
        prompt: a.prompt,
        cwd,
        provider: a.provider,
        model: a.model,
        route: a.route,
        mode: a.mode,
        attachments: a.attachments,
        schema: a.schema,
        notify: Some(false),
        own: a.own,
        ..Default::default()
    };
    match start_task(app, NewTask { args, caller: by, resume_session: a.session, id: Some(id.clone()), ..Default::default() }).await {
        Ok(_) => Ok(id),
        Err(e) => {
            crate::named::over(app, &id);
            let _ = std::fs::remove_dir_all(app.paths.task_dir(&id));
            Err(e)
        }
    }
}
