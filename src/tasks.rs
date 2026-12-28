//! Tasks (R2): run_task, queues, turns, needs_input (approve/respond),
//! cancel, continue, worktrees, child tasks, completion notices.

use crate::app::{App, Skip, Target};
use crate::changes;
use crate::db::Db;
use crate::perms::ModeChoice;
use crate::provider::{Mode, Provider, SteerSec};
use crate::run::{self, FailKind, Outcome, RunControl, RunRequest};
use rusqlite::{OptionalExtension, params};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;

pub const ACTIVE: &[&str] = &["queued", "running", "needs_input"];

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS tasks(
  id TEXT PRIMARY KEY, parent TEXT, created TEXT NOT NULL, updated TEXT NOT NULL, state TEXT NOT NULL,
  provider TEXT, model TEXT, route TEXT, req_provider TEXT, req_model TEXT, mode_req TEXT, mode TEXT,
  cwd TEXT NOT NULL, orig_cwd TEXT NOT NULL, worktree TEXT, branch TEXT, base_branch TEXT, repo TEXT,
  session TEXT, notify INTEGER NOT NULL DEFAULT 1, auto_compact INTEGER NOT NULL DEFAULT 0,
  error TEXT, caller TEXT, attachments TEXT, schema TEXT, adopted INTEGER NOT NULL DEFAULT 0);
CREATE INDEX IF NOT EXISTS tasks_parent ON tasks(parent);
CREATE TABLE IF NOT EXISTS turns(
  task_id TEXT NOT NULL, n INTEGER NOT NULL, prompt TEXT NOT NULL, kind TEXT NOT NULL DEFAULT 'turn',
  state TEXT NOT NULL, started TEXT, ended TEXT, provider TEXT, model TEXT, answer TEXT, structured TEXT,
  tokens_in INTEGER NOT NULL DEFAULT 0, tokens_out INTEGER NOT NULL DEFAULT 0, context INTEGER,
  error TEXT, before TEXT, after TEXT, skipped TEXT, PRIMARY KEY(task_id, n));
CREATE TABLE IF NOT EXISTS decisions(
  id INTEGER PRIMARY KEY, task_id TEXT NOT NULL, at TEXT NOT NULL, tool TEXT, input TEXT,
  answer TEXT NOT NULL, answered_by TEXT NOT NULL);
"#;

pub fn migrate(db: &Db) -> anyhow::Result<()> {
    db.exec_batch(SCHEMA)
}

// ---------- rows ----------

#[derive(Debug, Clone, Serialize, Default)]
pub struct TaskRow {
    pub id: String,
    pub parent: Option<String>,
    pub created: String,
    pub updated: String,
    pub state: String,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub route: Option<String>,
    pub req_provider: Option<String>,
    pub req_model: Option<String>,
    pub mode_req: Option<String>,
    pub mode: Option<String>,
    pub cwd: String,
    pub orig_cwd: String,
    pub worktree: Option<String>,
    pub branch: Option<String>,
    pub base_branch: Option<String>,
    pub repo: Option<String>,
    pub session: Option<String>,
    pub notify: bool,
    pub auto_compact: bool,
    pub error: Option<String>,
    pub caller: Option<String>,
    #[serde(skip)]
    pub attachments: Option<String>,
    #[serde(skip)]
    pub schema: Option<String>,
    pub adopted: bool,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct TurnRow {
    pub n: i64,
    pub prompt: String,
    pub kind: String,
    pub state: String,
    pub started: Option<String>,
    pub ended: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub answer: Option<String>,
    pub structured: Option<String>,
    pub tokens_in: i64,
    pub tokens_out: i64,
    pub context: Option<i64>,
    pub error: Option<String>,
    #[serde(skip)]
    pub before: Option<String>,
    #[serde(skip)]
    pub after: Option<String>,
    pub skipped: Option<String>,
}

const TASK_COLS: &str = "id, parent, created, updated, state, provider, model, route, req_provider, req_model, mode_req, mode, cwd, orig_cwd, worktree, branch, base_branch, repo, session, notify, auto_compact, error, caller, attachments, schema, adopted";

fn task_from(r: &rusqlite::Row) -> rusqlite::Result<TaskRow> {
    Ok(TaskRow {
        id: r.get(0)?,
        parent: r.get(1)?,
        created: r.get(2)?,
        updated: r.get(3)?,
        state: r.get(4)?,
        provider: r.get(5)?,
        model: r.get(6)?,
        route: r.get(7)?,
        req_provider: r.get(8)?,
        req_model: r.get(9)?,
        mode_req: r.get(10)?,
        mode: r.get(11)?,
        cwd: r.get(12)?,
        orig_cwd: r.get(13)?,
        worktree: r.get(14)?,
        branch: r.get(15)?,
        base_branch: r.get(16)?,
        repo: r.get(17)?,
        session: r.get(18)?,
        notify: r.get::<_, i64>(19)? != 0,
        auto_compact: r.get::<_, i64>(20)? != 0,
        error: r.get(21)?,
        caller: r.get(22)?,
        attachments: r.get(23)?,
        schema: r.get(24)?,
        adopted: r.get::<_, i64>(25)? != 0,
    })
}

const TURN_COLS: &str = "n, prompt, kind, state, started, ended, provider, model, answer, structured, tokens_in, tokens_out, context, error, before, after, skipped";

fn turn_from(r: &rusqlite::Row) -> rusqlite::Result<TurnRow> {
    Ok(TurnRow {
        n: r.get(0)?,
        prompt: r.get(1)?,
        kind: r.get(2)?,
        state: r.get(3)?,
        started: r.get(4)?,
        ended: r.get(5)?,
        provider: r.get(6)?,
        model: r.get(7)?,
        answer: r.get(8)?,
        structured: r.get(9)?,
        tokens_in: r.get(10)?,
        tokens_out: r.get(11)?,
        context: r.get(12)?,
        error: r.get(13)?,
        before: r.get(14)?,
        after: r.get(15)?,
        skipped: r.get(16)?,
    })
}

impl Db {
    pub fn task_insert(&self, t: &TaskRow) -> anyhow::Result<()> {
        self.with(|c| {
            c.execute(
                &format!("INSERT INTO tasks({TASK_COLS}) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25,?26)"),
                params![
                    t.id, t.parent, t.created, t.updated, t.state, t.provider, t.model, t.route, t.req_provider, t.req_model,
                    t.mode_req, t.mode, t.cwd, t.orig_cwd, t.worktree, t.branch, t.base_branch, t.repo, t.session,
                    t.notify as i64, t.auto_compact as i64, t.error, t.caller, t.attachments, t.schema, t.adopted as i64
                ],
            )
            .map(|_| ())
        })
    }
    pub fn task_get(&self, id: &str) -> anyhow::Result<Option<TaskRow>> {
        self.with(|c| c.query_row(&format!("SELECT {TASK_COLS} FROM tasks WHERE id = ?1"), params![id], task_from).optional())
    }
    /// Erase a task's rows: the task, its turns and its permission decisions.
    pub fn task_delete(&self, id: &str) -> anyhow::Result<()> {
        self.with(|c| {
            c.execute("DELETE FROM decisions WHERE task_id = ?1", params![id])?;
            c.execute("DELETE FROM turns WHERE task_id = ?1", params![id])?;
            c.execute("DELETE FROM tasks WHERE id = ?1", params![id]).map(|_| ())
        })
    }
    pub fn task_set(&self, id: &str, col: &str, val: Option<&str>) -> anyhow::Result<()> {
        self.with(|c| {
            c.execute(&format!("UPDATE tasks SET {col} = ?1, updated = ?2 WHERE id = ?3"), params![val, crate::db::now(), id])
                .map(|_| ())
        })
    }
    pub fn task_list(&self, state: Option<&str>, limit: i64) -> anyhow::Result<Vec<TaskRow>> {
        self.with(|c| {
            let sql = match state {
                Some(_) => format!("SELECT {TASK_COLS} FROM tasks WHERE state = ?1 ORDER BY created DESC LIMIT ?2"),
                None => format!("SELECT {TASK_COLS} FROM tasks WHERE ?1 IS NULL ORDER BY created DESC LIMIT ?2"),
            };
            let mut s = c.prepare(&sql)?;
            let rows = s.query_map(params![state, limit], task_from)?;
            rows.collect()
        })
    }
    pub fn task_children(&self, id: &str) -> anyhow::Result<Vec<TaskRow>> {
        self.with(|c| {
            let mut s = c.prepare(&format!("SELECT {TASK_COLS} FROM tasks WHERE parent = ?1 ORDER BY created"))?;
            let rows = s.query_map(params![id], task_from)?;
            rows.collect()
        })
    }
    pub fn turn_insert(&self, task: &str, n: i64, prompt: &str, kind: &str) -> anyhow::Result<()> {
        self.with(|c| {
            c.execute("INSERT INTO turns(task_id, n, prompt, kind, state) VALUES(?1, ?2, ?3, ?4, 'queued')", params![task, n, prompt, kind])
                .map(|_| ())
        })
    }
    pub fn turn_set(&self, task: &str, n: i64, col: &str, val: Option<&str>) -> anyhow::Result<()> {
        self.with(|c| c.execute(&format!("UPDATE turns SET {col} = ?1 WHERE task_id = ?2 AND n = ?3"), params![val, task, n]).map(|_| ()))
    }
    #[allow(clippy::too_many_arguments)]
    pub fn turn_finish(&self, task: &str, n: i64, state: &str, o: &Outcome, provider: &str, model: Option<&str>, skipped: &[Skip], structured: Option<&str>) -> anyhow::Result<()> {
        self.with(|c| {
            c.execute(
                "UPDATE turns SET state=?1, ended=?2, provider=?3, model=?4, answer=?5, tokens_in=?6, tokens_out=?7, context=?8, error=?9, skipped=?10, structured=?11 WHERE task_id=?12 AND n=?13",
                params![
                    state, crate::db::now(), provider, model, o.answer, o.tokens_in as i64, o.tokens_out as i64,
                    o.context.map(|x| x as i64), o.failure.as_ref().map(|f| format!("{}: {}", f.kind.name(), f.message)),
                    serde_json::to_string(skipped).ok(), structured, task, n
                ],
            )
            .map(|_| ())
        })
    }
    pub fn turns(&self, task: &str) -> anyhow::Result<Vec<TurnRow>> {
        self.with(|c| {
            let mut s = c.prepare(&format!("SELECT {TURN_COLS} FROM turns WHERE task_id = ?1 ORDER BY n"))?;
            let rows = s.query_map(params![task], turn_from)?;
            rows.collect()
        })
    }
    pub fn decision_log(&self, task: &str, tool: Option<&str>, input: Option<&str>, answer: &str, by: &str) -> anyhow::Result<()> {
        self.with(|c| {
            c.execute(
                "INSERT INTO decisions(task_id, at, tool, input, answer, answered_by) VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
                params![task, crate::db::now(), tool, input, answer, by],
            )
            .map(|_| ())
        })
    }
    pub fn decisions(&self, task: &str) -> anyhow::Result<Vec<Value>> {
        self.with(|c| {
            let mut s = c.prepare("SELECT at, tool, input, answer, answered_by FROM decisions WHERE task_id = ?1 ORDER BY id")?;
            let rows = s.query_map(params![task], |r| {
                Ok(json!({"at": r.get::<_, String>(0)?, "tool": r.get::<_, Option<String>>(1)?, "input": r.get::<_, Option<String>>(2)?,
                          "answer": r.get::<_, String>(3)?, "answered_by": r.get::<_, String>(4)?}))
            })?;
            rows.collect()
        })
    }
}

// ---------- live state ----------

pub struct Live {
    pub cancel: CancellationToken,
    pub steer_tx: Mutex<Option<mpsc::UnboundedSender<String>>>,
    /// Calls of the agent that are waiting for messages (`inbox`, `task_result`).
    pub waiting: std::sync::atomic::AtomicUsize,
    pub pid: Mutex<Option<u32>>,
    pub extend: watch::Sender<Duration>,
    /// Provider whose queue slot this task holds right now.
    pub slot: Mutex<Option<String>>,
    pub allow_rules: Mutex<HashSet<String>>,
    /// Held while a permission question is open: an agent may ask several at once, and a person answers one at a time.
    asking: tokio::sync::Mutex<()>,
}

impl Live {
    fn new() -> Live {
        Live {
            cancel: CancellationToken::new(),
            steer_tx: Mutex::new(None),
            waiting: Default::default(),
            pid: Mutex::new(None),
            extend: watch::channel(Duration::ZERO).0,
            slot: Mutex::new(None),
            allow_rules: Mutex::new(HashSet::new()),
            asking: Default::default(),
        }
    }
}

/// An answer to a pending question: (answer, answered_by, done). `done`, when
/// given, is signalled once the task has left needs_input and the decision is
/// logged, so `respond` can return only after that.
pub type Answer = (String, String, Option<oneshot::Sender<()>>);

pub struct Pending {
    pub question: Value,
    pub tx: oneshot::Sender<Answer>,
}

#[derive(Default)]
struct Q {
    running: usize,
    waiting: VecDeque<(String, oneshot::Sender<()>)>,
}

pub struct TaskState {
    pub live: Mutex<HashMap<String, Arc<Live>>>,
    queues: Mutex<HashMap<String, Q>>,
    pub events: broadcast::Sender<Value>,
    /// Live task text (`/events?task=` only), apart from `events` so plain
    /// listeners neither see it nor fall behind because of it.
    pub text: broadcast::Sender<Value>,
    pub pending: Mutex<HashMap<String, Pending>>,
    pub changed: watch::Sender<u64>,
    /// Held while a finished task's next turn starts, while a turn's end is recorded and while a message is
    /// handed over: none of them may see another half done.
    pub turn_lock: Mutex<()>,
}

impl Default for TaskState {
    fn default() -> Self {
        TaskState {
            live: Mutex::new(HashMap::new()),
            queues: Mutex::new(HashMap::new()),
            events: crate::events::channel(),
            text: crate::events::channel(),
            pending: Mutex::new(HashMap::new()),
            changed: watch::channel(0).0,
            turn_lock: Mutex::new(()),
        }
    }
}

impl TaskState {
    pub fn bump(&self) {
        self.changed.send_modify(|v| *v += 1);
    }
    pub fn live(&self, id: &str) -> Arc<Live> {
        self.live.lock().unwrap().entry(id.to_string()).or_insert_with(|| Arc::new(Live::new())).clone()
    }
    pub fn get_live(&self, id: &str) -> Option<Arc<Live>> {
        self.live.lock().unwrap().get(id).cloned()
    }
    /// A fresh cancel token for a new turn of a finished task.
    pub fn reset_live(&self, id: &str) -> Arc<Live> {
        let mut m = self.live.lock().unwrap();
        let fresh = Arc::new(Live::new());
        if let Some(old) = m.get(id) {
            *fresh.allow_rules.lock().unwrap() = old.allow_rules.lock().unwrap().clone();
        }
        m.insert(id.to_string(), fresh.clone());
        fresh
    }
}

/// A held queue slot; released on drop.
pub struct Slot {
    app: Arc<App>,
    provider: String,
    task: String,
    borrowed: bool,
}

impl Drop for Slot {
    fn drop(&mut self) {
        if let Some(l) = self.app.ext.get_live(&self.task) {
            *l.slot.lock().unwrap() = None;
        }
        if self.borrowed {
            return;
        }
        let mut qs = self.app.ext.queues.lock().unwrap();
        let q = qs.entry(self.provider.clone()).or_default();
        // Hand the slot to the next waiter that is still waiting.
        while let Some((_, tx)) = q.waiting.pop_front() {
            if tx.send(()).is_ok() {
                return;
            }
        }
        q.running = q.running.saturating_sub(1);
    }
}

impl App {
    pub fn queue_info(&self, provider: &str) -> Value {
        let qs = self.ext.queues.lock().unwrap();
        match qs.get(provider) {
            Some(q) => json!({"running": q.running, "queued": q.waiting.len()}),
            None => json!({"running": 0, "queued": 0}),
        }
    }

    pub fn queue_position(&self, provider: &str, task: &str) -> Option<usize> {
        let qs = self.ext.queues.lock().unwrap();
        qs.get(provider).and_then(|q| q.waiting.iter().position(|(t, _)| t == task)).map(|p| p + 1)
    }

    /// Ancestors of a task (parent first).
    pub fn ancestors(&self, id: &str) -> Vec<String> {
        let mut out = vec![];
        let mut cur = self.db.task_get(id).ok().flatten().and_then(|t| t.parent);
        while let Some(p) = cur {
            if out.contains(&p) {
                break;
            }
            out.push(p.clone());
            cur = self.db.task_get(&p).ok().flatten().and_then(|t| t.parent);
        }
        out
    }

    pub fn ancestor_holding(&self, id: &str, provider: &str) -> Option<String> {
        self.ancestors(id)
            .into_iter()
            .find(|a| self.ext.get_live(a).is_some_and(|l| l.slot.lock().unwrap().as_deref() == Some(provider)))
    }

    /// Wait for a slot on `p` (FIFO). A child whose ancestor holds a slot on the
    /// same provider runs in it instead (no parent-waits-on-child deadlock).
    pub async fn acquire(self: &Arc<Self>, p: &Provider, task: &str, cancel: &CancellationToken) -> Result<Slot, String> {
        // The agents of an ask run at once, as many as the person chose.
        if crate::named::is_ask(task) || p.parallel && crate::named::team_of(self, task).is_some() {
            return Ok(Slot { app: self.clone(), provider: p.name.clone(), task: task.into(), borrowed: true });
        }
        if let Some(a) = self.ancestor_holding(task, &p.name) {
            if !p.parallel {
                return Err(format!(
                    "would_deadlock: ancestor task {a} holds {}'s slot and {} can't run two processes at once",
                    p.name, p.name
                ));
            }
            if let Some(l) = self.ext.get_live(task) {
                *l.slot.lock().unwrap() = Some(p.name.clone());
            }
            return Ok(Slot { app: self.clone(), provider: p.name.clone(), task: task.into(), borrowed: true });
        }
        let rx = {
            let mut qs = self.ext.queues.lock().unwrap();
            let q = qs.entry(p.name.clone()).or_default();
            if q.running < p.concurrency.max(1) && q.waiting.is_empty() {
                q.running += 1;
                None
            } else {
                let (tx, rx) = oneshot::channel();
                q.waiting.push_back((task.to_string(), tx));
                Some(rx)
            }
        };
        if let Some(rx) = rx {
            self.ext.bump();
            tokio::select! {
                r = rx => { if r.is_err() { return Err("queue closed".into()); } }
                _ = cancel.cancelled() => {
                    let mut qs = self.ext.queues.lock().unwrap();
                    if let Some(q) = qs.get_mut(&p.name) {
                        q.waiting.retain(|(t, _)| t != task);
                    }
                    return Err("cancelled while queued".into());
                }
            }
        }
        if let Some(l) = self.ext.get_live(task) {
            *l.slot.lock().unwrap() = Some(p.name.clone());
        }
        Ok(Slot { app: self.clone(), provider: p.name.clone(), task: task.into(), borrowed: false })
    }

    /// Take a slot without waiting (a reattached task is already running).
    pub fn force_slot(self: &Arc<Self>, p: &Provider, task: &str) -> Slot {
        self.ext.queues.lock().unwrap().entry(p.name.clone()).or_default().running += 1;
        if let Some(l) = self.ext.get_live(task) {
            *l.slot.lock().unwrap() = Some(p.name.clone());
        }
        Slot { app: self.clone(), provider: p.name.clone(), task: task.into(), borrowed: false }
    }

    pub fn set_state(&self, id: &str, state: &str) {
        let _ = self.db.task_set(id, "state", Some(state));
        self.ext.bump();
    }

    pub fn emit(&self, v: Value) {
        let _ = self.ext.events.send(v);
    }
}

// ---------- the task runner ----------

pub struct TurnPlan {
    pub targets: Vec<Target>,
    pub skips: Vec<Skip>,
    pub direct: bool,
    pub mode: Option<Mode>,
    pub resume: Option<String>,
    /// No session id: use the provider's [continue] args.
    pub continue_last: bool,
    pub prep: Arc<crate::features::Prepared>,
}

pub fn append(path: &PathBuf, text: &str) {
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(text.as_bytes());
    }
}

/// Per-task MCP config so the task's CLI can call Relay (approve, child tasks).
pub fn write_mcp_config(app: &App, p: &Provider, task: &str, dir: &std::path::Path) -> anyhow::Result<(PathBuf, String, String)> {
    let key = crate::install::new_key();
    app.db.add_key(&format!("task:{task}"), &key, "task", Some(task))?;
    let port = *app.port.lock().unwrap();
    let base = p.relay_url.clone().unwrap_or_else(|| format!("http://127.0.0.1:{port}"));
    let url = format!("{}/mcp", base.trim_end_matches('/'));
    // Through `relay stdio`: it holds on while the service restarts, where a CLI's own connection gives up after
    // a few tries. A CLI elsewhere (relay_url: WSL, a container) can't run it.
    let relay = if p.relay_url.is_none() {
        json!({"type": "stdio", "command": crate::host::relay_exe(), "args": ["stdio"], "env": {"RELAY_AGENT_URL": url, "RELAY_AGENT_KEY": key}})
    } else {
        json!({"type": "http", "url": url, "headers": {"Authorization": format!("Bearer {key}")}})
    };
    let cfg = json!({"mcpServers": {"relay": relay}});
    let f = dir.join("relay-mcp.json");
    std::fs::write(&f, serde_json::to_string_pretty(&cfg)?)?;
    Ok((f, url, key))
}

pub fn spawn_turn(app: Arc<App>, task: String, n: i64, prompt: String, plan: TurnPlan) {
    tokio::spawn(async move {
        run_turn(app, task, n, prompt, plan).await;
    });
}

pub async fn run_turn(app: Arc<App>, task: String, n: i64, prompt: String, plan: TurnPlan) {
    let live = app.ext.live(&task);
    let dir = app.paths.task_dir(&task);
    let _ = std::fs::create_dir_all(&dir);
    let Some(row) = app.db.task_get(&task).ok().flatten() else { return };
    let cwd = PathBuf::from(&row.cwd);
    let _ = app.db.turn_set(&task, n, "started", Some(&crate::db::now()));
    append(&dir.join("output.log"), &format!("\n=== turn {n} ===\n"));
    crate::jobs::note(&app, &task, "turn", &n.to_string());

    let before = {
        let c = cwd.clone();
        tokio::task::spawn_blocking(move || changes::snapshot(&c)).await.ok().and_then(|r| r.ok())
    };
    if let Some(b) = &before {
        let _ = app.db.turn_set(&task, n, "before", serde_json::to_string(b).ok().as_deref());
    }

    let app2 = app.clone();
    let task2 = task.clone();
    let prompt2 = prompt.clone();
    let resume = plan.resume.clone();
    let continue_last = plan.continue_last;
    let prep = plan.prep.clone();
    let res = app
        .execute(plan.targets, plan.skips, plan.direct, plan.mode, "task", Some(&task), move |t: Target, choice: ModeChoice| {
            let (app, task, prompt, resume, cwd, dir, live, prep) =
                (app2.clone(), task2.clone(), prompt2.clone(), resume.clone(), cwd.clone(), dir.clone(), live.clone(), prep.clone());
            Box::pin(async move { run_one(app, task, n, prompt, resume, continue_last, cwd, dir, live, prep, t, choice).await })
        })
        .await;
    finish_turn(app, task, n, row, res).await;
}

/// Everything after a turn's run: snapshot, records, schema retries,
/// auto-compact, final state and notice. Also used after reattaching.
pub async fn finish_turn(app: Arc<App>, task: String, n: i64, row: TaskRow, res: Result<crate::app::ExecResult, String>) {
    let after = {
        let c = PathBuf::from(&row.cwd);
        tokio::task::spawn_blocking(move || changes::snapshot(&c)).await.ok().and_then(|r| r.ok())
    };
    if let Some(a) = &after {
        let _ = app.db.turn_set(&task, n, "after", serde_json::to_string(a).ok().as_deref());
    }
    let _ = app.db.revoke_task_keys(&task);
    let _ = std::fs::remove_file(app.paths.task_dir(&task).join("relay-mcp.json"));
    crate::brought::close(&app, &task);
    // A question whose agent is gone has nobody left to answer to.
    app.ext.pending.lock().unwrap().remove(&task);
    if let Some(l) = app.ext.get_live(&task) {
        *l.pid.lock().unwrap() = None;
    }

    crate::team::close_steering(&app, &task, n);

    let schema: Option<Value> = row.schema.as_deref().and_then(|s| serde_json::from_str(s).ok());
    let mut retry_with: Option<String> = None;
    let (state, error) = match &res {
        Ok(r) => {
            let mut st = match &r.outcome.failure {
                None => "done",
                Some(f) if f.kind == FailKind::Cancelled => "cancelled",
                Some(_) => "failed",
            };
            let mut err = r.outcome.failure.as_ref().map(|f| format!("{}: {}", f.kind.name(), f.message));
            let mut structured = None;
            if let (Some(schema), "done") = (&schema, st) {
                match crate::features::checked(schema, &r.outcome) {
                    Ok(v) => structured = Some(v.to_string()),
                    Err(e) => {
                        let retries = app.db.turns(&task).unwrap_or_default().iter().rev().take_while(|t| t.kind == "schema_retry").count();
                        if retries < crate::features::SCHEMA_RETRIES && r.outcome.session.is_some() {
                            retry_with = Some(format!("Your answer did not match the required JSON Schema: {e}
Reply again with only the corrected JSON value."));
                        } else {
                            st = "failed";
                            err = Some(format!("schema_invalid after {} retries: {e}", crate::features::SCHEMA_RETRIES));
                        }
                    }
                }
            }
            let _ = app.db.turn_finish(&task, n, st, &r.outcome, &r.provider, r.model.as_deref(), &r.skipped, structured.as_deref());
            if crate::named::is_ask(&task) {
                crate::jobs::ended(&app, &task, &res, structured.and_then(|s| serde_json::from_str(&s).ok()));
            }
            let _ = app.db.task_set(&task, "provider", Some(&r.provider));
            let _ = app.db.task_set(&task, "model", r.model.as_deref());
            let _ = app.db.task_set(&task, "mode", r.mode.map(|m| m.as_str()));
            if let Some(s) = &r.outcome.session {
                let _ = app.db.task_set(&task, "session", Some(s));
            }
            (st, err)
        }
        Err(e) => {
            let o = Outcome::fail(FailKind::Error, e.clone());
            let cancelled = app.ext.get_live(&task).is_some_and(|l| l.cancel.is_cancelled());
            let st = if cancelled { "cancelled" } else { "failed" };
            let _ = app.db.turn_finish(&task, n, st, &o, "", None, &[], None);
            if crate::named::is_ask(&task) {
                crate::jobs::ended(&app, &task, &res, None);
            }
            (st, Some(e.clone()))
        }
    };
    let _ = app.db.task_set(&task, "error", error.as_deref());
    crate::cleanup::turn_over(&app, &task, n);
    // Follow-up turns that finish the task themselves.
    if let Some(msg) = retry_with {
        if let Ok(Some(mut r)) = app.db.task_get(&task) {
            r.state = "done".into();
            if crate::task_tools::start_turn(&app, &r, msg, "schema_retry").is_ok() {
                return;
            }
        }
    }
    if crate::named::is_ask(&task) {
        crate::named::over(&app, &task);
        crate::brought::forget(&app, &task);
    }
    crate::team::turn_ended(&app, &row, n, state, res.as_ref().ok().map(|r| r.outcome.answer.as_str()));
    if state == "done" && crate::sessions::maybe_auto_compact(&app, &task).await {
        return;
    }
    if crate::team::settle(&app, &task, state) {
        return;
    }
    let answer = app.db.turns(&task).ok().and_then(|t| t.into_iter().rev().find(|x| x.kind != "compact" && x.answer.is_some())).and_then(|t| t.answer);
    notice(&app, &task, state, answer, error);
}

/// Logs (secrets redacted), cancel, steering, pid and session callbacks for a task run.
fn task_control(app: &Arc<App>, task: &str, p: &Provider, live: &Arc<Live>, dir: &std::path::Path, steer: Option<mpsc::UnboundedReceiver<String>>) -> RunControl {
    let out_log = dir.join("output.log");
    let ev_log = dir.join("events.jsonl");
    let secrets: Vec<String> = p
        .env
        .values()
        .filter(|v| v.starts_with("cred:"))
        .filter_map(|v| crate::secrets::resolve(v).ok())
        .filter(|s| s.len() >= 4)
        .chain(crate::brought::of(app, task).0.secrets())
        .collect();
    let redact = move |s: &str| -> String {
        let mut s = s.to_string();
        for x in &secrets {
            s = s.replace(x.as_str(), "[redacted]");
        }
        s
    };
    // Live text for `/events?task=`: what goes into output.log, with its byte
    // position there. The lock keeps stdout and stderr writes in order.
    let (live_text, _) = crate::stream::batcher({
        let (tx, task) = (app.ext.text.clone(), task.to_string());
        move |c: crate::stream::Chunk| {
            let _ = tx.send(json!({"event": "text", "task_id": task, "offset": c.offset, "next": c.next, "text": c.text}));
            async {}
        }
    });
    let out_lock = Mutex::new(());
    let step = crate::named::follow(app, task);
    let work = app.clone();
    let id = task.to_string();
    // The agents its CLI starts itself, and its commands, can be stopped one by one.
    let caller = app.db.task_get(task).ok().flatten().and_then(|r| r.caller);
    let stops = crate::named::is_ask(task).then(|| crate::tools::Stops::new(app, caller));
    let lines = stops.as_ref().map(|s| s.lines());
    let log: run::LogSink = Arc::new(move |stream: &str, text: &str| {
        let text = redact(text);
        if matches!(stream, "text" | "step" | "agent-step" | "agent" | "said") || (stream == "command" && stops.is_some()) {
            crate::jobs::note(&work, &id, stream, &text);
        }
        if let ("agent" | "command", Some(s)) = (stream, &stops) {
            s.on_agent(&text);
        }
        let out = match stream {
            "event" => return append(&ev_log, &format!("{text}\n")),
            "stderr" => text.lines().map(|l| format!("[stderr] {l}\n")).collect::<String>(),
            "text" => text,
            "step" => {
                if let Some(step) = &step {
                    step(&text);
                }
                return;
            }
            _ => return, // steps of its own agents, what it said on the way, its agents: a live ask's, and the raw events have them
        };
        let _g = out_lock.lock().unwrap();
        let at = std::fs::metadata(&out_log).map(|m| m.len()).unwrap_or(0);
        append(&out_log, &out);
        live_text.push(at, &out);
    });
    let live2 = live.clone();
    RunControl {
        cancel: live.cancel.child_token(),
        steer,
        lines,
        log: Some(log),
        on_pid: Some(Box::new(move |pid| {
            *live2.pid.lock().unwrap() = Some(pid);
        })),
        extend: Some(live.extend.subscribe()),
        on_session: Some({
            let (app, task) = (app.clone(), task.to_string());
            Arc::new(move |s: &str| {
                let _ = app.db.task_set(&task, "session", Some(s));
                crate::jobs::note(&app, &task, "session", s);
            })
        }),
    }
}

/// Pick a task back up after a Relay restart: its agent host kept running
/// (or finished meanwhile); follow its files to the end and finish the turn.
async fn reattach_turn(app: Arc<App>, row: TaskRow, n: i64, host: PathBuf) {
    let task = row.id.clone();
    let fail = |msg: String| {
        let (app, task) = (app.clone(), task.clone());
        async move {
            let _ = app.db.task_set(&task, "error", Some(&msg));
            let _ = app.db.turn_set(&task, n, "state", Some("failed"));
            app.set_state(&task, "failed");
        }
    };
    let Some(meta) = crate::host::load_meta(&host) else {
        return fail("relay restarted and the task's run notes are missing".into()).await;
    };
    let p = match app.config().provider(&meta.provider) {
        Ok(p) => p,
        Err(e) => return fail(format!("relay restarted and can't reattach: {e}")).await,
    };
    let live = app.ext.live(&task);
    let slot = app.force_slot(&p, &task);
    app.set_state(&task, "running");
    append(&app.paths.task_dir(&task).join("output.log"), "\n[relay restarted; reattached to the running agent]\n");
    let steer_rx = if p.steer.as_ref().map(|s| s.mode.as_str()) == Some("stdin-jsonl") {
        let (tx, rx) = mpsc::unbounded_channel();
        *live.steer_tx.lock().unwrap() = Some(tx);
        Some(rx)
    } else {
        None
    };
    let dir = app.paths.task_dir(&task);
    let ctl = task_control(&app, &task, &p, &live, &dir, steer_rx);
    let replay = crate::host::seen(&host);
    let cwd = PathBuf::from(&meta.cwd);
    let vars = run::base_vars(&p, meta.model.as_deref(), &cwd);
    let out = crate::host::collect(&host, &p, &vars, &meta, ctl, replay).await;
    drop(slot);
    if out.failure.as_ref().is_some_and(|f| f.kind == FailKind::Cancelled) {
        let pid = *live.pid.lock().unwrap();
        let session = out.session.clone().or_else(|| app.db.task_get(&task).ok().flatten().and_then(|r| r.session));
        run_cancel_cmd(&p, &task, session.as_deref(), pid).await;
    }
    let model = out.model.clone().or(meta.model.clone());
    let _ = app.db.log_call(&crate::db::CallRow {
        provider: p.name.clone(),
        model: model.clone().unwrap_or_default(),
        kind: "task".into(),
        task_id: Some(task.clone()),
        duration_ms: out.duration_ms as i64,
        tokens_in: out.tokens_in as i64,
        tokens_out: out.tokens_out as i64,
        ok: out.ok(),
        error: out.failure.as_ref().map(|f| format!("{}: {}", f.kind.name(), f.message)),
    });
    let mode = meta.extra.get("mode").and_then(|m| m.as_str()).and_then(|m| Mode::parse(m).ok());
    let res = Ok(crate::app::ExecResult {
        outcome: out,
        provider: p.name.clone(),
        model,
        mode,
        skipped: vec![],
        note: Some("reattached after a Relay restart".into()),
    });
    finish_turn(app, task, n, row, res).await;
}

/// Start a turn again that was still waiting in a queue when Relay stopped.
async fn requeue(app: Arc<App>, row: TaskRow, turn: TurnRow) {
    let cfg = app.config();
    let mode = row.mode_req.as_deref().and_then(|m| Mode::parse(m).ok());
    let attachments: Vec<crate::tools::Attachment> = row
        .attachments
        .as_deref()
        .and_then(|a| serde_json::from_str::<Vec<String>>(a).ok())
        .unwrap_or_default()
        .into_iter()
        .map(|path| crate::tools::Attachment { path: Some(path), ..Default::default() })
        .collect();
    let schema = row.schema.as_deref().and_then(|s| serde_json::from_str(s).ok());
    let prep = match crate::features::Prepared::new(attachments, schema) {
        Ok(p) => Arc::new(p),
        Err(e) => {
            let _ = app.db.task_set(&row.id, "error", Some(&format!("relay restarted and can't requeue: {e}")));
            app.set_state(&row.id, "failed");
            return;
        }
    };
    let plan = if turn.n == 1 {
        match app.targets(&cfg, row.req_provider.as_deref(), row.req_model.as_deref(), row.route.as_deref()).await {
            Ok((targets, skips, direct)) => TurnPlan { targets, skips, direct, mode, resume: row.session.clone().filter(|_| row.adopted), continue_last: false, prep },
            Err(e) => {
                let _ = app.db.task_set(&row.id, "error", Some(&format!("relay restarted and can't requeue: {e}")));
                app.set_state(&row.id, "failed");
                return;
            }
        }
    } else {
        let Some(p) = row.provider.as_ref().and_then(|n| cfg.providers.get(n).cloned()) else {
            let _ = app.db.task_set(&row.id, "error", Some("relay restarted and the task's provider is gone"));
            app.set_state(&row.id, "failed");
            return;
        };
        let continue_last = row.session.is_none() && p.continue_.is_some();
        TurnPlan { targets: vec![Target { provider: p, model: row.model.clone() }], skips: vec![], direct: true, mode, resume: row.session.clone(), continue_last, prep }
    };
    app.ext.live(&row.id);
    run_turn(app, row.id.clone(), turn.n, turn.prompt.clone(), plan).await;
}

#[allow(clippy::too_many_arguments)]
async fn run_one(
    app: Arc<App>,
    task: String,
    n: i64,
    prompt: String,
    resume: Option<String>,
    continue_last: bool,
    cwd: PathBuf,
    dir: PathBuf,
    live: Arc<Live>,
    prep: Arc<crate::features::Prepared>,
    t: Target,
    choice: ModeChoice,
) -> Outcome {
    let p = t.provider.clone();
    let own = crate::brought::of(&app, &task).0;
    if let Err(e) = prep.supports(&p).and_then(|_| own.supports(&p, choice.mode)) {
        return Outcome::fail(FailKind::Config, e);
    }
    let _ = app.db.task_set(&task, "provider", Some(&p.name));
    app.set_state(&task, "queued");
    let slot = match app.acquire(&p, &task, &live.cancel).await {
        Ok(s) => s,
        Err(e) if e.starts_with("would_deadlock") => return Outcome::fail(FailKind::Config, e),
        Err(e) => return Outcome::fail(FailKind::Cancelled, e),
    };
    let _ = app.db.task_set(&task, "provider", Some(&p.name));
    let _ = app.db.task_set(&task, "model", t.model.clone().or(p.default_model()).as_deref());
    let _ = app.db.turn_set(&task, n, "provider", Some(&p.name));
    let _ = app.db.turn_set(&task, n, "state", Some("running"));
    let _ = app.db.task_set(&task, "mode", choice.mode.map(|m| m.as_str()));
    // Say so when the requested mode was lowered by the provider's `max`.
    let requested = app.db.task_get(&task).ok().flatten().and_then(|r| r.mode_req);
    if let (Some(req), Some(eff)) = (requested.as_deref(), choice.mode) {
        if req != eff.as_str() {
            append(
                &dir.join("output.log"),
                &format!("[relay] mode {req} was requested; {} runs with {} (its max is {})\n", p.name, eff.as_str(),
                    p.permissions.as_ref().and_then(|x| x.max).map(|m| m.as_str()).unwrap_or("auto")),
            );
        }
    }
    app.set_state(&task, "running");
    app.emit(json!({"event": "task", "task_id": task, "state": "running", "provider": p.name, "model": t.model}));

    let t_model = t.model.clone();
    let mut section = choice.args.clone();
    let mut vars: Vec<(String, String)> = vec![("task".into(), task.clone())];
    let mut env = std::collections::BTreeMap::new();
    // An ask that is a job: what `ask_with` adds for one that isn't.
    let led = crate::named::is_ask(&task).then(|| crate::jobs::Led::load(&app, &task));
    let team = led.as_ref().and_then(|_| crate::named::team_of(&app, &task)).filter(|_| p.agents.as_ref().is_some_and(|s| !s.team.is_empty()));
    if let Some(led) = &led {
        let asks = p.needs_input.as_ref().filter(|_| led.questions);
        if team.is_some() || asks.is_some() {
            match write_mcp_config(&app, &p, &task, &dir) {
                Ok((f, url, key)) => vars.extend([("relay_mcp_config".to_string(), f.to_string_lossy().into()), ("relay_mcp_url".into(), url), ("relay_key".into(), key)]),
                Err(e) => return Outcome::fail(FailKind::Config, format!("can't write the job's MCP config: {e:#}")),
            }
        }
        section.extend(asks.iter().flat_map(|ni| ni.args.iter().cloned()));
        match (&team, &p.agents, led.agents) {
            (Some(team), Some(sec), _) => {
                team.runs_on(&p.name, t.model.clone().or_else(|| p.default_model()).as_deref());
                env = sec.apply(1, false).1;
                section.extend(sec.off.iter().chain(&sec.team).cloned());
            }
            (None, Some(sec), Some(n)) => {
                let (args, e) = sec.apply(n.min(crate::tools::MOST_AGENTS), choice.mode == Some(Mode::Readonly));
                section.extend(args);
                env = e;
            }
            _ => {}
        }
    } else if p.needs_input.is_some() || p.team.is_some() {
        match write_mcp_config(&app, &p, &task, &dir) {
            Ok((f, url, key)) => {
                vars.push(("relay_mcp_config".into(), f.to_string_lossy().into()));
                vars.push(("relay_mcp_url".into(), url));
                vars.push(("relay_key".into(), key));
                section.extend(p.needs_input.iter().flat_map(|ni| ni.args.iter().cloned()));
                if let (Some(true), Some(dir)) = (p.team.as_ref().map(|t| t.shell), crate::host::relay_exe().parent()) {
                    let old = std::env::var_os("PATH").unwrap_or_default();
                    if let Ok(path) = std::env::join_paths(std::iter::once(dir.to_path_buf()).chain(std::env::split_paths(&old))) {
                        env.insert("PATH".to_string(), path.to_string_lossy().into_owned());
                    }
                }
                if let Some(t) = &p.team {
                    // Not twice when the mode's args have them already (OpenCode's readonly has --standalone too).
                    if t.args.is_empty() || !section.windows(t.args.len()).any(|w| w == t.args) {
                        section.extend(t.args.iter().cloned());
                    }
                    let mut v = run::base_vars(&p, t_model.as_deref(), &cwd);
                    for (k, x) in &vars {
                        v.set(k, x.clone());
                    }
                    for (k, x) in &t.env {
                        match v.subst(x) {
                            Ok(x) => env.insert(k.clone(), x),
                            Err(e) => return Outcome::fail(FailKind::Config, format!("[team] env {k}: {e:#}")),
                        };
                    }
                }
            }
            Err(e) => return Outcome::fail(FailKind::Config, format!("can't write the task's MCP config: {e:#}")),
        }
    }
    if let Some(s) = &resume {
        vars.push(("session".into(), s.clone()));
        match &p.resume {
            Some(r) => section.extend(r.args.iter().cloned()),
            None => return Outcome::fail(FailKind::Config, format!("{} has no [resume] section", p.name)),
        }
    } else if continue_last {
        match &p.continue_ {
            Some(c) => section.extend(c.args.iter().cloned()),
            None => return Outcome::fail(FailKind::Config, format!("{} has no [continue] section", p.name)),
        }
    }
    let prompt = match app.db.task_get(&task).ok().flatten() {
        _ if led.is_some() => team.map(|t| t.brief(&app)).unwrap_or_default() + &prompt,
        Some(row) if n == 1 => crate::team::with_first_messages(&app, &row, &p, crate::team::intro(&app, &row, &p, &prompt)),
        _ => prompt,
    };
    let p = own.leave_out(&p, choice.mode);
    if let Err(e) = own.apply(&p, choice.mode, &dir, &mut section, &mut env) {
        return Outcome::fail(FailKind::Config, e);
    }
    let work = dir.join(format!("turn-{n}"));
    let (prompt, blocks) = match prep.apply(&p, &prompt, &work, &mut section, &mut vars) {
        Ok(x) => x,
        Err(e) => return Outcome::fail(FailKind::Config, e),
    };

    let steer_rx = if p.steer.as_ref().map(|s: &SteerSec| s.mode.as_str()) == Some("stdin-jsonl") {
        let (tx, rx) = mpsc::unbounded_channel();
        *live.steer_tx.lock().unwrap() = Some(tx);
        Some(rx)
    } else {
        None
    };
    let ctl = task_control(&app, &task, &p, &live, &dir, steer_rx);
    let req = RunRequest {
        provider: p.clone(),
        model: t.model.clone(),
        prompt,
        cwd,
        section_args: section,
        vars,
        extra_blocks: blocks,
        env,
        work_dir: work.clone(),
        timeout: Duration::from_secs(p.timeout_s),
        structured_spec: prep.structured_spec(&p),
        host_dir: Some(work.join("host")),
        meta: json!({"mode": choice.mode, "turn": n}),
    };
    let mut out = run::run(req, ctl).await;
    if let Some(f) = &mut out.failure {
        own.redact(&mut f.message);
    }
    let pid = *live.pid.lock().unwrap();
    drop(slot);
    append(&dir.join("output.log"), "\n");
    if out.failure.as_ref().is_some_and(|f| f.kind == FailKind::Cancelled) {
        let session = out.session.clone().or_else(|| app.db.task_get(&task).ok().flatten().and_then(|r| r.session));
        run_cancel_cmd(&p, &task, session.as_deref(), pid).await;
    }
    out
}

/// The provider's `[cancel]` command, after the process-tree kill.
async fn run_cancel_cmd(p: &Provider, task: &str, session: Option<&str>, pid: Option<u32>) {
    let Some(c) = &p.cancel else { return };
    let mut vars = run::base_vars(p, None, &std::env::temp_dir());
    vars.set("task", task);
    vars.set_opt("session", session.map(String::from));
    vars.set_opt("pid", pid.map(|x| x.to_string()));
    if let Ok(argv) = vars.subst_all(&c.run) {
        let env = run::provider_env(p, &vars).unwrap_or_default();
        let _ = crate::spawn::run_capture(&argv, &std::env::temp_dir(), &env, Duration::from_secs(20)).await;
    }
}

pub fn notice(app: &App, task: &str, state: &str, answer: Option<String>, error: Option<String>) {
    let row = app.db.task_get(task).ok().flatten();
    let short: String = answer.clone().or(error.clone()).unwrap_or_default().chars().take(180).collect();
    app.emit(json!({"event": "task", "task_id": task, "state": state, "provider": row.as_ref().and_then(|r| r.provider.clone()),
                    "summary": short, "error": error}));
    let want = row.as_ref().map(|r| r.notify).unwrap_or(true) && app.config().relay.notify;
    if want && matches!(state, "done" | "failed" | "needs_input") {
        let title = format!("Relay: task {} {}", &task[..task.len().min(8)], state.replace('_', " "));
        crate::events::toast(&title, &short, Some(&app.paths.task_dir(task).join("output.log")));
    }
}

/// Mark tasks left active by a previous run as failed (their processes died with it).
pub async fn on_start(app: &Arc<App>) {
    // The teams of jobs first: their agents, picked up below, belong to them.
    let jobs: Vec<TaskRow> = ACTIVE.iter().flat_map(|s| app.db.task_list(Some(s), 10_000).unwrap_or_default()).filter(|r| crate::named::is_ask(&r.id)).collect();
    for r in &jobs {
        crate::named::back(app, &r.id);
    }
    for st in ACTIVE {
        let Ok(rows) = app.db.task_list(Some(st), 10_000) else { continue };
        for r in rows {
            let own = crate::brought::of(app, &r.id).0;
            if !own.is_empty() {
                crate::brought::keep(app, &r.id, own);
            }
            let turns = app.db.turns(&r.id).unwrap_or_default();
            let Some(last) = turns.iter().max_by_key(|t| t.n).cloned() else {
                let _ = app.db.task_set(&r.id, "error", Some("relay restarted before the task had a turn"));
                let _ = app.db.task_set(&r.id, "state", Some("failed"));
                continue;
            };
            let host = app.paths.task_dir(&r.id).join(format!("turn-{}", last.n)).join("host");
            // One of an ask's agents, and not of a job's: the ask ended with the old Relay, so this ends too.
            if r.parent.as_deref().is_some_and(crate::named::is_ask) && crate::named::team_of(app, &r.id).is_none() {
                app.ext.live(&r.id).cancel.cancel();
                if !crate::host::resumable(&host) {
                    let _ = app.db.turn_set(&r.id, last.n, "state", Some("cancelled"));
                    let _ = app.db.task_set(&r.id, "state", Some("cancelled"));
                    continue;
                }
            }
            if crate::host::resumable(&host) {
                // The agent kept running under its host: follow it again.
                tracing::info!("reattaching task {} turn {}", r.id, last.n);
                tokio::spawn(reattach_turn(app.clone(), r.clone(), last.n, host));
                continue;
            }
            if !host.join("run.json").exists() && last.started.is_none() || (r.state == "queued" && !host.exists()) {
                // Never launched (still in a queue): start it again.
                tracing::info!("requeueing task {} turn {}", r.id, last.n);
                tokio::spawn(requeue(app.clone(), r.clone(), last));
                continue;
            }
            let _ = app.db.task_set(&r.id, "error", Some("relay restarted and the agent is gone; continue_task resumes it if it has a session"));
            let _ = app.db.task_set(&r.id, "state", Some("failed"));
            for t in turns.iter().filter(|t| ACTIVE.contains(&t.state.as_str())) {
                let _ = app.db.turn_set(&r.id, t.n, "state", Some("failed"));
            }
        }
    }
    // A job whose lead is gone is over, agents and all.
    for r in jobs.iter().filter(|r| app.db.task_get(&r.id).ok().flatten().is_none_or(|r| !ACTIVE.contains(&r.state.as_str()))) {
        crate::named::over(app, &r.id);
    }
    crate::brought::sweep(app);
    crate::named::back_to_work(app);
    crate::cleanup::start(app.clone());
    crate::extras::start_scheduler(app.clone());
}

// ---------- needs_input ----------

pub fn is_in_subtree(app: &App, root: &str, id: &str) -> bool {
    id == root || app.ancestors(id).iter().any(|a| a == root)
}

/// The CLI's permission-prompt hook. Blocks until `respond` or timeout (deny).
pub async fn approve(app: &Arc<App>, task: &str, tool: &str, input: Value) -> Value {
    let live = app.ext.live(task);
    let input_s = input.to_string();
    if live.allow_rules.lock().unwrap().contains(tool) {
        let _ = app.db.decision_log(task, Some(tool), Some(&input_s), "allow (allow_session rule)", "relay");
        return json!({"behavior": "allow", "updatedInput": input});
    }
    // Talking to its own team is not something to ask a person about.
    if crate::team::is_own_tool(tool) {
        let _ = app.db.decision_log(task, Some(tool), Some(&input_s), "allow (team tool)", "relay");
        return json!({"behavior": "allow", "updatedInput": input});
    }
    // Part of an ask whose caller doesn't answer.
    let part = crate::named::questions(app, task);
    if part == Some(false) {
        let _ = app.db.decision_log(task, Some(tool), Some(&input_s), "deny (nobody to ask)", "relay");
        return json!({"behavior": "deny", "message": "Not allowed, and nobody can be asked. Do without it, and say in your report what you couldn't do."});
    }
    let _one = tokio::select! {
        g = live.asking.lock() => g,
        _ = live.cancel.cancelled() => return json!({"behavior": "deny", "message": "The task was cancelled."}),
    };
    // The question before this one may have been answered "always".
    if live.allow_rules.lock().unwrap().contains(tool) {
        let _ = app.db.decision_log(task, Some(tool), Some(&input_s), "allow (allow_session rule)", "relay");
        return json!({"behavior": "allow", "updatedInput": input});
    }
    let (tx, rx) = oneshot::channel();
    let question = json!({"tool": tool, "input": input, "asked_at": crate::db::now()});
    if part.is_some() {
        crate::named::tell_question(app, task, Some(&json!({"tool": tool, "input": question["input"]})));
    }
    app.ext.pending.lock().unwrap().insert(task.to_string(), Pending { question, tx });
    app.set_state(task, "needs_input");
    let preview: String = format!("{tool}: {input_s}").chars().take(160).collect();
    notice(app, task, "needs_input", Some(format!("wants to use {preview}")), None);
    let timeout = app.config().relay.needs_input_timeout_s;
    let started = Instant::now();
    let cancel = live.cancel.clone();
    let answer = tokio::select! {
        r = rx => r.ok(),
        _ = tokio::time::sleep(Duration::from_secs(timeout)) => None,
        _ = cancel.cancelled() => Some(("deny".to_string(), "cancel".to_string(), None)),
    };
    app.ext.pending.lock().unwrap().remove(task);
    live.extend.send_modify(|d| *d += started.elapsed());
    let (ans, by, done) = answer.unwrap_or_else(|| ("deny".into(), format!("timeout after {timeout}s"), None));
    let _ = app.db.decision_log(task, Some(tool), Some(&input_s), &ans, &by);
    if part.is_some() {
        crate::named::tell_question(app, task, None);
    }
    if app.db.task_get(task).ok().flatten().is_some_and(|r| r.state == "needs_input") {
        app.set_state(task, "running");
    }
    if let Some(done) = done {
        let _ = done.send(());
    }
    let who = match by.strip_prefix("task:") {
        Some(t) => format!("Agent {t}"),
        None => "The user".into(),
    };
    match ans.as_str() {
        "allow" => json!({"behavior": "allow", "updatedInput": input}),
        "allow_session" => {
            live.allow_rules.lock().unwrap().insert(tool.to_string());
            json!({"behavior": "allow", "updatedInput": input})
        }
        "deny" => json!({"behavior": "deny", "message": format!("{who} denied this ({by}).")}),
        text => json!({"behavior": "deny", "message": format!("{who} answered instead of allowing: {text}")}),
    }
}
