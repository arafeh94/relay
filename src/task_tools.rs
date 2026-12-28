//! MCP tools for tasks (R2).

use crate::app::{App, Target};
use crate::changes;
use crate::provider::Mode;
use crate::server::Caller;
use crate::tasks::{self, ACTIVE, TaskRow, TurnPlan};
use crate::tools::{Attachment, RelayServer, caller, parse_mode, to_json};
use axum::http::request::Parts;
use rmcp::{handler::server::tool::Extension, handler::server::wrapper::Parameters, schemars, tool, tool_router};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Deserialize, schemars::JsonSchema, Clone, Default)]
pub struct RunTaskArgs {
    /// What the agent should do.
    pub prompt: String,
    /// Working directory on this PC (required).
    pub cwd: String,
    /// Provider (with optional model). Give this or `route`.
    pub provider: Option<String>,
    pub model: Option<String>,
    /// Named fallback chain (default: relay.toml default_route).
    pub route: Option<String>,
    /// readonly | ask | auto | allow. Default: the provider's auto, else allow.
    pub mode: Option<String>,
    /// Run in a new git worktree on branch relay/<id> (finish with task_merge / task_discard).
    pub isolate: Option<bool>,
    pub attachments: Option<Vec<Attachment>>,
    /// JSON Schema for the final answer.
    pub schema: Option<Value>,
    /// Compact the session between turns when the context is above the threshold.
    pub auto_compact: Option<bool>,
    /// false = no Windows toast for this task.
    pub notify: Option<bool>,
    #[serde(flatten)]
    pub own: crate::brought::Own,
}

#[derive(Default)]
pub struct NewTask {
    pub args: RunTaskArgs,
    pub caller: Option<Caller>,
    /// Adopt an existing session (resume_session).
    pub resume_session: Option<String>,
    pub adopted: bool,
    /// For handoff: the task this one continues from.
    pub parent_override: Option<String>,
    /// Told its id before its first turn starts.
    pub known: Option<Box<dyn FnOnce(&str) + Send>>,
    /// Its id, when the caller made it.
    pub id: Option<String>,
    /// Works in its own copy of `cwd` ([`crate::copies`]): the copy, and where to work in it.
    pub copy: Option<(PathBuf, PathBuf)>,
    /// In place of what `args` and its parent have: already checked.
    pub own: Option<crate::brought::Own>,
}

fn short_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..12].to_string()
}

/// Create a task and start its first turn. Errors that can be known up front
/// (bad cwd, unknown provider, would_deadlock, worktree) come back at once.
pub async fn start_task(app: &Arc<App>, nt: NewTask) -> Result<Value, String> {
    let a = nt.args;
    let cwd = PathBuf::from(&a.cwd);
    if !cwd.is_dir() {
        return Err(format!("cwd does not exist or is not a folder: {}", a.cwd));
    }
    let mode = parse_mode(a.mode.as_deref())?;
    if nt.own.is_none() {
        a.own.check(nt.caller.as_ref())?;
    }
    let cfg = app.config();
    let (targets, skips, direct) = app.targets(&cfg, a.provider.as_deref(), a.model.as_deref(), a.route.as_deref()).await?;
    if targets.is_empty() && !skips.is_empty() {
        let list = skips.iter().map(|s| format!("{}: {}", s.target, s.reason)).collect::<Vec<_>>().join("; ");
        return Err(format!("no usable provider: {list}"));
    }
    let parent = nt.parent_override.clone().or_else(|| nt.caller.as_ref().and_then(|c| c.task_id.clone()));
    let id = nt.id.clone().unwrap_or_else(short_id);
    let own = match (nt.own, &parent) {
        (Some(o), _) => o,
        // An agent's own tasks have its limits too, or it could start one that has none.
        (None, Some(par)) => a.own.clone().within(&crate::brought::of(app, par).0),
        (None, None) => a.own.clone(),
    };
    if let (true, Some(t)) = (direct, targets.first()) {
        if let Ok(choice) = crate::perms::resolve(&t.provider, mode) {
            own.supports(&t.provider, choice.mode)?;
        }
    }
    // A child on a provider that can't run twice, whose ancestor holds it: refuse now.
    if let (Some(par), true) = (&parent, direct) {
        let p = &targets[0].provider;
        if !p.parallel {
            let mut chain = vec![par.clone()];
            chain.extend(app.ancestors(par));
            if let Some(a) = chain.iter().find(|a| app.ext.get_live(a).is_some_and(|l| l.slot.lock().unwrap().as_deref() == Some(&p.name))) {
                return Err(format!("would_deadlock: ancestor task {a} holds {}'s slot and {} can't run two processes at once", p.name, p.name));
            }
        }
    }
    let paths = a.attachments.as_deref().map(Attachment::paths).transpose()?;
    let prep = crate::features::Prepared::new(a.attachments.clone().unwrap_or_default(), a.schema.clone())?;
    let mut row = TaskRow {
        id: id.clone(),
        parent,
        created: crate::db::now(),
        updated: crate::db::now(),
        state: "queued".into(),
        route: a.route.clone(),
        req_provider: a.provider.clone(),
        req_model: a.model.clone(),
        mode_req: mode.map(|m| m.as_str().to_string()),
        cwd: a.cwd.clone(),
        orig_cwd: a.cwd.clone(),
        notify: a.notify.unwrap_or(true),
        auto_compact: a.auto_compact.unwrap_or(false),
        caller: nt.caller.as_ref().map(|c| c.name.clone()),
        attachments: paths.map(|p| serde_json::to_string(&p).unwrap_or_default()),
        schema: a.schema.as_ref().map(|s| s.to_string()),
        session: nt.resume_session.clone(),
        adopted: nt.adopted,
        ..Default::default()
    };
    if a.isolate.unwrap_or(false) {
        let dest = app.paths.worktrees().join(&id);
        let (cwd2, dest2, id2) = (cwd.clone(), dest.clone(), id.clone());
        let (wt, run_dir) = tokio::task::spawn_blocking(move || changes::worktree_add(&cwd2, &dest2, &id2))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| format!("{e:#}"))?;
        row.cwd = run_dir.to_string_lossy().into();
        row.worktree = Some(wt.path.to_string_lossy().into());
        row.branch = Some(wt.branch.clone());
        row.base_branch = Some(wt.base_branch.clone());
        row.repo = Some(wt.repo.to_string_lossy().into());
    }
    if let Some((copy, dir)) = &nt.copy {
        row.cwd = dir.to_string_lossy().into();
        row.worktree = Some(copy.to_string_lossy().into());
        row.repo = changes::git_root(&cwd).map(|r| r.to_string_lossy().into());
    }
    if !own.is_empty() {
        crate::brought::keep(app, &id, own);
        crate::brought::open(app, &id)?;
    }
    app.db.task_insert(&row).map_err(|e| e.to_string())?;
    app.db.turn_insert(&id, 1, &a.prompt, "turn").map_err(|e| e.to_string())?;
    let _ = std::fs::create_dir_all(app.paths.task_dir(&id));
    app.ext.live(&id);
    if let Some(known) = nt.known {
        known(&id);
    }
    app.ext.bump();
    let plan = TurnPlan { targets, skips, direct, mode, resume: nt.resume_session, continue_last: false, prep: Arc::new(prep) };
    tasks::spawn_turn(app.clone(), id.clone(), 1, a.prompt.clone(), plan);
    Ok(json!({"task_id": id, "state": "queued", "cwd": row.cwd, "branch": row.branch, "parent": row.parent}))
}

/// Start another turn of an existing task in its session (pinned provider/model).
pub fn start_turn(app: &Arc<App>, row: &TaskRow, prompt: String, kind: &str) -> Result<i64, String> {
    let _g = app.ext.turn_lock.lock().unwrap_or_else(|e| e.into_inner());
    // `row` may be from before the lock; its state is what the caller says when a turn is just ending.
    if ACTIVE.contains(&row.state.as_str()) || (kind != "schema_retry" && kind != "compact" && get_row(app, &row.id).is_ok_and(|r| ACTIVE.contains(&r.state.as_str()))) {
        let state = get_row(app, &row.id).map(|r| r.state).unwrap_or_else(|_| row.state.clone());
        return Err(format!("task {} is {state}; wait for it, steer it, or cancel it first", row.id));
    }
    start_turn_locked(app, row, prompt, kind)
}

/// `start_turn` for a caller that holds `turn_lock`.
pub fn start_turn_locked(app: &Arc<App>, row: &TaskRow, prompt: String, kind: &str) -> Result<i64, String> {
    if ACTIVE.contains(&row.state.as_str()) {
        return Err(format!("task {} is {}; wait for it, steer it, or cancel it first", row.id, row.state));
    }
    let cfg = app.config();
    let pname = row.provider.clone().ok_or("task never ran on a provider")?;
    let p = cfg.provider(&pname)?;
    // A known session id resumes exactly that session; without one, a provider's
    // [continue] (e.g. "the last session in this folder") is used instead.
    let session = row.session.clone().filter(|_| p.resume.is_some());
    let continue_last = session.is_none() && p.continue_.is_some();
    if session.is_none() && !continue_last {
        return Err(match (&row.session, &p.resume) {
            (Some(_), None) => format!("{pname} has no [resume] or [continue] section"),
            _ => format!("task {} has no session id and {pname} has no [continue], so it can't continue (try handoff)", row.id),
        });
    }
    crate::brought::open(app, &row.id)?;
    let n = app.db.turns(&row.id).map_err(|e| e.to_string())?.iter().map(|t| t.n).max().unwrap_or(0) + 1;
    app.ext.reset_live(&row.id);
    // A slash command or a retry is the whole prompt; anything else brings the unread messages along.
    let prompt = if matches!(kind, "turn" | "message") { crate::team::with_unread(app, row, n, prompt) } else { prompt };
    app.db.turn_insert(&row.id, n, &prompt, kind).map_err(|e| e.to_string())?;
    let _ = app.db.task_set(&row.id, "error", None);
    app.set_state(&row.id, "queued");
    let mode = row.mode_req.as_deref().map(Mode::parse).transpose().map_err(|e| e.to_string())?;
    let prep = crate::features::Prepared::none();
    let plan = TurnPlan { targets: vec![Target { provider: p, model: row.model.clone() }], skips: vec![], direct: true, mode, resume: session, continue_last, prep: Arc::new(prep) };
    tasks::spawn_turn(app.clone(), row.id.clone(), n, prompt, plan);
    Ok(n)
}

pub fn get_row(app: &App, id: &str) -> Result<TaskRow, String> {
    app.db.task_get(id).map_err(|e| e.to_string())?.ok_or_else(|| format!("unknown task '{id}'"))
}

fn context_meter(app: &App, row: &TaskRow, turns: &[tasks::TurnRow]) -> Value {
    let used = turns.iter().rev().find_map(|t| t.context).or_else(|| turns.iter().rev().find(|t| t.tokens_in > 0).map(|t| t.tokens_in));
    let window = row.provider.as_ref().and_then(|p| app.config().providers.get(p).cloned()).and_then(|p| p.context_window(row.model.as_deref()));
    match (used, window) {
        (Some(u), Some(w)) if w > 0 => json!({"used": u, "window": w, "pct": ((u as f64 / w as f64) * 1000.0).round() / 10.0}),
        (Some(u), _) => json!({"used": u, "window": null, "pct": null}),
        _ => Value::Null,
    }
}

pub fn changes_of(row: &TaskRow, turns: &[tasks::TurnRow], all: bool, diff: bool) -> Result<changes::Changes, String> {
    let (before, after) = sides(row, turns, all)?;
    changes::compare(&before, &after, diff).map_err(|e| format!("{e:#}"))
}

/// The folder before and after the latest turn, or all of them.
fn sides(row: &TaskRow, turns: &[tasks::TurnRow], all: bool) -> Result<(changes::Snapshot, changes::Snapshot), String> {
    let pick: Vec<&tasks::TurnRow> = turns.iter().filter(|t| t.before.is_some()).collect();
    let (first, last) = match (pick.first(), pick.last()) {
        (Some(f), Some(l)) => (if all { *f } else { *l }, *l),
        _ => return Err("no snapshot yet (the task hasn't started)".into()),
    };
    let before: changes::Snapshot = serde_json::from_str(first.before.as_ref().unwrap()).map_err(|e| e.to_string())?;
    let after: changes::Snapshot = match &last.after {
        Some(a) => serde_json::from_str(a).map_err(|e| e.to_string())?,
        None => changes::snapshot(std::path::Path::new(&row.cwd)).map_err(|e| format!("{e:#}"))?,
    };
    Ok((before, after))
}

fn inside(dir: &str, cwd: &str) -> bool {
    let norm = |s: &str| s.replace('/', "\\").trim_end_matches('\\').to_lowercase();
    let (dir, cwd) = (norm(dir), norm(cwd));
    cwd == dir || cwd.starts_with(&(dir + "\\"))
}

/// Tasks that work in this one's worktree (a handoff goes on there).
fn others_in(app: &App, row: &TaskRow, active: bool) -> Vec<TaskRow> {
    let Some(wt) = &row.worktree else { return vec![] };
    let all = app.db.task_list(None, 100_000).unwrap_or_default();
    all.into_iter().filter(|t| t.id != row.id && inside(wt, &t.cwd) && (!active || ACTIVE.contains(&t.state.as_str()))).collect()
}

/// Its worktree can't go while another task still works in it.
fn free_to_go(app: &App, row: &TaskRow) -> Result<(), String> {
    match others_in(app, row, true).first() {
        Some(t) => Err(format!("task {} is {} in the same folder; wait for it or cancel it first", t.id, t.state)),
        None => Ok(()),
    }
}

/// The worktree is gone: whoever worked in it goes on where it came from.
fn worktree_gone(app: &App, row: &TaskRow) {
    for t in others_in(app, row, false).iter().chain([row]) {
        let _ = app.db.task_set(&t.id, "cwd", Some(&row.orig_cwd));
    }
    let _ = app.db.task_set(&row.id, "worktree", None);
}

/// What the task runs with of what its caller brought.
fn with_own(app: &App, row: &TaskRow, body: &mut Value) {
    let mode = row.mode.as_deref().and_then(|m| Mode::parse(m).ok());
    let p = row.provider.as_deref().and_then(|p| app.ran(p, mode));
    crate::brought::of(app, &row.id).0.report(p.as_ref(), mode, body);
}

fn cap(list: &[String]) -> Value {
    if list.len() > 50 {
        json!({"count": list.len(), "first": &list[..50]})
    } else {
        json!(list)
    }
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct TaskId {
    pub task_id: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ResultArgs {
    pub task_id: String,
    /// Wait up to this many seconds for the task to finish (or ask something).
    pub wait_s: Option<u64>,
    /// Totals over every turn instead of the latest one.
    pub all: Option<bool>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct LogArgs {
    pub task_id: String,
    /// Cursor from the previous call (byte offset); 0 or omitted = from the start.
    pub since: Option<u64>,
    /// "text" (default: the live output), "work" (what it did and wrote, a JSON line `[kind, text]` each: "turn",
    /// "step", "text", "said") or "events" (raw JSON lines from the CLI).
    pub stream: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ChangesArgs {
    pub task_id: String,
    /// Include the unified diff (git only).
    pub diff: Option<bool>,
    /// Since the task started instead of the latest turn.
    pub all: Option<bool>,
    /// Only what these turns did: from this one ...
    pub from_turn: Option<i64>,
    /// ... to this one.
    pub to_turn: Option<i64>,
    /// Also `files`: each file's lines added and removed, and the git trees
    /// (`git show <tree>:<path>` in `root`) to read both sides from.
    pub files: Option<bool>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct TasksArgs {
    /// queued | running | needs_input | done | failed | cancelled
    pub state: Option<String>,
    pub limit: Option<i64>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ContinueArgs {
    pub task_id: String,
    pub prompt: String,
    /// `mcp_servers` replace the task's; `tools` and `clean` can only limit it more.
    #[serde(flatten)]
    pub own: crate::brought::Own,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct RespondArgs {
    pub task_id: String,
    /// allow | deny | allow_session (allow this tool for the rest of the task) | any other text (deny, with your message passed to the agent)
    pub answer: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ApproveArgs {
    /// Tool the agent wants to use.
    pub tool_name: String,
    /// Its input.
    pub input: Option<Value>,
    pub tool_use_id: Option<String>,
}

#[tool_router(router = task_router, vis = "pub")]
impl RelayServer {
    #[tool(description = "Start an agent task that can read and modify files in `cwd`. Returns task_id at once; follow with task_status / task_result (wait_s) / task_log.")]
    async fn run_task(&self, Parameters(a): Parameters<RunTaskArgs>, Extension(parts): Extension<Parts>) -> Result<String, String> {
        to_json(start_task(&self.app, NewTask { args: a, caller: caller(&parts), resume_session: None, adopted: false, ..Default::default() }).await?)
    }

    #[tool(description = "State of a task (queued/running/needs_input/done/failed/cancelled), provider, model, elapsed, context meter, queue position, pending question, children.")]
    async fn task_status(&self, Parameters(a): Parameters<TaskId>) -> Result<String, String> {
        let row = get_row(&self.app, &a.task_id)?;
        let turns = self.app.db.turns(&row.id).unwrap_or_default();
        let pending = self.app.ext.pending.lock().unwrap().get(&row.id).map(|p| p.question.clone());
        let position = row.provider.as_ref().and_then(|p| self.app.queue_position(p, &row.id));
        let elapsed = crate::db::parse_time(&row.created).map(|t| (chrono::Utc::now() - t).num_seconds());
        let children: Vec<Value> = self.app.db.task_children(&row.id).unwrap_or_default().iter().map(|c| json!({"task_id": c.id, "state": c.state})).collect();
        let last = turns.last();
        let mut body = json!({
            "task_id": row.id, "state": row.state, "provider": row.provider, "model": row.model, "mode": row.mode, "mode_requested": row.mode_req,
            "cwd": row.cwd, "branch": row.branch, "session": row.session, "parent": row.parent, "children": children, "caller": row.caller,
            "elapsed_s": elapsed, "turns": turns.len(), "turn_state": last.map(|t| &t.state),
            "queue_position": position, "context": context_meter(&self.app, &row, &turns),
            "pending_question": pending, "error": row.error,
        });
        with_own(&self.app, &row, &mut body);
        to_json(body)
    }

    #[tool(description = "Final answer of a task (or its JSON), tokens and a summary of files changed. wait_s waits for it to finish; returns early if it needs input, or (for an agent) when another agent sends you a message.")]
    async fn task_result(&self, Parameters(a): Parameters<ResultArgs>, Extension(parts): Extension<Parts>) -> Result<String, String> {
        let mut rx = self.app.ext.changed.subscribe();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(a.wait_s.unwrap_or(0).min(3600));
        // An agent waiting here must still hear a question of the one it waits for.
        let me = caller(&parts).and_then(|c| c.task_id).filter(|_| a.wait_s.unwrap_or(0) > 0);
        let _waiting = me.as_ref().map(|m| crate::team::Waiting::new(&self.app, m));
        let mut messages = None;
        let row = loop {
            let row = get_row(&self.app, &a.task_id)?;
            if let Some(m) = me.as_ref().filter(|m| crate::team::has_unread(&self.app, m)) {
                messages = crate::team::take_now(&self.app, m);
                break row;
            }
            if !matches!(row.state.as_str(), "queued" | "running") || tokio::time::Instant::now() >= deadline {
                break row;
            }
            let _ = tokio::time::timeout_at(deadline, rx.changed()).await;
        };
        let turns = self.app.db.turns(&row.id).unwrap_or_default();
        let all = a.all.unwrap_or(false);
        let last = turns.iter().rev().find(|t| t.kind != "compact");
        let (tin, tout) = if all {
            (turns.iter().map(|t| t.tokens_in).sum::<i64>(), turns.iter().map(|t| t.tokens_out).sum::<i64>())
        } else {
            (last.map(|t| t.tokens_in).unwrap_or(0), last.map(|t| t.tokens_out).unwrap_or(0))
        };
        let ch = if ACTIVE.contains(&row.state.as_str()) { None } else { changes_of(&row, &turns, all, false).ok() };
        let pending = self.app.ext.pending.lock().unwrap().get(&row.id).map(|p| p.question.clone());
        let mut body = json!({
            "task_id": row.id, "state": row.state,
            "answer": last.and_then(|t| t.answer.clone()),
            "json": last.and_then(|t| t.structured.as_ref()).and_then(|s| serde_json::from_str::<Value>(s).ok()),
            "provider": row.provider, "model": row.model, "mode": row.mode,
            "tokens_in": tin, "tokens_out": tout,
            "changes": ch.map(|c| json!({"added": cap(&c.added), "modified": cap(&c.modified), "deleted": cap(&c.deleted), "note": c.note})),
            "branch": row.branch, "session": row.session,
            "skipped": last.and_then(|t| t.skipped.as_ref()).and_then(|s| serde_json::from_str::<Value>(s).ok()),
            "pending_question": pending,
            "error": row.error,
            "hint": if row.state == "failed" { Some("continue_task to retry in the same session, or handoff to another provider") } else { None },
        });
        if let Some(m) = messages {
            body["messages"] = json!(m);
        }
        with_own(&self.app, &row, &mut body);
        to_json(body)
    }

    #[tool(description = "Live output of a task since a cursor. Returns text and the next cursor.")]
    async fn task_log(&self, Parameters(a): Parameters<LogArgs>) -> Result<String, String> {
        let row = get_row(&self.app, &a.task_id)?;
        let file = match a.stream.as_deref() {
            Some("events") => "events.jsonl",
            Some("work") => "work.jsonl",
            _ => "output.log",
        };
        let path = self.app.paths.task_dir(&row.id).join(file);
        let data = std::fs::read(&path).unwrap_or_default();
        let since = (a.since.unwrap_or(0) as usize).min(data.len());
        let mut end = (since + 64 * 1024).min(data.len());
        while end < data.len() && end > since && (data[end] & 0xC0) == 0x80 {
            end -= 1;
        }
        let text = String::from_utf8_lossy(&data[since..end]).into_owned();
        to_json(json!({"task_id": row.id, "state": row.state, "text": text, "next": end, "more": end < data.len()}))
    }

    #[tool(description = "Files a task added, modified or deleted (snapshot before vs after), optionally with the diff.")]
    async fn task_changes(&self, Parameters(a): Parameters<ChangesArgs>) -> Result<String, String> {
        let row = get_row(&self.app, &a.task_id)?;
        let mut turns = self.app.db.turns(&row.id).unwrap_or_default();
        turns.retain(|t| a.from_turn.is_none_or(|n| t.n >= n) && a.to_turn.is_none_or(|n| t.n <= n));
        let (all, diff, files) = (a.all.unwrap_or(a.from_turn.is_some()), a.diff.unwrap_or(false), a.files.unwrap_or(false));
        let r = tokio::task::spawn_blocking(move || {
            let (mut before, mut after) = sides(&row, &turns, all)?;
            // Its worktree is gone; the repo it came from still has what git keeps of it.
            if let Some(repo) = changes::git_root(std::path::Path::new(&row.orig_cwd)) {
                before.at_home(&repo);
                after.at_home(&repo);
            }
            let mut c = changes::compare(&before, &after, diff).map_err(|e| format!("{e:#}"))?;
            if files {
                c.files = changes::files(&before, &after).map_err(|e| format!("{e:#}"))?;
            }
            Ok::<_, String>(c)
        }).await.map_err(|e| e.to_string())??;
        to_json(r)
    }

    #[tool(description = "Recent tasks, newest first, with parent/child lineage.")]
    async fn tasks(&self, Parameters(a): Parameters<TasksArgs>) -> Result<String, String> {
        let rows = self.app.db.task_list(a.state.as_deref(), a.limit.unwrap_or(30)).map_err(|e| e.to_string())?;
        let list: Vec<Value> = rows
            .iter()
            .map(|r| {
                let turns = self.app.db.turns(&r.id).unwrap_or_default();
                let prompt: String = turns.first().map(|t| t.prompt.chars().take(120).collect()).unwrap_or_default();
                json!({"task_id": r.id, "state": r.state, "provider": r.provider, "model": r.model, "created": r.created,
                       "parent": r.parent, "turns": turns.len(), "prompt": prompt, "branch": r.branch})
            })
            .collect();
        to_json(list)
    }

    #[tool(description = "Cancel a task: kills its whole process tree (and its child tasks), then runs the provider's [cancel] command if declared.")]
    async fn cancel(&self, Parameters(a): Parameters<TaskId>, Extension(parts): Extension<Parts>) -> Result<String, String> {
        let row = get_row(&self.app, &a.task_id)?;
        if let Some(c) = caller(&parts) {
            if let Some(t) = &c.task_id {
                if !tasks::is_in_subtree(&self.app, t, &row.id) {
                    return Err("a task may only cancel itself or its own children".into());
                }
            }
        }
        let mut todo = vec![row.id.clone()];
        let mut done = vec![];
        while let Some(id) = todo.pop() {
            for c in self.app.db.task_children(&id).unwrap_or_default() {
                todo.push(c.id);
            }
            let Ok(Some(r)) = self.app.db.task_get(&id) else { continue };
            if !ACTIVE.contains(&r.state.as_str()) {
                continue;
            }
            if let Some(l) = self.app.ext.get_live(&id) {
                l.cancel.cancel();
            }
            if let Some(p) = self.app.ext.pending.lock().unwrap().remove(&id) {
                let _ = p.tx.send(("deny".into(), "cancel".into(), None));
            }
            done.push(id);
        }
        // Wait briefly so the state reflects the kill.
        let mut rx = self.app.ext.changed.subscribe();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        while done.iter().any(|id| self.app.db.task_get(id).ok().flatten().is_some_and(|r| ACTIVE.contains(&r.state.as_str()))) {
            if tokio::time::timeout_at(deadline, rx.changed()).await.is_err() {
                break;
            }
        }
        to_json(json!({"cancelled": done}))
    }

    #[tool(description = "New turn in the same session (done/failed/cancelled tasks with a session id). Stays on the provider/model that actually ran.")]
    async fn continue_task(&self, Parameters(a): Parameters<ContinueArgs>, Extension(parts): Extension<Parts>) -> Result<String, String> {
        let row = get_row(&self.app, &a.task_id)?;
        if crate::named::is_ask(&row.id) {
            return Err("that was an ask: carry it on with `ask` and its `session`".into());
        }
        a.own.check(caller(&parts).as_ref())?;
        crate::brought::go_on(&self.app, &row, a.own)?;
        let prompt = crate::team::labelled(&self.app, caller(&parts).as_ref(), &row.id, a.prompt);
        let n = start_turn(&self.app, &row, prompt, "turn")?;
        to_json(json!({"task_id": row.id, "turn": n, "state": "queued"}))
    }

    #[tool(description = "Answer a task's needs_input question: allow, deny, allow_session, or text (deny with a message).")]
    async fn respond(&self, Parameters(a): Parameters<RespondArgs>, Extension(parts): Extension<Parts>) -> Result<String, String> {
        let by = match caller(&parts) {
            Some(c) => {
                if let Some(t) = &c.task_id {
                    if !tasks::is_in_subtree(&self.app, t, &a.task_id) {
                        return Err("a task may only answer for itself or its own children".into());
                    }
                    format!("task:{t}")
                } else {
                    c.name
                }
            }
            None => "unknown".into(),
        };
        let p = self.app.ext.pending.lock().unwrap().remove(&a.task_id);
        let Some(p) = p else {
            return Err(format!("task {} has no pending question", a.task_id));
        };
        // Return only once the task has left needs_input (state back to running,
        // decision logged), so a task_result/task_status right after sees it.
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        if p.tx.send((a.answer.trim().to_string(), by, Some(done_tx))).is_ok() {
            let _ = tokio::time::timeout(Duration::from_secs(10), done_rx).await;
        }
        to_json(json!({"task_id": a.task_id, "answered": a.answer}))
    }

    #[tool(description = "Permission hook for a task's own CLI (called by the agent, not by you): asks the user via needs_input and returns allow/deny.")]
    async fn approve(&self, Parameters(a): Parameters<ApproveArgs>, Extension(parts): Extension<Parts>) -> Result<String, String> {
        let Some(task) = caller(&parts).and_then(|c| c.task_id) else {
            return Err("approve is only for a task's own CLI (per-task key)".into());
        };
        let r = tasks::approve(&self.app, &task, &a.tool_name, a.input.unwrap_or(json!({}))).await;
        Ok(r.to_string())
    }

    #[tool(description = "Merge an isolated task's branch into the branch it started from (commits the worktree first). Fails on conflicts or a dirty repo; never forces.")]
    async fn task_merge(&self, Parameters(a): Parameters<TaskId>) -> Result<String, String> {
        let row = get_row(&self.app, &a.task_id)?;
        if ACTIVE.contains(&row.state.as_str()) {
            return Err(format!("task is {}; wait for it first", row.state));
        }
        let (Some(wt), Some(branch), Some(base), Some(repo)) = (row.worktree.clone(), row.branch.clone(), row.base_branch.clone(), row.repo.clone()) else {
            return Err("not an isolated task (or already merged/discarded)".into());
        };
        free_to_go(&self.app, &row)?;
        let id = row.id.clone();
        let msg = tokio::task::spawn_blocking(move || -> anyhow::Result<String> {
            let m = changes::worktree_merge(std::path::Path::new(&repo), std::path::Path::new(&wt), &branch, &base, &id)?;
            changes::worktree_discard(std::path::Path::new(&repo), std::path::Path::new(&wt), Some(&branch))?;
            Ok(m)
        })
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("{e:#}"))?;
        worktree_gone(&self.app, &row);
        to_json(json!({"task_id": row.id, "result": msg, "worktree_removed": true}))
    }

    #[tool(description = "Remove an isolated task's worktree and branch (its changes are dropped).")]
    async fn task_discard(&self, Parameters(a): Parameters<TaskId>) -> Result<String, String> {
        let row = get_row(&self.app, &a.task_id)?;
        if ACTIVE.contains(&row.state.as_str()) {
            return Err(format!("task is {}; cancel it first", row.state));
        }
        let (Some(wt), Some(branch), Some(repo)) = (row.worktree.clone(), row.branch.clone(), row.repo.clone()) else {
            return Err("not an isolated task (or already merged/discarded)".into());
        };
        free_to_go(&self.app, &row)?;
        tokio::task::spawn_blocking(move || changes::worktree_discard(std::path::Path::new(&repo), std::path::Path::new(&wt), Some(&branch)))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| format!("{e:#}"))?;
        worktree_gone(&self.app, &row);
        to_json(json!({"task_id": row.id, "discarded": true}))
    }

    #[tool(description = "Delete a task for good, with its continuations: turns, logs, permission decisions and worktree (its changes are dropped). Refused while any of them runs.")]
    async fn task_delete(&self, Parameters(a): Parameters<TaskId>) -> Result<String, String> {
        let row = get_row(&self.app, &a.task_id)?;
        // the task and every continuation below it
        let mut all = vec![row];
        let mut i = 0;
        while i < all.len() {
            let kids = self.app.db.task_children(&all[i].id).unwrap_or_default();
            all.extend(kids);
            i += 1;
        }
        if let Some(r) = all.iter().find(|r| ACTIVE.contains(&r.state.as_str())) {
            return Err(format!("task {} is {}; cancel it first", r.id, r.state));
        }
        let mut deleted = Vec::new();
        for r in all.iter().rev() {
            if let (Some(wt), Some(repo)) = (r.worktree.clone(), r.repo.clone()) {
                let branch = r.branch.clone();
                // Left known when its folder can't go yet: nothing else would find it again.
                tokio::task::spawn_blocking(move || changes::worktree_discard(std::path::Path::new(&repo), std::path::Path::new(&wt), branch.as_deref()))
                    .await
                    .map_err(|e| e.to_string())?
                    .map_err(|e| format!("task {}: {e:#}", r.id))?;
            }
            self.app.db.task_delete(&r.id).map_err(|e| e.to_string())?;
            let _ = self.app.db.team_delete(&r.id);
            let _ = std::fs::remove_dir_all(self.app.paths.task_dir(&r.id));
            crate::brought::forget(&self.app, &r.id);
            deleted.push(r.id.clone());
        }
        deleted.reverse();
        to_json(json!({"deleted": deleted}))
    }

    #[tool(description = "Every permission decision of a task (audit): tool, input, answer, who answered.")]
    async fn task_decisions(&self, Parameters(a): Parameters<TaskId>) -> Result<String, String> {
        to_json(self.app.db.decisions(&a.task_id).map_err(|e| e.to_string())?)
    }
}
