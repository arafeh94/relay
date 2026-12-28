//! `relay` with no command: a chat screen in the terminal. Every conversation
//! is a Relay task (so a provider session), listed in a sidebar to switch with
//! one click; each works in its own folder, whose git state is shown.

pub mod git;
pub mod md;
pub mod select;
pub mod theme;
mod ui;

use crate::client::{Client, ToolError};
use crate::paths::Paths;
use anyhow::Result;
use crossterm::event::{Event, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind};
use futures::StreamExt;
use ratatui::layout::Rect;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

// ---------- state ----------

#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    User(String),
    Queued(String),
    Tool { name: String, arg: String },
    Answer(String),
    Note(String),
    Error(String),
    /// A rule across the chat with a word in it ("context cleared").
    Divider(String),
}

#[derive(Debug, Clone)]
pub struct Session {
    pub uid: u64,
    pub task_id: Option<String>,
    pub title: String,
    pub cwd: String,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub mode: Option<String>,
    pub isolate: bool,
    /// A draft that continues a provider session: (provider, session id).
    pub resume: Option<(String, String)>,
    /// draft | queued | running | needs_input | done | failed | cancelled
    pub state: String,
    pub created: String,
    pub items: Vec<Item>,
    pub loaded: bool,
    pub loading: bool,
    pub polling: bool,
    pub queued: Vec<String>,
    pub question: Option<String>,
    pub turn_started: Option<Instant>,
    /// Who started it (the key name), for headless sessions.
    pub caller: Option<String>,
    /// Place in the provider's line while queued (1 = next).
    pub queue_pos: Option<u64>,
    pub last_tool: Option<String>,
    pub tool_ids: HashSet<String>,
    pub footer: Option<String>,
    /// Chat lines scrolled up from the bottom (0 = follow).
    pub scroll: usize,
    pub version: u64,
}

impl Session {
    fn draft(uid: u64, cwd: String) -> Session {
        Session {
            uid,
            task_id: None,
            title: "New session".into(),
            cwd,
            provider: None,
            model: None,
            mode: None,
            isolate: false,
            resume: None,
            state: "draft".into(),
            created: chrono::Utc::now().to_rfc3339(),
            items: vec![],
            loaded: true,
            loading: false,
            polling: false,
            queued: vec![],
            question: None,
            turn_started: None,
            caller: None,
            queue_pos: None,
            last_tool: None,
            tool_ids: HashSet::new(),
            footer: None,
            scroll: 0,
            version: 0,
        }
    }

    pub fn active(&self) -> bool {
        matches!(self.state.as_str(), "queued" | "running")
    }

    fn touch(&mut self) {
        self.version += 1;
    }

    /// Stream text into the answer being written (a new one after a tool step).
    fn push_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        match self.items.last_mut() {
            Some(Item::Answer(a)) => a.push_str(text),
            _ => {
                let t = text.trim_start_matches('\n');
                if !t.trim().is_empty() {
                    self.items.push(Item::Answer(t.to_string()));
                }
            }
        }
        self.touch();
    }

    /// Text of this turn's answers (since the last user message).
    fn turn_text(&self) -> String {
        let start = self.items.iter().rposition(|i| matches!(i, Item::User(_))).map(|i| i + 1).unwrap_or(0);
        self.items[start..].iter().filter_map(|i| if let Item::Answer(a) = i { Some(a.as_str()) } else { None }).collect::<Vec<_>>().join("\n")
    }
}

#[derive(Debug, Clone, Default)]
pub struct Provider {
    pub name: String,
    pub description: String,
    pub default_model: Option<String>,
    pub ready: bool,
    pub state: String,
    pub sessions: bool,
    /// Takes slash commands (/clear, /compact ...) in a session.
    pub slash: bool,
    /// Can answer apps: it has the answer-only mode.
    pub answers: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GitTab {
    Branches,
    Changes,
    Log,
    Worktrees,
}

pub struct GitView {
    pub cwd: String,
    pub tab: GitTab,
    pub sel: usize,
    pub detail: Option<git::Detail>,
    pub diff: Option<(String, Vec<String>, usize)>,
    pub new_branch: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum NewFocus {
    Folder,
    Provider,
    Mode,
    Resume,
}

pub struct NewView {
    pub folder: String,
    pub sugg: Vec<String>,
    /// highlighted row: suggestions, then "new git worktree"
    pub sel: usize,
    pub focus: NewFocus,
    pub provider: usize,
    pub model: usize,
    pub mode: usize,
    pub resumable: Vec<Value>,
    pub resume_sel: usize,
    pub resume_for: (String, String),
}

pub const MODES: [&str; 5] = ["default", "readonly", "ask", "auto", "allow"];

pub struct ProviderView {
    pub sel: usize,
    pub model: usize,
    pub test: Option<String>,
    /// Picks the model that answers apps instead of the session's: what `[route.apps]` has now.
    pub apps: Option<String>,
}

impl ProviderView {
    /// Is this provider in the list?
    pub fn lists(&self, p: &Provider) -> bool {
        self.apps.is_none() || p.answers
    }
}

pub struct TasksView {
    pub rows: Vec<Value>,
    pub sel: usize,
    pub tail: Vec<String>,
}

pub enum Overlay {
    None,
    Help,
    Provider(ProviderView),
    Tasks(TasksView),
    Git(GitView),
    New(NewView),
}

pub struct Cmd {
    pub name: &'static str,
    pub about: &'static str,
}

pub const COMMANDS: &[Cmd] = &[
    Cmd { name: "/clear", about: "Clear this session's context (where the provider can; else a fresh session here)" },
    Cmd { name: "/compact", about: "Sent to the session's CLI: compact the conversation" },
    Cmd { name: "/new", about: "New session (folder, provider, model) or resume one" },
    Cmd { name: "/provider", about: "Switch provider or model" },
    Cmd { name: "/apps", about: "Switch the model that answers apps" },
    Cmd { name: "/git", about: "Branches, changes, log and worktrees of this folder" },
    Cmd { name: "/tasks", about: "Every task: status, log, cancel" },
    Cmd { name: "/run", about: "Start another session in this folder with this prompt" },
    Cmd { name: "/resume", about: "Continue a session started elsewhere (a terminal too)" },
    Cmd { name: "/cancel", about: "Stop the running turn" },
    Cmd { name: "/help", about: "All commands and shortcuts" },
    Cmd { name: "/quit", about: "Leave (sessions keep running in Relay)" },
];

pub enum Ev {
    Tasks(Vec<Value>),
    Providers(Value),
    Opened { uid: u64, msgs: Vec<(String, String)>, live: String, log_next: u64, ev_next: u64, state: String, question: Option<String> },
    Started { uid: u64, res: Result<Value, String> },
    Continued { uid: u64, res: Result<(u64, u64), String> },
    Live { task: String, text: String },
    Tools { task: String, steps: Vec<md::ToolStep> },
    State { task: String, state: String },
    Queue { task: String, pos: Option<u64> },
    Question { task: String, q: String },
    Done { task: String, result: Value },
    Git(String, Option<git::Summary>),
    GitDetail(String, git::Detail),
    GitDiff(String, String),
    GitRan(Result<String, String>),
    Models(String, Vec<String>),
    Resumable(String, String, Vec<Value>),
    TaskRows(Vec<Value>),
    TaskStatus(Value),
    TaskTail(String, Vec<String>),
    Info(String),
    Error(String),
    Deleted { uid: u64, res: Result<(), String> },
}

/// Ctrl+B cycles the sidebar through these.
#[derive(Debug, Clone, Copy, PartialEq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SidebarSize {
    #[default]
    Extended,
    Small,
    Hidden,
}

impl SidebarSize {
    pub fn next(self) -> SidebarSize {
        match self {
            SidebarSize::Extended => SidebarSize::Small,
            SidebarSize::Small => SidebarSize::Hidden,
            SidebarSize::Hidden => SidebarSize::Extended,
        }
    }
}

/// Which sessions the sidebar lists: the ones started from this terminal, or
/// the ones other apps started through Relay.
#[derive(Debug, Clone, Copy, PartialEq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum List {
    #[default]
    Sessions,
    Headless,
}

/// What the terminal remembers between runs (terminal.json in Relay's folder).
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Remembered {
    #[serde(default)]
    pub sidebar: SidebarSize,
    #[serde(default)]
    pub list: List,
    /// Tasks started from a relay terminal (the rest are headless).
    #[serde(default)]
    pub tasks: Vec<String>,
}

impl Remembered {
    pub fn load(file: &std::path::Path) -> Remembered {
        std::fs::read_to_string(file).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    /// Save, keeping task ids another terminal added meanwhile.
    pub fn save(&self, file: &std::path::Path) {
        let mut tasks = Remembered::load(file).tasks;
        for t in &self.tasks {
            if !tasks.contains(t) {
                tasks.push(t.clone());
            }
        }
        let skip = tasks.len().saturating_sub(2000);
        let out = Remembered { sidebar: self.sidebar, list: self.list, tasks: tasks.split_off(skip) };
        if let Ok(t) = serde_json::to_string_pretty(&out) {
            let _ = std::fs::write(file, t);
        }
    }
}

/// The file the terminal keeps its choices and own tasks in.
pub fn state_file(paths: &Paths) -> std::path::PathBuf {
    paths.root.join("terminal.json")
}

/// Note a task the relay terminal (screen or commands) started.
pub fn remember_task(paths: &Paths, task: &str) {
    let file = state_file(paths);
    let mut r = Remembered::load(&file);
    r.tasks = vec![task.to_string()];
    r.save(&file);
}

pub struct App {
    pub client: Arc<Client>,
    pub tx: UnboundedSender<Ev>,
    pub sessions: Vec<Session>,
    pub selected: u64,
    next_uid: u64,
    pub input: String,
    pub cursor: usize,
    pub history: Vec<String>,
    hist_pos: Option<usize>,
    pub menu_sel: usize,
    pub overlay: Overlay,
    pub sidebar: SidebarSize,
    pub list: List,
    /// Tasks started from a relay terminal.
    pub mine: HashSet<String>,
    /// Where the sidebar choices and own tasks are kept (none in tests).
    pub state_file: Option<std::path::PathBuf>,
    /// The selection in the other list, to come back to.
    other_selected: Option<u64>,
    /// The remembered list, shown once the tasks are in.
    pub pending_list: Option<List>,
    /// ctrl+d was pressed on this session: a second one deletes it.
    pub confirm_delete: Option<u64>,
    pub providers: Vec<Provider>,
    pub routes: Vec<String>,
    pub models: HashMap<String, Vec<String>>,
    pub default_provider: Option<String>,
    pub default_model: Option<String>,
    pub git: HashMap<String, Option<git::Summary>>,
    pub status: Option<(String, bool, Instant)>,
    pub quit: bool,
    pub dirty: bool,
    pub launch_cwd: String,
    pub version: &'static str,
    // click targets from the last frame
    pub hits: Vec<(Rect, Hit)>,
    /// Panels a selection can live in (sidebar, main), from the last frame.
    pub panels: Vec<Rect>,
    pub sel: Option<select::Selection>,
    /// Tests: copies land here instead of on the clipboard.
    pub copied: Option<Vec<String>>,
    last_click: Option<(Instant, u16, u16, u8)>,
    pub chat_area: Rect,
    last_tasks: Instant,
    last_git: Instant,
    ctrl_c: Option<Instant>,
    esc: Option<Instant>,
    pub spin: usize,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Hit {
    Session(u64),
    NewSession,
    /// The "↓ N more" badge: back to the end of the chat.
    End,
    /// Show this list in the sidebar.
    List(List),
}

// ---------- background jobs ----------

fn spawn<F>(f: F)
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    tokio::spawn(f);
}

fn err_text(e: anyhow::Error) -> String {
    match e.downcast_ref::<ToolError>() {
        Some(t) => t.to_string(),
        None => format!("{e:#}"),
    }
}

/// Remove Relay's turn markers and stderr lines from live text.
pub fn clean_live(text: &str) -> String {
    let mut out = String::new();
    for piece in text.split_inclusive('\n') {
        let t = piece.trim_end_matches(['\r', '\n']);
        if (t.starts_with("=== turn ") && t.ends_with("===")) || t.starts_with("[stderr] ") {
            continue;
        }
        out.push_str(piece);
    }
    out
}

async fn read_to_end(c: &Client, task: &str, stream: &str) -> Result<(String, u64)> {
    let (mut all, mut since) = (String::new(), 0u64);
    loop {
        let v = c.call("task_log", json!({"task_id": task, "since": since, "stream": stream})).await?;
        all.push_str(v["text"].as_str().unwrap_or(""));
        since = v["next"].as_u64().unwrap_or(since);
        if v["more"] != true {
            return Ok((all, since));
        }
    }
}

/// Follow a running task: live text, tool steps, state changes, then its result.
fn poll(c: Arc<Client>, tx: UnboundedSender<Ev>, task: String, cwd: String, mut log_next: u64, mut ev_next: u64) {
    spawn(async move {
        let mut carry = String::new();
        let mut last_state = String::new();
        loop {
            let v = match c.call("task_log", json!({"task_id": task, "since": log_next})).await {
                Ok(v) => v,
                Err(e) => {
                    let _ = tx.send(Ev::Error(err_text(e)));
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    continue;
                }
            };
            let text = clean_live(v["text"].as_str().unwrap_or(""));
            log_next = v["next"].as_u64().unwrap_or(log_next);
            if !text.is_empty() {
                let _ = tx.send(Ev::Live { task: task.clone(), text });
            }
            if let Ok(e) = c.call("task_log", json!({"task_id": task, "since": ev_next, "stream": "events"})).await {
                ev_next = e["next"].as_u64().unwrap_or(ev_next);
                carry.push_str(e["text"].as_str().unwrap_or(""));
                let mut steps = Vec::new();
                while let Some(i) = carry.find('\n') {
                    let line: String = carry.drain(..=i).collect();
                    steps.extend(md::tool_steps(line.trim(), &cwd));
                }
                if !steps.is_empty() {
                    let _ = tx.send(Ev::Tools { task: task.clone(), steps });
                }
            }
            if v["more"] == true {
                continue;
            }
            let state = v["state"].as_str().unwrap_or("").to_string();
            if state == "queued" {
                if let Ok(s) = c.call("task_status", json!({"task_id": task})).await {
                    let _ = tx.send(Ev::Queue { task: task.clone(), pos: s["queue_position"].as_u64() });
                }
            }
            if state != last_state {
                let _ = tx.send(Ev::State { task: task.clone(), state: state.clone() });
                if state == "needs_input" {
                    if let Ok(s) = c.call("task_status", json!({"task_id": task})).await {
                        if let Some(q) = crate::client::question_of(&s) {
                            let _ = tx.send(Ev::Question { task: task.clone(), q });
                        }
                    }
                }
                last_state = state.clone();
            }
            if !matches!(state.as_str(), "queued" | "running" | "needs_input") {
                let result = c.call("task_result", json!({"task_id": task})).await.unwrap_or(Value::Null);
                let _ = tx.send(Ev::Done { task, result });
                return;
            }
            tokio::time::sleep(Duration::from_millis(if state == "needs_input" { 1000 } else { 300 })).await;
        }
    });
}

fn msgs_of(v: &Value) -> Vec<(String, String)> {
    let list = v.as_array().cloned().or_else(|| v["messages"].as_array().cloned()).unwrap_or_default();
    list.iter().map(|m| (m["role"].as_str().unwrap_or("").to_string(), m["text"].as_str().unwrap_or("").to_string())).collect()
}

/// Relay's providers as the screen shows them.
pub fn parse_providers(v: &Value) -> (Vec<Provider>, Vec<String>) {
    let ps = v["providers"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|p| {
            let reachable = p["reachable"] != false;
            let signed_out = p["auth"]["state"] == "signed_out";
            let state = if !reachable { "unreachable" } else if signed_out { "signed out" } else { "ready" };
            Provider {
                name: p["name"].as_str().unwrap_or("").into(),
                description: p["description"].as_str().unwrap_or("").into(),
                default_model: p["default_model"].as_str().map(String::from),
                ready: reachable && !signed_out,
                state: state.into(),
                sessions: p["features"].as_array().is_some_and(|f| f.iter().any(|x| x == "sessions")),
                slash: p["features"].as_array().is_some_and(|f| f.iter().any(|x| x == "slash")),
                answers: p["features"].as_array().is_some_and(|f| f.iter().any(|x| x == "answer")),
            }
        })
        .collect();
    let routes = v["routes"].as_object().map(|r| r.keys().cloned().collect()).unwrap_or_default();
    (ps, routes)
}

/// Folders to offer for a new session: the typed one, its subfolders that
/// match, and recent session folders.
pub fn folder_suggestions(typed: &str, recent: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let add = |p: String, out: &mut Vec<String>| {
        if !out.iter().any(|x| x.eq_ignore_ascii_case(&p)) {
            out.push(p);
        }
    };
    let t = typed.trim().trim_matches('"');
    let tl = t.to_lowercase();
    if !t.is_empty() && std::path::Path::new(t).is_dir() {
        add(t.trim_end_matches('\\').to_string(), &mut out);
    }
    for r in recent {
        if tl.is_empty() || r.to_lowercase().contains(&tl) {
            add(r.clone(), &mut out);
        }
    }
    // subfolders of the typed path's parent that start with what was typed
    let p = std::path::Path::new(t);
    let (dir, prefix) = if t.ends_with('\\') || t.ends_with('/') { (Some(p), String::new()) } else { (p.parent(), p.file_name().map(|f| f.to_string_lossy().to_lowercase()).unwrap_or_default()) };
    if let Some(Ok(rd)) = dir.filter(|d| !d.as_os_str().is_empty()).map(std::fs::read_dir) {
        let mut subs: Vec<String> = rd
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|f| f.is_dir()))
            .map(|e| e.path().display().to_string())
            .filter(|s| {
                let name = s.rsplit(['\\', '/']).next().unwrap_or("").to_lowercase();
                name.starts_with(&prefix) && !name.starts_with('.')
            })
            .collect();
        subs.sort();
        for s in subs.into_iter().take(8) {
            add(s, &mut out);
        }
    }
    out.truncate(8);
    out
}

impl App {
    fn new(client: Arc<Client>, tx: UnboundedSender<Ev>, cwd: String) -> App {
        let draft = Session::draft(1, cwd.clone());
        App {
            client,
            tx,
            sessions: vec![draft],
            selected: 1,
            next_uid: 2,
            input: String::new(),
            cursor: 0,
            history: vec![],
            hist_pos: None,
            menu_sel: 0,
            overlay: Overlay::None,
            sidebar: SidebarSize::Extended,
            list: List::Sessions,
            mine: HashSet::new(),
            state_file: None,
            other_selected: None,
            pending_list: None,
            confirm_delete: None,
            providers: vec![],
            routes: vec![],
            models: HashMap::new(),
            default_provider: None,
            default_model: None,
            git: HashMap::new(),
            status: None,
            quit: false,
            dirty: true,
            launch_cwd: cwd,
            version: env!("CARGO_PKG_VERSION"),
            hits: vec![],
            panels: vec![],
            sel: None,
            copied: None,
            last_click: None,
            chat_area: Rect::default(),
            last_tasks: Instant::now() - Duration::from_secs(60),
            last_git: Instant::now() - Duration::from_secs(60),
            ctrl_c: None,
            esc: None,
            spin: 0,
        }
    }

    pub fn session(&self) -> &Session {
        self.sessions.iter().find(|s| s.uid == self.selected).unwrap_or(&self.sessions[0])
    }

    pub fn session_mut(&mut self) -> &mut Session {
        let i = self.sessions.iter().position(|s| s.uid == self.selected).unwrap_or(0);
        &mut self.sessions[i]
    }

    fn by_task(&mut self, task: &str) -> Option<&mut Session> {
        self.sessions.iter_mut().find(|s| s.task_id.as_deref() == Some(task))
    }

    fn by_uid(&mut self, uid: u64) -> Option<&mut Session> {
        self.sessions.iter_mut().find(|s| s.uid == uid)
    }

    pub fn info(&mut self, msg: impl Into<String>) {
        self.status = Some((msg.into(), false, Instant::now()));
        self.dirty = true;
    }

    pub fn error(&mut self, msg: impl Into<String>) {
        self.status = Some((msg.into(), true, Instant::now()));
        self.dirty = true;
    }

    /// The provider and model a session shows (its own, else the defaults).
    pub fn shown_provider(&self, s: &Session) -> (String, String) {
        let p = s.provider.clone().or(self.default_provider.clone()).unwrap_or_else(|| "auto".into());
        let m = s.model.clone().or_else(|| if s.provider.is_none() { self.default_model.clone() } else { None }).or_else(|| self.providers.iter().find(|x| x.name == p).and_then(|x| x.default_model.clone())).unwrap_or_default();
        (p, m)
    }

    fn new_draft(&mut self, cwd: String) -> u64 {
        let uid = self.next_uid;
        self.next_uid += 1;
        let mut d = Session::draft(uid, cwd);
        d.provider = self.default_provider.clone();
        d.model = self.default_model.clone();
        // drafts sit above the tasks
        let at = self.sessions.iter().take_while(|s| s.state == "draft").count();
        self.sessions.insert(at, d);
        uid
    }

    fn select(&mut self, uid: u64) {
        self.selected = uid;
        // the sidebar shows the list the session belongs to
        let list = if self.is_mine(self.session()) { List::Sessions } else { List::Headless };
        if list != self.list {
            self.list = list;
            self.save_state();
        }
        self.overlay = Overlay::None;
        self.dirty = true;
        self.ensure_loaded();
        self.refresh_git_now(&self.session().cwd.clone());
    }

    fn move_selection(&mut self, delta: i64) {
        let shown = self.shown();
        let n = shown.len() as i64;
        if n == 0 {
            return;
        }
        let i = shown.iter().position(|&k| self.sessions[k].uid == self.selected).map(|i| i as i64).unwrap_or(if delta > 0 { -1 } else { 0 });
        let j = (i + delta).rem_euclid(n) as usize;
        let uid = self.sessions[shown[j]].uid;
        self.select(uid);
    }

    /// Started from a relay terminal (drafts too), as opposed to headless.
    pub fn is_mine(&self, s: &Session) -> bool {
        s.task_id.as_ref().is_none_or(|t| self.mine.contains(t))
    }

    /// Indexes of the sessions in the sidebar's list.
    pub fn shown(&self) -> Vec<usize> {
        let want = self.list == List::Sessions;
        (0..self.sessions.len()).filter(|&i| self.is_mine(&self.sessions[i]) == want).collect()
    }

    pub fn set_list(&mut self, list: List) {
        if self.list == list {
            return;
        }
        let back = self.other_selected.replace(self.selected);
        self.list = list;
        let shown = self.shown();
        let pick = back.filter(|u| shown.iter().any(|&k| self.sessions[k].uid == *u)).or_else(|| shown.first().map(|&k| self.sessions[k].uid));
        match pick {
            Some(uid) => self.select(uid),
            None if list == List::Sessions => {
                let uid = self.new_draft(self.launch_cwd.clone());
                self.select(uid);
            }
            None => self.info("no headless sessions: other apps haven't started any through Relay"),
        }
        self.save_state();
        self.dirty = true;
    }

    fn save_state(&self) {
        if let Some(f) = &self.state_file {
            Remembered { sidebar: self.sidebar, list: self.list, tasks: self.mine.iter().cloned().collect() }.save(f);
        }
    }

    // ---------- loading ----------

    fn refresh_tasks(&mut self) {
        self.last_tasks = Instant::now();
        let (c, tx) = (self.client.clone(), self.tx.clone());
        spawn(async move {
            if let Ok(v) = c.call("tasks", json!({"limit": 40})).await {
                let rows = v.as_array().cloned().unwrap_or_default();
                let _ = tx.send(Ev::Tasks(rows));
            }
        });
    }

    fn refresh_git(&mut self) {
        self.last_git = Instant::now();
        let mut cwds: Vec<String> = self.sessions.iter().map(|s| s.cwd.clone()).collect();
        cwds.sort();
        cwds.dedup();
        for cwd in cwds.into_iter().take(16) {
            self.refresh_git_now(&cwd);
        }
    }

    fn refresh_git_now(&self, cwd: &str) {
        let (tx, cwd) = (self.tx.clone(), cwd.to_string());
        spawn(async move {
            let c2 = cwd.clone();
            let s = tokio::task::spawn_blocking(move || git::summary(std::path::Path::new(&c2))).await.ok().flatten();
            let _ = tx.send(Ev::Git(cwd, s));
        });
    }

    fn ensure_loaded(&mut self) {
        let (c, tx) = (self.client.clone(), self.tx.clone());
        let s = self.session_mut();
        if s.loaded || s.loading {
            return;
        }
        s.loading = true;
        let (uid, task) = (s.uid, s.task_id.clone());
        let Some(task) = task else { return };
        spawn(async move {
            let msgs = c.call("transcript", json!({"task_id": task, "format": "json"})).await.map(|v| msgs_of(&v)).unwrap_or_default();
            let st = c.call("task_status", json!({"task_id": task})).await.unwrap_or(Value::Null);
            let state = st["state"].as_str().unwrap_or("done").to_string();
            let question = crate::client::question_of(&st);
            let (mut live, mut log_next, mut ev_next) = (String::new(), 0, 0);
            if matches!(state.as_str(), "queued" | "running" | "needs_input") {
                if let Ok((all, end)) = read_to_end(&c, &task, "text").await {
                    let after = all.rfind("=== turn ").and_then(|i| all[i..].find('\n').map(|j| i + j + 1)).unwrap_or(0);
                    live = clean_live(&all[after..]);
                    log_next = end;
                }
                ev_next = read_to_end(&c, &task, "events").await.map(|(_, e)| e).unwrap_or(0);
            }
            let _ = tx.send(Ev::Opened { uid, msgs, live, log_next, ev_next, state, question });
        });
    }

    fn load_resume_transcript(&mut self, uid: u64, provider: String, session: String) {
        let (c, tx) = (self.client.clone(), self.tx.clone());
        spawn(async move {
            let msgs = c.call("transcript", json!({"provider": provider, "session": session, "format": "json"})).await.map(|v| msgs_of(&v)).unwrap_or_default();
            let _ = tx.send(Ev::Opened { uid, msgs, live: String::new(), log_next: 0, ev_next: 0, state: "draft".into(), question: None });
        });
    }

    // ---------- sending ----------

    fn send(&mut self, text: String) {
        let text = text.trim_end().to_string();
        if text.is_empty() {
            return;
        }
        self.history.push(text.clone());
        self.hist_pos = None;
        let (c, tx) = (self.client.clone(), self.tx.clone());
        let s = self.session_mut();
        s.scroll = 0;
        if s.state == "needs_input" {
            let answer = match text.as_str() {
                "y" | "yes" => "allow".to_string(),
                "n" | "no" => "deny".to_string(),
                "a" => "allow_session".to_string(),
                t => t.to_string(),
            };
            let task = s.task_id.clone().unwrap_or_default();
            s.items.push(Item::User(format!("{text}  ({answer})")));
            s.question = None;
            s.state = "running".into();
            s.touch();
            spawn(async move {
                if let Err(e) = c.call("respond", json!({"task_id": task, "answer": answer})).await {
                    let _ = tx.send(Ev::Error(err_text(e)));
                }
            });
            return;
        }
        if s.active() || s.loading && s.task_id.is_some() {
            s.queued.push(text.clone());
            s.items.push(Item::Queued(text));
            s.touch();
            return;
        }
        s.items.push(Item::User(text.clone()));
        s.turn_started = Some(Instant::now());
        s.last_tool = None;
        s.footer = None;
        s.state = "queued".into();
        s.touch();
        let uid = s.uid;
        match s.task_id.clone() {
            None => {
                if s.title == "New session" {
                    s.title = crate::client::one_line(&text, 60);
                }
                s.polling = true;
                let args = match &s.resume {
                    Some((p, sid)) => ("resume_session", json!({"provider": p, "session": sid, "prompt": text, "cwd": s.cwd, "mode": s.mode, "notify": false})),
                    None => (
                        "run_task",
                        json!({"prompt": text, "cwd": s.cwd, "provider": s.provider, "model": s.model, "mode": s.mode, "isolate": if s.isolate { Some(true) } else { None }, "notify": false}),
                    ),
                };
                spawn(async move {
                    let res = c.call(args.0, args.1).await.map_err(err_text);
                    let _ = tx.send(Ev::Started { uid, res });
                });
            }
            Some(task) => {
                s.polling = true;
                spawn(async move {
                    let res = async {
                        let (_, log_next) = read_to_end(&c, &task, "text").await?;
                        let (_, ev_next) = read_to_end(&c, &task, "events").await?;
                        c.call("continue_task", json!({"task_id": task, "prompt": text})).await?;
                        anyhow::Ok((log_next, ev_next))
                    }
                    .await
                    .map_err(err_text);
                    let _ = tx.send(Ev::Continued { uid, res });
                });
            }
        }
    }

    fn cancel_turn(&mut self) {
        let s = self.session();
        let Some(task) = s.task_id.clone().filter(|_| s.active() || s.state == "needs_input") else {
            self.info("nothing is running here");
            return;
        };
        let (c, tx) = (self.client.clone(), self.tx.clone());
        spawn(async move {
            match c.call("cancel", json!({"task_id": task})).await {
                Ok(_) => {
                    let _ = tx.send(Ev::Info("stopped".into()));
                }
                Err(e) => {
                    let _ = tx.send(Ev::Error(err_text(e)));
                }
            }
        });
    }

    /// `/run <prompt>`: another session in this folder, left running in the sidebar.
    fn run_beside(&mut self, prompt: String) {
        let cwd = self.session().cwd.clone();
        let keep = self.selected;
        let uid = self.new_draft(cwd);
        self.selected = uid;
        self.send(prompt);
        self.selected = keep;
        self.info("started in the sidebar");
    }

    // ---------- events from jobs ----------

    fn on_ev(&mut self, ev: Ev) {
        self.dirty = true;
        match ev {
            Ev::Providers(v) => {
                let (ps, routes) = parse_providers(&v);
                // An open list keeps its row: one may have come or gone above it.
                let at = |sel: usize| self.providers.get(sel).and_then(|p| ps.iter().position(|n| n.name == p.name)).unwrap_or(0);
                match &mut self.overlay {
                    Overlay::Provider(v) => {
                        v.sel = at(v.sel);
                        if !ps.get(v.sel).is_some_and(|p| v.lists(p)) {
                            v.sel = ps.iter().position(|p| v.lists(p)).unwrap_or(usize::MAX);
                        }
                    }
                    Overlay::New(n) => n.provider = at(n.provider),
                    _ => {}
                }
                self.providers = ps;
                self.routes = routes;
                if self.default_provider.is_none() {
                    let pick = self.providers.iter().find(|p| p.name == "claude" && p.ready).or_else(|| self.providers.iter().find(|p| p.ready));
                    if let Some(p) = pick {
                        self.default_provider = Some(p.name.clone());
                        self.default_model = p.default_model.clone();
                    }
                    for s in self.sessions.iter_mut().filter(|s| s.state == "draft" && s.provider.is_none() && s.resume.is_none()) {
                        s.provider = self.default_provider.clone();
                        s.model = self.default_model.clone();
                    }
                }
            }
            Ev::Tasks(rows) => {
                for r in rows.iter().filter(|r| r["parent"].is_null()) {
                    let id = r["task_id"].as_str().unwrap_or("").to_string();
                    let state = r["state"].as_str().unwrap_or("").to_string();
                    if let Some(s) = self.by_task(&id) {
                        if !s.polling && s.state != state {
                            s.state = state;
                            s.touch();
                        }
                        continue;
                    }
                    let uid = self.next_uid;
                    self.next_uid += 1;
                    let mut s = Session::draft(uid, String::new());
                    s.task_id = Some(id);
                    s.title = crate::client::one_line(r["prompt"].as_str().unwrap_or(""), 60);
                    s.provider = r["provider"].as_str().map(String::from);
                    s.model = r["model"].as_str().map(String::from);
                    s.state = state;
                    s.created = r["created"].as_str().unwrap_or("").to_string();
                    s.cwd = r["cwd"].as_str().unwrap_or("").to_string();
                    s.loaded = false;
                    self.sessions.push(s);
                }
                // tasks list rows carry no folder: ask each new one once
                let missing: Vec<String> = self.sessions.iter().filter(|s| s.cwd.is_empty()).filter_map(|s| s.task_id.clone()).collect();
                for task in missing {
                    let (c, tx) = (self.client.clone(), self.tx.clone());
                    spawn(async move {
                        if let Ok(v) = c.call("task_status", json!({"task_id": task})).await {
                            let _ = tx.send(Ev::TaskStatus(v));
                        }
                    });
                }
                // newest first, drafts on top
                self.sessions.sort_by(|a, b| (b.state == "draft").cmp(&(a.state == "draft")).then(b.created.cmp(&a.created)));
                if let Some(l) = self.pending_list.take() {
                    self.set_list(l);
                }
            }
            Ev::TaskRows(rows) => {
                if let Overlay::Tasks(t) = &mut self.overlay {
                    t.rows = rows;
                    t.sel = t.sel.min(t.rows.len().saturating_sub(1));
                    if let Some(id) = t.rows.get(t.sel).and_then(|r| r["task_id"].as_str()) {
                        let id = id.to_string();
                        self.load_tail(id);
                    }
                }
            }
            Ev::TaskStatus(r) => {
                if let (Some(id), Some(cwd)) = (r["task_id"].as_str(), r["cwd"].as_str()) {
                    let cwd = cwd.to_string();
                    if let Some(s) = self.by_task(id) {
                        if s.cwd.is_empty() {
                            s.cwd = cwd.clone();
                            s.touch();
                        }
                        if s.caller.is_none() {
                            s.caller = r["caller"].as_str().map(String::from);
                        }
                    }
                    if !self.git.contains_key(&cwd) {
                        self.refresh_git_now(&cwd);
                    }
                }
            }
            Ev::Opened { uid, msgs, live, log_next, ev_next, state, question } => {
                let (c, tx) = (self.client.clone(), self.tx.clone());
                let Some(s) = self.by_uid(uid) else { return };
                s.loading = false;
                s.loaded = true;
                let mut items: Vec<Item> = msgs
                    .into_iter()
                    .filter(|(_, t)| !t.trim().is_empty())
                    .map(|(role, t)| if role == "user" { Item::User(t) } else { Item::Answer(t) })
                    .collect();
                if !live.trim().is_empty() {
                    items.push(Item::Answer(live.trim_start_matches('\n').to_string()));
                }
                s.items = items;
                if s.state != "draft" {
                    s.state = state.clone();
                }
                s.question = question;
                s.touch();
                if matches!(state.as_str(), "queued" | "running" | "needs_input") && !s.polling {
                    s.polling = true;
                    s.turn_started.get_or_insert_with(Instant::now);
                    poll(c, tx, s.task_id.clone().unwrap_or_default(), s.cwd.clone(), log_next, ev_next);
                }
            }
            Ev::Started { uid, res } => {
                let (c, tx) = (self.client.clone(), self.tx.clone());
                // the tasks refresh may have listed this task already
                if let Some(id) = res.as_ref().ok().and_then(|v| v["task_id"].as_str()) {
                    self.sessions.retain(|s| s.uid == uid || s.task_id.as_deref() != Some(id));
                }
                if let Some(id) = res.as_ref().ok().and_then(|v| v["task_id"].as_str()) {
                    self.mine.insert(id.to_string());
                    if let Some(f) = &self.state_file {
                        Remembered { sidebar: self.sidebar, list: self.list, tasks: vec![id.to_string()] }.save(f);
                    }
                }
                let Some(s) = self.by_uid(uid) else { return };
                match res {
                    Ok(v) => {
                        let id = v["task_id"].as_str().unwrap_or("").to_string();
                        s.task_id = Some(id.clone());
                        s.state = v["state"].as_str().unwrap_or("queued").to_string();
                        if let Some(cwd) = v["cwd"].as_str() {
                            s.cwd = cwd.to_string();
                        }
                        s.resume = None;
                        s.touch();
                        poll(c, tx, id, s.cwd.clone(), 0, 0);
                    }
                    Err(e) => {
                        s.state = "draft".into();
                        s.polling = false;
                        s.items.push(Item::Error(e));
                        s.touch();
                    }
                }
            }
            Ev::Continued { uid, res } => {
                let (c, tx) = (self.client.clone(), self.tx.clone());
                let Some(s) = self.by_uid(uid) else { return };
                match res {
                    Ok((log_next, ev_next)) => poll(c, tx, s.task_id.clone().unwrap_or_default(), s.cwd.clone(), log_next, ev_next),
                    Err(e) => {
                        s.polling = false;
                        s.state = "done".into();
                        s.items.push(Item::Error(e));
                        s.touch();
                    }
                }
            }
            Ev::Live { task, text } => {
                if let Some(s) = self.by_task(&task) {
                    s.push_text(&text);
                }
            }
            Ev::Tools { task, steps } => {
                if let Some(s) = self.by_task(&task) {
                    for st in steps {
                        if let Some(id) = &st.id {
                            if !s.tool_ids.insert(id.clone()) {
                                continue;
                            }
                        }
                        s.last_tool = Some(format!("{} {}", st.name, st.arg).trim().to_string());
                        s.items.push(Item::Tool { name: st.name, arg: st.arg });
                    }
                    s.touch();
                }
            }
            Ev::Queue { task, pos } => {
                if let Some(s) = self.by_task(&task) {
                    s.queue_pos = pos;
                }
            }
            Ev::State { task, state } => {
                // the end states come with the result (Ev::Done)
                if matches!(state.as_str(), "queued" | "running" | "needs_input") {
                    if let Some(s) = self.by_task(&task) {
                        s.state = state;
                        s.touch();
                    }
                }
            }
            Ev::Question { task, q } => {
                if let Some(s) = self.by_task(&task) {
                    s.question = Some(q);
                    s.touch();
                }
            }
            Ev::Done { task, result } => {
                let next = {
                    let Some(s) = self.by_task(&task) else { return };
                    s.polling = false;
                    s.question = None;
                    let state = result["state"].as_str().unwrap_or("done").to_string();
                    s.state = state.clone();
                    let answer = crate::client::answer_text(&result);
                    let shown = s.turn_text();
                    if !answer.trim().is_empty() && !shown.contains(answer.trim()) {
                        s.items.push(Item::Answer(answer));
                    }
                    if let Some(e) = result["error"].as_str() {
                        s.items.push(Item::Error(e.to_string()));
                    } else if state == "cancelled" {
                        s.items.push(Item::Note("stopped".into()));
                    }
                    let f = crate::client::footer(&result);
                    s.footer = (!f.is_empty()).then_some(f);
                    s.turn_started = None;
                    s.last_tool = None;
                    s.touch();
                    let uid = s.uid;
                    let cwd = s.cwd.clone();
                    let q = if s.queued.is_empty() || state == "cancelled" { None } else { Some(s.queued.remove(0)) };
                    if let Some(q) = &q {
                        if let Some(i) = s.items.iter().position(|it| *it == Item::Queued(q.clone())) {
                            s.items.remove(i);
                        }
                    }
                    self.refresh_git_now(&cwd);
                    q.map(|q| (uid, q))
                };
                if let Some((uid, q)) = next {
                    let keep = self.selected;
                    self.selected = uid;
                    self.send(q);
                    self.selected = keep;
                }
            }
            Ev::Git(cwd, s) => {
                self.git.insert(cwd, s);
            }
            Ev::GitDetail(cwd, d) => {
                if let Overlay::Git(g) = &mut self.overlay {
                    if g.cwd == cwd {
                        g.detail = Some(d);
                        g.sel = g.sel.min(git_rows(g).saturating_sub(1));
                    }
                }
            }
            Ev::GitDiff(title, text) => {
                if let Overlay::Git(g) = &mut self.overlay {
                    g.diff = Some((title, text.lines().map(String::from).collect(), 0));
                }
            }
            Ev::GitRan(r) => match r {
                Ok(out) => {
                    let msg = out.lines().next().unwrap_or("done").to_string();
                    self.info(msg);
                    self.open_git(true);
                    let cwd = self.session().cwd.clone();
                    self.refresh_git_now(&cwd);
                }
                Err(e) => self.error(e),
            },
            Ev::Models(p, list) => {
                // The model under the cursor stays under it when the list changes.
                let known = self.models.get(&p).cloned().unwrap_or_default();
                let keep = |i: usize| known.get(i).and_then(|m| list.iter().position(|n| n == m)).unwrap_or(0);
                let mut first = false;
                match &mut self.overlay {
                    Overlay::Provider(ProviderView { sel, model, .. }) | Overlay::New(NewView { provider: sel, model, .. })
                        if self.providers.get(*sel).is_some_and(|x| x.name == p) =>
                    {
                        *model = keep(*model);
                        first = known.is_empty();
                    }
                    _ => {}
                }
                self.models.insert(p, list);
                if first {
                    self.align_model();
                }
            }
            Ev::Resumable(cwd, provider, list) => {
                if let Overlay::New(n) = &mut self.overlay {
                    if n.resume_for == (cwd.clone(), provider.clone()) {
                        n.resumable = list;
                        n.resume_sel = 0;
                    }
                }
            }
            Ev::TaskTail(task, lines) => {
                if let Overlay::Tasks(t) = &mut self.overlay {
                    if t.rows.get(t.sel).and_then(|r| r["task_id"].as_str()) == Some(task.as_str()) {
                        t.tail = lines;
                    }
                }
            }
            Ev::Info(m) => self.info(m),
            Ev::Error(e) => self.error(e),
            Ev::Deleted { uid, res } => match res {
                Ok(()) => {
                    let title = self.sessions.iter().find(|s| s.uid == uid).map(|s| s.title.clone()).unwrap_or_default();
                    self.remove_session(uid);
                    self.save_state();
                    self.info(format!("deleted \"{}\"", crate::client::one_line(&title, 40)));
                }
                Err(e) if e.contains("tool not found") => self.error("this Relay service can't delete sessions yet: it can once the new version is installed"),
                Err(e) => self.error(format!("couldn't delete: {e}")),
            },
        }
    }

    fn on_tick(&mut self) {
        if self.last_tasks.elapsed() > Duration::from_secs(3) {
            self.refresh_tasks();
        }
        if self.last_git.elapsed() > Duration::from_secs(6) {
            self.refresh_git();
        }
        if self.sessions.iter().any(|s| s.active()) {
            self.spin = self.spin.wrapping_add(1);
            self.dirty = true;
        }
        if self.status.as_ref().is_some_and(|(_, _, t)| t.elapsed() > Duration::from_secs(5)) {
            self.status = None;
            self.dirty = true;
        }
    }

    // ---------- overlays ----------

    fn open_provider(&mut self) {
        let cur = self.shown_provider(self.session()).0;
        let sel = self.providers.iter().position(|p| p.name == cur).unwrap_or(0);
        self.overlay = Overlay::Provider(ProviderView { sel, model: 0, test: None, apps: None });
        self.load_models_for_sel();
    }

    /// The same list for the model that answers apps, with the providers that can.
    fn open_apps(&mut self) {
        let Some(home) = self.client.home.clone() else { return self.error("only on the PC where Relay runs") };
        let now = match crate::apps::current(&home) {
            Ok(c) => c.into_iter().next().unwrap_or_default(),
            Err(e) => return self.error(err_text(e)),
        };
        let name = now.split(':').next().unwrap_or("");
        let Some(sel) = self.providers.iter().position(|p| p.answers && p.name == name).or_else(|| self.providers.iter().position(|p| p.answers)) else {
            return self.error("no provider here can answer apps");
        };
        self.overlay = Overlay::Provider(ProviderView { sel, model: 0, test: None, apps: Some(now) });
        self.load_models_for_sel();
        self.refresh_models();
    }

    fn set_apps(&mut self, provider: String, model: Option<String>) {
        let (Some(home), Some(model)) = (self.client.home.clone(), model) else { return self.error("its models aren't here yet, nothing was changed") };
        match crate::apps::set(&home, &provider, &model) {
            Ok(()) => self.info(format!("apps are answered by {provider} · {model}")),
            Err(e) => self.error(err_text(e)),
        }
    }

    /// Asks Relay again for the providers and every model, also of CLIs installed meanwhile: the list on screen changes
    /// when they come.
    fn refresh_models(&mut self) {
        let (c, tx) = (self.client.clone(), self.tx.clone());
        spawn(async move {
            let Ok(all) = c.call("models", json!({"refresh": true})).await else { return };
            if let Ok(v) = c.call("providers", json!({})).await {
                let _ = tx.send(Ev::Providers(v));
            }
            for p in all.as_array().into_iter().flatten() {
                let list = p["models"].as_array().into_iter().flatten().filter_map(|m| m["model"].as_str().map(String::from)).collect();
                let _ = tx.send(Ev::Models(p["provider"].as_str().unwrap_or("").into(), list));
            }
        });
    }

    fn load_models_for_sel(&mut self) {
        let name = match &self.overlay {
            Overlay::Provider(v) => self.providers.get(v.sel).map(|p| p.name.clone()),
            Overlay::New(n) => self.providers.get(n.provider).map(|p| p.name.clone()),
            _ => None,
        };
        let Some(name) = name else { return };
        if self.models.contains_key(&name) {
            self.align_model();
            return;
        }
        let (c, tx) = (self.client.clone(), self.tx.clone());
        spawn(async move {
            let v = c.call("models", json!({"provider": name})).await.unwrap_or(Value::Null);
            let list: Vec<String> = v.as_array().and_then(|a| a.first()).and_then(|p| p["models"].as_array()).into_iter().flatten().filter_map(|m| m["model"].as_str().map(String::from)).collect();
            let _ = tx.send(Ev::Models(name, list));
        });
    }

    /// Put the model cursor on the session's model (or the provider's default).
    fn align_model(&mut self) {
        let (cur_p, cur_m) = self.shown_provider(self.session());
        let pick = |p: &Provider, models: &[String]| -> usize {
            let want = if p.name == cur_p { Some(cur_m.clone()) } else { p.default_model.clone() };
            want.and_then(|w| models.iter().position(|m| *m == w)).unwrap_or(0)
        };
        match &mut self.overlay {
            Overlay::Provider(v) => {
                if let Some(p) = self.providers.get(v.sel) {
                    let models = self.models.get(&p.name).map(Vec::as_slice).unwrap_or(&[]);
                    let now = v.apps.as_ref().and_then(|a| models.iter().position(|m| *a == crate::apps::entry(&p.name, m)));
                    v.model = now.unwrap_or_else(|| pick(p, models));
                }
            }
            Overlay::New(n) => {
                if let Some(p) = self.providers.get(n.provider) {
                    n.model = pick(p, self.models.get(&p.name).map(Vec::as_slice).unwrap_or(&[]));
                }
            }
            _ => {}
        }
    }

    fn open_tasks(&mut self) {
        self.overlay = Overlay::Tasks(TasksView { rows: vec![], sel: 0, tail: vec![] });
        let (c, tx) = (self.client.clone(), self.tx.clone());
        spawn(async move {
            if let Ok(v) = c.call("tasks", json!({"limit": 50})).await {
                let _ = tx.send(Ev::TaskRows(v.as_array().cloned().unwrap_or_default()));
            }
        });
    }

    fn load_tail(&self, task: String) {
        let (c, tx) = (self.client.clone(), self.tx.clone());
        spawn(async move {
            if let Ok((all, _)) = read_to_end(&c, &task, "text").await {
                let lines: Vec<String> = clean_live(&all).lines().map(str::trim_end).filter(|l| !l.trim().is_empty()).map(String::from).collect();
                let tail = lines[lines.len().saturating_sub(4)..].to_vec();
                let _ = tx.send(Ev::TaskTail(task, tail));
            }
        });
    }

    fn open_git(&mut self, keep: bool) {
        let cwd = self.session().cwd.clone();
        if !keep || !matches!(self.overlay, Overlay::Git(_)) {
            if !matches!(self.git.get(&cwd), Some(Some(_))) && self.git.contains_key(&cwd) {
                self.info("this folder isn't a git repository");
                return;
            }
            self.overlay = Overlay::Git(GitView { cwd: cwd.clone(), tab: GitTab::Branches, sel: 0, detail: None, diff: None, new_branch: None });
        }
        let tx = self.tx.clone();
        spawn(async move {
            let c2 = cwd.clone();
            if let Ok(d) = tokio::task::spawn_blocking(move || git::detail(std::path::Path::new(&c2))).await {
                let _ = tx.send(Ev::GitDetail(cwd, d));
            }
        });
    }

    fn git_run(&self, args: Vec<String>) {
        let (tx, cwd) = (self.tx.clone(), self.session().cwd.clone());
        spawn(async move {
            let r = tokio::task::spawn_blocking(move || {
                let a: Vec<&str> = args.iter().map(String::as_str).collect();
                git::run(std::path::Path::new(&cwd), &a)
            })
            .await
            .unwrap_or_else(|e| Err(e.to_string()));
            let _ = tx.send(Ev::GitRan(r.map(|o| if o.trim().is_empty() { "done".into() } else { o })));
        });
    }

    fn recent_folders(&self) -> Vec<String> {
        let mut v = vec![self.launch_cwd.clone()];
        for s in &self.sessions {
            if !s.cwd.is_empty() && !v.iter().any(|x| x.eq_ignore_ascii_case(&s.cwd)) {
                v.push(s.cwd.clone());
            }
        }
        v
    }

    fn open_new(&mut self, focus_resume: bool) {
        let folder = self.session().cwd.clone();
        let sugg = folder_suggestions(&folder, &self.recent_folders());
        let pname = self.shown_provider(self.session()).0;
        let provider = self.providers.iter().position(|p| p.name == pname).unwrap_or(0);
        self.overlay = Overlay::New(NewView {
            folder,
            sugg,
            sel: 0,
            focus: if focus_resume { NewFocus::Resume } else { NewFocus::Folder },
            provider,
            model: 0,
            mode: 0,
            resumable: vec![],
            resume_sel: 0,
            resume_for: (String::new(), String::new()),
        });
        for s in self.recent_folders() {
            if !self.git.contains_key(&s) {
                self.refresh_git_now(&s);
            }
        }
        self.load_models_for_sel();
        self.load_resumable();
    }

    /// The folder a new session would use: the highlighted suggestion, else what was typed.
    fn new_folder(n: &NewView) -> String {
        n.sugg.get(n.sel).cloned().unwrap_or_else(|| n.folder.trim().trim_matches('"').to_string())
    }

    fn load_resumable(&mut self) {
        let Overlay::New(n) = &mut self.overlay else { return };
        let Some(p) = self.providers.get(n.provider) else { return };
        let key = (Self::new_folder(n), p.name.clone());
        if n.resume_for == key {
            return;
        }
        n.resume_for = key.clone();
        n.resumable.clear();
        if !p.sessions {
            return;
        }
        let (c, tx) = (self.client.clone(), self.tx.clone());
        spawn(async move {
            let v = c.call("sessions", json!({"provider": key.1, "cwd": key.0, "limit": 6})).await.unwrap_or(Value::Null);
            let _ = tx.send(Ev::Resumable(key.0, key.1, v.as_array().cloned().unwrap_or_default()));
        });
    }

    fn start_new(&mut self, resume: Option<Value>) {
        let Overlay::New(n) = &self.overlay else { return };
        let isolate = n.sel == n.sugg.len() && n.focus == NewFocus::Folder;
        let folder = if isolate { n.sugg.first().cloned().unwrap_or_else(|| n.folder.clone()) } else { Self::new_folder(n) };
        if !std::path::Path::new(&folder).is_dir() {
            self.error(format!("no such folder: {folder}"));
            return;
        }
        let p = self.providers.get(n.provider).cloned();
        let model = p.as_ref().and_then(|p| self.models.get(&p.name)).and_then(|m| m.get(n.model).cloned()).or(p.as_ref().and_then(|p| p.default_model.clone()));
        let mode = (n.mode > 0).then(|| MODES[n.mode].to_string());
        let uid = self.new_draft(folder);
        let resume_key = resume.as_ref().and_then(|r| r["id"].as_str()).map(|id| (p.as_ref().map(|p| p.name.clone()).unwrap_or_default(), id.to_string()));
        if let Some(s) = self.by_uid(uid) {
            s.provider = p.as_ref().map(|p| p.name.clone());
            s.model = model;
            s.mode = mode;
            s.isolate = isolate;
            if let (Some((prov, id)), Some(r)) = (&resume_key, &resume) {
                s.resume = Some((prov.clone(), id.clone()));
                s.title = crate::client::one_line(r["title"].as_str().or(r["first_prompt"].as_str()).unwrap_or("Resumed session"), 60);
                s.loaded = false;
                s.loading = true;
            }
        }
        self.select(uid);
        if let Some((prov, id)) = resume_key {
            self.load_resume_transcript(uid, prov, id);
        }
    }

    // ---------- input ----------

    pub fn menu(&self) -> Vec<&'static Cmd> {
        if !self.input.starts_with('/') || self.input.contains(' ') || !matches!(self.overlay, Overlay::None) {
            return vec![];
        }
        COMMANDS.iter().filter(|c| c.name.starts_with(self.input.as_str())).collect()
    }

    fn run_command(&mut self, line: &str) {
        let (cmd, rest) = line.split_once(' ').unwrap_or((line, ""));
        let rest = rest.trim().to_string();
        self.input.clear();
        self.cursor = 0;
        match cmd {
            "/new" => self.open_new(false),
            "/resume" => self.open_new(true),
            "/provider" | "/model" => {
                self.open_provider();
                self.refresh_models();
            }
            "/apps" => self.open_apps(),
            "/git" => self.open_git(false),
            "/tasks" => self.open_tasks(),
            "/help" => self.overlay = Overlay::Help,
            "/cancel" | "/stop" => self.cancel_turn(),
            "/quit" | "/exit" => self.quit = true,
            "/run" if !rest.is_empty() => self.run_beside(rest),
            "/run" => self.info("/run <prompt>: starts another session in this folder"),
            "/clear" => self.clear(),
            // anything else goes to the session's CLI, where it takes slash commands
            _ if self.slash_ok() => self.pass_slash(line.trim().to_string(), None),
            "/compact" => {
                let (p, _) = self.shown_provider(self.session());
                self.error(format!("{p} doesn't take slash commands"));
            }
            _ => self.error(format!("unknown command {cmd} (/help lists them)")),
        }
    }

    /// The selected session can take a slash command now: it has a task and its provider takes them.
    fn slash_ok(&self) -> bool {
        let s = self.session();
        let (p, _) = self.shown_provider(s);
        s.task_id.is_some() && self.providers.iter().any(|x| x.name == p && x.slash)
    }

    /// Send a slash command to the session's CLI, as a turn of its own.
    fn pass_slash(&mut self, command: String, divider: Option<&str>) {
        if self.session().active() {
            return self.error("wait for this turn to end (or esc esc to stop it)");
        }
        let (c, tx) = (self.client.clone(), self.tx.clone());
        let s = self.session_mut();
        let Some(task) = s.task_id.clone() else { return };
        s.items.push(Item::User(command.clone()));
        if let Some(d) = divider {
            s.items.push(Item::Divider(d.to_string()));
        }
        s.scroll = 0;
        s.turn_started = Some(Instant::now());
        s.last_tool = None;
        s.footer = None;
        s.state = "queued".into();
        s.polling = true;
        s.touch();
        let uid = s.uid;
        spawn(async move {
            let res = async {
                let (_, log_next) = read_to_end(&c, &task, "text").await?;
                let (_, ev_next) = read_to_end(&c, &task, "events").await?;
                c.call("slash", json!({"task_id": task, "command": command})).await?;
                anyhow::Ok((log_next, ev_next))
            }
            .await
            .map_err(err_text);
            let _ = tx.send(Ev::Continued { uid, res });
        });
    }

    /// /clear: the CLI clears its context where it can; elsewhere a fresh
    /// session in the same folder, with the same provider and model.
    fn clear(&mut self) {
        let s = self.session();
        if s.task_id.is_none() {
            return self.info("nothing to clear: this session hasn't started");
        }
        if s.active() {
            return self.error("wait for this turn to end (or esc esc to stop it)");
        }
        if self.slash_ok() {
            return self.pass_slash("/clear".into(), Some("context cleared"));
        }
        let (p, m) = self.shown_provider(s);
        let (cwd, mode) = (s.cwd.clone(), s.mode.clone());
        let uid = self.new_draft(cwd);
        if let Some(d) = self.by_uid(uid) {
            d.provider = Some(p.clone());
            d.model = Some(m).filter(|m| !m.is_empty());
            d.mode = mode;
        }
        self.select(uid);
        self.info(format!("{p} can't clear a session's context: this is a fresh session in the same folder"));
    }

    /// ctrl+d: ask, then delete the session in Relay (for every app).
    fn ask_delete(&mut self) {
        let s = self.session();
        let uid = s.uid;
        if self.confirm_delete == Some(uid) {
            let Some(task) = s.task_id.clone() else { return };
            self.confirm_delete = None;
            let (c, tx) = (self.client.clone(), self.tx.clone());
            spawn(async move {
                let res = c.call("task_delete", json!({"task_id": task})).await.map(|_| ()).map_err(err_text);
                let _ = tx.send(Ev::Deleted { uid, res });
            });
            return;
        }
        if s.active() {
            return self.error("stop it first (esc esc), then ctrl+d");
        }
        if s.task_id.is_none() {
            // a draft: nothing in Relay to delete; an empty one has nothing at all
            if s.items.is_empty() && self.shown().len() <= 1 {
                return self.info("nothing to delete: this session hasn't started (pick one in the sidebar)");
            }
            self.remove_session(uid);
            return self.info("dropped the unsent session");
        }
        self.confirm_delete = Some(uid);
    }

    /// Take a session off the screen and select a neighbour in the same list.
    fn remove_session(&mut self, uid: u64) {
        let shown = self.shown();
        let at = shown.iter().position(|&i| self.sessions[i].uid == uid);
        let next = at.and_then(|k| shown.get(k + 1).or(k.checked_sub(1).and_then(|j| shown.get(j)))).map(|&i| self.sessions[i].uid);
        if let Some(t) = self.sessions.iter().find(|s| s.uid == uid).and_then(|s| s.task_id.clone()) {
            self.mine.remove(&t);
        }
        self.sessions.retain(|s| s.uid != uid);
        if self.sessions.is_empty() || (next.is_none() && self.list == List::Sessions) {
            let d = self.new_draft(self.launch_cwd.clone());
            return self.select(d);
        }
        match next {
            Some(n) => self.select(n),
            None => self.set_list(List::Sessions),
        }
    }

    fn insert(&mut self, s: &str) {
        let at = self.input.char_indices().nth(self.cursor).map(|(i, _)| i).unwrap_or(self.input.len());
        self.input.insert_str(at, s);
        self.cursor += s.chars().count();
        self.menu_sel = 0;
    }

    fn on_key(&mut self, k: KeyEvent) {
        if !matches!(k.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
            return;
        }
        self.dirty = true;
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        // a selection: ctrl+c copies it again, esc clears it, any other key clears it and goes on
        if let Some(sel) = &mut self.sel {
            match (k.code, ctrl) {
                (KeyCode::Char('c'), true) => {
                    sel.copy = true;
                    return;
                }
                (KeyCode::Esc, _) => {
                    self.sel = None;
                    return;
                }
                _ => self.sel = None,
            }
        }
        // a pending delete: ctrl+d again deletes, esc keeps it, any other key drops the question
        if self.confirm_delete.is_some() && !(ctrl && k.code == KeyCode::Char('d')) {
            self.confirm_delete = None;
            if k.code == KeyCode::Esc {
                return;
            }
        }
        // global
        match (k.code, ctrl, alt) {
            (KeyCode::Char('c'), true, _) => {
                if !self.input.is_empty() {
                    self.input.clear();
                    self.cursor = 0;
                } else if !matches!(self.overlay, Overlay::None) {
                    self.overlay = Overlay::None;
                } else if self.ctrl_c.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) {
                    self.quit = true;
                } else {
                    self.ctrl_c = Some(Instant::now());
                    self.info("press ctrl+c again to quit (sessions keep running in Relay)");
                }
                return;
            }
            (KeyCode::Char('n'), true, _) => return self.open_new(false),
            (KeyCode::Char('b'), true, _) => {
                self.sidebar = self.sidebar.next();
                self.save_state();
                return;
            }
            (KeyCode::Char('d'), true, _) => return self.ask_delete(),
            (KeyCode::Char('t'), true, _) => {
                return self.set_list(if self.list == List::Sessions { List::Headless } else { List::Sessions });
            }
            (KeyCode::Char('g'), true, _) => return self.open_git(false),
            (KeyCode::Up, _, true) => return self.move_selection(-1),
            (KeyCode::Down, _, true) => return self.move_selection(1),
            _ => {}
        }
        if !matches!(self.overlay, Overlay::None) {
            return self.on_overlay_key(k);
        }
        let menu = self.menu();
        if !menu.is_empty() {
            match k.code {
                KeyCode::Up => {
                    self.menu_sel = (self.menu_sel + menu.len() - 1) % menu.len();
                    return;
                }
                KeyCode::Down => {
                    self.menu_sel = (self.menu_sel + 1) % menu.len();
                    return;
                }
                KeyCode::Tab => {
                    self.input = format!("{} ", menu[self.menu_sel.min(menu.len() - 1)].name);
                    self.cursor = self.input.chars().count();
                    return;
                }
                KeyCode::Enter => {
                    let name = menu[self.menu_sel.min(menu.len() - 1)].name;
                    if name == "/run" {
                        self.input = "/run ".into();
                        self.cursor = 5;
                    } else {
                        self.run_command(name);
                    }
                    return;
                }
                KeyCode::Esc => {
                    self.input.clear();
                    self.cursor = 0;
                    return;
                }
                _ => {}
            }
        }
        match k.code {
            KeyCode::Enter if k.modifiers.intersects(KeyModifiers::SHIFT | KeyModifiers::ALT) => self.insert("\n"),
            KeyCode::Enter => {
                let line = std::mem::take(&mut self.input);
                self.cursor = 0;
                if line.starts_with('/') {
                    self.run_command(line.trim());
                } else {
                    self.send(line);
                }
            }
            KeyCode::Char('?') if self.input.is_empty() => self.overlay = Overlay::Help,
            KeyCode::Char(ch) if !ctrl => self.insert(&ch.to_string()),
            KeyCode::Char('u') if ctrl => {
                self.input.clear();
                self.cursor = 0;
            }
            KeyCode::Backspace if self.cursor > 0 => {
                let at = self.input.char_indices().nth(self.cursor - 1).map(|(i, _)| i).unwrap_or(0);
                self.input.remove(at);
                self.cursor -= 1;
                self.menu_sel = 0;
            }
            KeyCode::Delete if self.cursor < self.input.chars().count() => {
                let at = self.input.char_indices().nth(self.cursor).map(|(i, _)| i).unwrap_or(0);
                self.input.remove(at);
            }
            KeyCode::Left => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Right => self.cursor = (self.cursor + 1).min(self.input.chars().count()),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.input.chars().count(),
            KeyCode::Up if self.input.is_empty() || self.hist_pos.is_some() => {
                if self.history.is_empty() {
                    return;
                }
                let p = self.hist_pos.map(|p| p.saturating_sub(1)).unwrap_or(self.history.len() - 1);
                self.hist_pos = Some(p);
                self.input = self.history[p].clone();
                self.cursor = self.input.chars().count();
            }
            KeyCode::Down if self.hist_pos.is_some() => {
                let p = self.hist_pos.unwrap() + 1;
                if p >= self.history.len() {
                    self.hist_pos = None;
                    self.input.clear();
                } else {
                    self.hist_pos = Some(p);
                    self.input = self.history[p].clone();
                }
                self.cursor = self.input.chars().count();
            }
            KeyCode::PageUp => {
                let h = self.chat_area.height.max(4) as usize - 2;
                let s = self.session_mut();
                s.scroll += h;
            }
            KeyCode::PageDown => {
                let h = self.chat_area.height.max(4) as usize - 2;
                let s = self.session_mut();
                s.scroll = s.scroll.saturating_sub(h);
            }
            KeyCode::Esc => {
                let s = self.session();
                if s.active() || s.state == "needs_input" {
                    if self.esc.is_some_and(|t| t.elapsed() < Duration::from_millis(1500)) {
                        self.esc = None;
                        self.cancel_turn();
                    } else {
                        self.esc = Some(Instant::now());
                        self.info("press esc again to stop this turn");
                    }
                }
            }
            _ => {}
        }
    }

    fn on_overlay_key(&mut self, k: KeyEvent) {
        let code = k.code;
        let mut close = false;
        let mut after: Option<Box<dyn FnOnce(&mut App)>> = None;
        match &mut self.overlay {
            Overlay::None => {}
            Overlay::Help => close = true,
            Overlay::Provider(v) => {
                let shown: Vec<usize> = (0..self.providers.len()).filter(|i| v.lists(&self.providers[*i])).collect();
                let step = |by: usize| shown.get((shown.iter().position(|i| *i == v.sel).unwrap_or(0) + by) % shown.len().max(1)).copied().unwrap_or(0);
                match code {
                    KeyCode::Esc => close = true,
                    KeyCode::Up => {
                        v.sel = step(shown.len().max(1) - 1);
                        v.test = None;
                        after = Some(Box::new(|a| a.load_models_for_sel()));
                    }
                    KeyCode::Down => {
                        v.sel = step(1);
                        v.test = None;
                        after = Some(Box::new(|a| a.load_models_for_sel()));
                    }
                    KeyCode::Left | KeyCode::Right | KeyCode::Tab => {
                        let count = self.providers.get(v.sel).and_then(|p| self.models.get(&p.name)).map(|m| m.len()).unwrap_or(0).max(1);
                        v.model = if code == KeyCode::Left { (v.model + count - 1) % count } else { (v.model + 1) % count };
                    }
                    KeyCode::Char('t') => {
                        if let Some(p) = self.providers.get(v.sel) {
                            v.test = Some(format!("testing {}…", p.name));
                            let (c, tx, name) = (self.client.clone(), self.tx.clone(), p.name.clone());
                            spawn(async move {
                                let msg = match c.call("provider_test", json!({"provider": name})).await {
                                    Ok(r) if r["pass"] == true => Ev::Info(format!("{name}: test passed")),
                                    Ok(r) => Ev::Error(format!("{name}: test failed: {}", crate::client::one_line(&r["error"].as_str().map(String::from).unwrap_or_else(|| r.to_string()), 120))),
                                    Err(e) => Ev::Error(err_text(e)),
                                };
                                let _ = tx.send(msg);
                            });
                        }
                    }
                    KeyCode::Enter if v.apps.is_some() => {
                        if let Some(p) = self.providers.get(v.sel) {
                            let (name, model) = (p.name.clone(), self.models.get(&p.name).and_then(|m| m.get(v.model).cloned()));
                            after = Some(Box::new(move |a: &mut App| a.set_apps(name, model)));
                            close = true;
                        }
                    }
                    KeyCode::Enter => {
                        if let Some(p) = self.providers.get(v.sel).cloned() {
                            let model = self.models.get(&p.name).and_then(|m| m.get(v.model).cloned()).or(p.default_model.clone());
                            after = Some(Box::new(move |a: &mut App| {
                                let draft = a.session().state == "draft";
                                if draft {
                                    let s = a.session_mut();
                                    s.provider = Some(p.name.clone());
                                    s.model = model.clone();
                                    s.resume = None;
                                    s.touch();
                                    a.info(format!("{} · {}", p.name, model.clone().unwrap_or_default()));
                                } else {
                                    a.info(format!("new sessions use {}; this one stays on its provider", p.name));
                                }
                                a.default_provider = Some(p.name);
                                a.default_model = model;
                            }));
                            close = true;
                        }
                    }
                    _ => {}
                }
            }
            Overlay::Tasks(t) => {
                let n = t.rows.len().max(1);
                match code {
                    KeyCode::Esc => close = true,
                    KeyCode::Up | KeyCode::Down => {
                        t.sel = if code == KeyCode::Up { (t.sel + n - 1) % n } else { (t.sel + 1) % n };
                        t.tail.clear();
                        if let Some(id) = t.rows.get(t.sel).and_then(|r| r["task_id"].as_str()) {
                            let id = id.to_string();
                            after = Some(Box::new(move |a| a.load_tail(id)));
                        }
                    }
                    KeyCode::Enter => {
                        if let Some(r) = t.rows.get(t.sel).cloned() {
                            after = Some(Box::new(move |a| a.open_task_row(&r)));
                        }
                    }
                    KeyCode::Char('c') => {
                        if let Some(id) = t.rows.get(t.sel).and_then(|r| r["task_id"].as_str()) {
                            let (c, tx, id) = (self.client.clone(), self.tx.clone(), id.to_string());
                            spawn(async move {
                                let m = match c.call("cancel", json!({"task_id": id})).await {
                                    Ok(_) => Ev::Info(format!("cancelled {id}")),
                                    Err(e) => Ev::Error(err_text(e)),
                                };
                                let _ = tx.send(m);
                            });
                            after = Some(Box::new(|a| a.open_tasks()));
                        }
                    }
                    _ => {}
                }
            }
            Overlay::Git(g) => {
                if let Some(name) = &mut g.new_branch {
                    match code {
                        KeyCode::Esc => g.new_branch = None,
                        KeyCode::Backspace => {
                            name.pop();
                        }
                        KeyCode::Char(c) if !c.is_whitespace() => name.push(c),
                        KeyCode::Enter if !name.is_empty() => {
                            let n = name.clone();
                            g.new_branch = None;
                            after = Some(Box::new(move |a| a.git_run(vec!["switch".into(), "-c".into(), n])));
                        }
                        _ => {}
                    }
                } else if let Some((_, lines, top)) = &mut g.diff {
                    match code {
                        KeyCode::Esc | KeyCode::Char('q') => g.diff = None,
                        KeyCode::Up => *top = top.saturating_sub(1),
                        KeyCode::Down => *top = (*top + 1).min(lines.len().saturating_sub(1)),
                        KeyCode::PageUp => *top = top.saturating_sub(15),
                        KeyCode::PageDown => *top = (*top + 15).min(lines.len().saturating_sub(1)),
                        _ => {}
                    }
                } else {
                    let rows = git_rows(g).max(1);
                    match code {
                        KeyCode::Esc => close = true,
                        KeyCode::Tab | KeyCode::Right => {
                            g.tab = match g.tab {
                                GitTab::Branches => GitTab::Changes,
                                GitTab::Changes => GitTab::Log,
                                GitTab::Log => GitTab::Worktrees,
                                GitTab::Worktrees => GitTab::Branches,
                            };
                            g.sel = 0;
                        }
                        KeyCode::BackTab | KeyCode::Left => {
                            g.tab = match g.tab {
                                GitTab::Branches => GitTab::Worktrees,
                                GitTab::Changes => GitTab::Branches,
                                GitTab::Log => GitTab::Changes,
                                GitTab::Worktrees => GitTab::Log,
                            };
                            g.sel = 0;
                        }
                        KeyCode::Up => g.sel = (g.sel + rows - 1) % rows,
                        KeyCode::Down => g.sel = (g.sel + 1) % rows,
                        KeyCode::Char('r') => after = Some(Box::new(|a| a.open_git(true))),
                        KeyCode::Char('n') => g.new_branch = Some(String::new()),
                        KeyCode::Enter | KeyCode::Char('d') => match g.tab {
                            GitTab::Branches if code == KeyCode::Enter => {
                                if let Some(b) = g.detail.as_ref().and_then(|d| d.branches.get(g.sel)).cloned() {
                                    after = Some(Box::new(move |a| a.switch_branch(b)));
                                }
                            }
                            GitTab::Changes => {
                                if let Some(ch) = g.detail.as_ref().and_then(|d| d.changes.get(g.sel)).cloned() {
                                    let (tx, cwd) = (self.tx.clone(), g.cwd.clone());
                                    spawn(async move {
                                        let title = ch.path.clone();
                                        if let Ok(d) = tokio::task::spawn_blocking(move || git::diff(std::path::Path::new(&cwd), &ch)).await {
                                            let _ = tx.send(Ev::GitDiff(title, d));
                                        }
                                    });
                                }
                            }
                            GitTab::Worktrees if code == KeyCode::Enter => {
                                if let Some(w) = g.detail.as_ref().and_then(|d| d.worktrees.get(g.sel)).cloned() {
                                    after = Some(Box::new(move |a| {
                                        let uid = a.new_draft(w.path.clone());
                                        a.select(uid);
                                    }));
                                }
                            }
                            _ => {}
                        },
                        _ => {}
                    }
                }
            }
            Overlay::New(n) => {
                let rows = n.sugg.len() + 1;
                match (code, n.focus) {
                    (KeyCode::Esc, _) => close = true,
                    (KeyCode::Tab, f) | (KeyCode::BackTab, f) => {
                        let order = [NewFocus::Folder, NewFocus::Provider, NewFocus::Mode, NewFocus::Resume];
                        let i = order.iter().position(|x| *x == f).unwrap_or(0);
                        n.focus = order[if code == KeyCode::Tab { (i + 1) % 4 } else { (i + 3) % 4 }];
                        after = Some(Box::new(|a| a.load_resumable()));
                    }
                    (KeyCode::Up, NewFocus::Folder) => n.sel = (n.sel + rows - 1) % rows,
                    (KeyCode::Down, NewFocus::Folder) => n.sel = (n.sel + 1) % rows,
                    (KeyCode::Backspace, NewFocus::Folder) => {
                        n.folder.pop();
                        n.sel = 0;
                        after = Some(Box::new(|a| a.refresh_suggestions()));
                    }
                    (KeyCode::Char(c), NewFocus::Folder) => {
                        n.folder.push(c);
                        n.sel = 0;
                        after = Some(Box::new(|a| a.refresh_suggestions()));
                    }
                    (KeyCode::Left | KeyCode::Right, NewFocus::Provider) | (KeyCode::Up | KeyCode::Down, NewFocus::Provider) => {
                        if matches!(code, KeyCode::Up | KeyCode::Down) {
                            let count = self.providers.get(n.provider).and_then(|p| self.models.get(&p.name)).map(|m| m.len()).unwrap_or(0).max(1);
                            n.model = if code == KeyCode::Up { (n.model + count - 1) % count } else { (n.model + 1) % count };
                        } else {
                            let np = self.providers.len().max(1);
                            n.provider = if code == KeyCode::Left { (n.provider + np - 1) % np } else { (n.provider + 1) % np };
                            n.model = 0;
                            after = Some(Box::new(|a| {
                                a.load_models_for_sel();
                                a.load_resumable();
                            }));
                        }
                    }
                    (KeyCode::Left | KeyCode::Right, NewFocus::Mode) => {
                        n.mode = if code == KeyCode::Left { (n.mode + MODES.len() - 1) % MODES.len() } else { (n.mode + 1) % MODES.len() };
                    }
                    (KeyCode::Up, NewFocus::Resume) => n.resume_sel = n.resume_sel.saturating_sub(1),
                    (KeyCode::Down, NewFocus::Resume) => n.resume_sel = (n.resume_sel + 1).min(n.resumable.len().saturating_sub(1)),
                    (KeyCode::Enter, NewFocus::Resume) if !n.resumable.is_empty() => {
                        let r = n.resumable[n.resume_sel].clone();
                        after = Some(Box::new(move |a| a.start_new(Some(r))));
                    }
                    (KeyCode::Enter, _) => after = Some(Box::new(|a| a.start_new(None))),
                    _ => {}
                }
            }
        }
        if close {
            self.overlay = Overlay::None;
        }
        if let Some(f) = after {
            f(self);
        }
    }

    fn refresh_suggestions(&mut self) {
        let recent = self.recent_folders();
        if let Overlay::New(n) = &mut self.overlay {
            n.sugg = folder_suggestions(&n.folder, &recent);
            n.sel = 0;
            for s in n.sugg.clone() {
                if !self.git.contains_key(&s) {
                    self.refresh_git_now(&s);
                }
            }
        }
    }

    fn switch_branch(&mut self, b: git::Branch) {
        if self.session().active() {
            self.error("a turn is running in this folder: switch branches when it's done");
            return;
        }
        if b.current {
            self.info(format!("already on {}", b.name));
            return;
        }
        let name = if b.remote { b.name.split_once('/').map(|(_, n)| n.to_string()).unwrap_or(b.name.clone()) } else { b.name.clone() };
        self.git_run(vec!["switch".into(), name]);
    }

    fn open_task_row(&mut self, r: &Value) {
        let id = r["task_id"].as_str().unwrap_or("").to_string();
        if let Some(uid) = self.sessions.iter().find(|s| s.task_id.as_deref() == Some(id.as_str())).map(|s| s.uid) {
            return self.select(uid);
        }
        let uid = self.next_uid;
        self.next_uid += 1;
        let mut s = Session::draft(uid, r["cwd"].as_str().unwrap_or("").to_string());
        s.task_id = Some(id.clone());
        s.title = crate::client::one_line(r["prompt"].as_str().unwrap_or(&id), 60);
        s.provider = r["provider"].as_str().map(String::from);
        s.model = r["model"].as_str().map(String::from);
        s.state = r["state"].as_str().unwrap_or("").to_string();
        s.created = r["created"].as_str().unwrap_or("").to_string();
        s.loaded = false;
        self.sessions.push(s);
        self.select(uid);
        if self.session().cwd.is_empty() {
            let (c, tx) = (self.client.clone(), self.tx.clone());
            spawn(async move {
                if let Ok(v) = c.call("task_status", json!({"task_id": id})).await {
                    let _ = tx.send(Ev::TaskStatus(v));
                }
            });
        }
    }

    fn on_mouse(&mut self, m: crossterm::event::MouseEvent) {
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.dirty = true;
                let (x, y) = (m.column, m.row);
                // double and triple clicks pick a word or a line
                let count = match self.last_click {
                    Some((t, px, py, n)) if t.elapsed() < Duration::from_millis(450) && px == x && py == y => n % 3 + 1,
                    _ => 1,
                };
                self.last_click = Some((Instant::now(), x, y, count));
                let panel = self.panels.iter().copied().find(|r| x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height);
                if count > 1 {
                    if let Some(r) = panel {
                        self.sel = Some(select::Selection::start(r, x, y, if count == 2 { select::Kind::Word } else { select::Kind::Line }));
                    }
                    return;
                }
                self.sel = panel.map(|r| select::Selection::start(r, x, y, select::Kind::Chars));
                let hit = self.hits.iter().find(|(r, _)| x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height).map(|(_, h)| *h);
                match hit {
                    Some(Hit::Session(uid)) => self.select(uid),
                    Some(Hit::NewSession) => self.open_new(false),
                    Some(Hit::End) => self.session_mut().scroll = 0,
                    Some(Hit::List(l)) => self.set_list(l),
                    None => {}
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if let Some(s) = self.sel.as_mut().filter(|s| s.dragging) {
                    s.drag_to(m.column, m.row);
                    self.dirty = true;
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if let Some(s) = self.sel.as_mut().filter(|s| s.dragging) {
                    s.drag_to(m.column, m.row);
                    s.dragging = false;
                    if s.moved {
                        s.copy = true;
                    } else {
                        self.sel = None;
                    }
                    self.dirty = true;
                }
            }
            MouseEventKind::ScrollUp if matches!(self.overlay, Overlay::None) => {
                self.sel = None;
                self.session_mut().scroll += 3;
                self.dirty = true;
            }
            MouseEventKind::ScrollDown if matches!(self.overlay, Overlay::None) => {
                self.sel = None;
                let s = self.session_mut();
                s.scroll = s.scroll.saturating_sub(3);
                self.dirty = true;
            }
            _ => {}
        }
    }
}

pub fn git_rows(g: &GitView) -> usize {
    let Some(d) = &g.detail else { return 0 };
    match g.tab {
        GitTab::Branches => d.branches.len(),
        GitTab::Changes => d.changes.len(),
        GitTab::Log => d.log.len(),
        GitTab::Worktrees => d.worktrees.len(),
    }
}

/// Drive the screen without a terminal (tests): keys in, job events pumped,
/// the screen rendered as text.
#[doc(hidden)]
pub mod testing {
    use super::*;
    use tokio::sync::mpsc::UnboundedReceiver;

    pub struct Driver {
        pub app: App,
        rx: UnboundedReceiver<Ev>,
    }

    impl Driver {
        pub fn new(client: Arc<Client>, cwd: &str) -> Driver {
            let (tx, rx) = unbounded_channel();
            let mut app = App::new(client.clone(), tx.clone(), cwd.to_string());
            spawn(async move {
                if let Ok(v) = client.call("providers", json!({})).await {
                    let _ = tx.send(Ev::Providers(v));
                }
            });
            app.refresh_tasks();
            app.refresh_git_now(cwd);
            app.copied = Some(vec![]);
            Driver { app, rx }
        }

        pub fn key(&mut self, code: KeyCode, mods: KeyModifiers) {
            self.app.on_key(KeyEvent::new(code, mods));
        }

        pub fn typed(&mut self, text: &str) {
            for ch in text.chars() {
                self.key(KeyCode::Char(ch), KeyModifiers::NONE);
            }
        }

        /// Handle job events until `done` holds (or `secs` pass).
        pub async fn pump_until(&mut self, secs: u64, done: impl Fn(&App) -> bool) -> bool {
            let end = Instant::now() + Duration::from_secs(secs);
            while Instant::now() < end {
                if done(&self.app) {
                    return true;
                }
                if let Ok(Some(ev)) = tokio::time::timeout(Duration::from_millis(100), self.rx.recv()).await {
                    self.app.on_ev(ev);
                }
                self.app.on_tick();
            }
            done(&self.app)
        }

        pub fn render(&mut self, w: u16, h: u16) -> String {
            let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
            t.draw(|f| ui::draw(f, &mut self.app)).unwrap();
            let buf = t.backend().buffer().clone();
            let mut out = String::new();
            for y in 0..h {
                let mut line = String::new();
                for x in 0..w {
                    line.push_str(buf[(x, y)].symbol());
                }
                out.push_str(line.trim_end());
                out.push('\n');
            }
            out
        }

        pub fn mouse(&mut self, kind: MouseEventKind, x: u16, y: u16) {
            self.app.on_mouse(crossterm::event::MouseEvent { kind, column: x, row: y, modifiers: KeyModifiers::NONE });
        }

        /// Where `text` is on the last rendered screen (column, row).
        pub fn find(screen: &str, text: &str) -> Option<(u16, u16)> {
            screen.lines().enumerate().find_map(|(y, l)| l.find(text).map(|i| (unicode_width::UnicodeWidthStr::width(&l[..i]) as u16, y as u16)))
        }

        pub fn click(&mut self, hit: Hit) {
            if let Some((r, _)) = self.app.hits.iter().find(|(_, h)| *h == hit).cloned() {
                self.app.on_mouse(crossterm::event::MouseEvent { kind: MouseEventKind::Down(MouseButton::Left), column: r.x + 1, row: r.y, modifiers: KeyModifiers::NONE });
            }
        }
    }
}

// ---------- run ----------

pub async fn run(paths: &Paths) -> Result<()> {
    use std::io::IsTerminal;
    if !std::io::stdout().is_terminal() {
        anyhow::bail!("`relay` opens a chat screen and needs a terminal (relay --help lists the commands)");
    }
    let client = Arc::new(Client::connect(paths).await?);
    let cwd = std::env::current_dir().map(|d| d.display().to_string()).unwrap_or_default();
    let (tx, mut rx) = unbounded_channel();
    let mut app = App::new(client.clone(), tx.clone(), cwd.clone());
    let file = state_file(paths);
    let remembered = Remembered::load(&file);
    app.sidebar = remembered.sidebar;
    app.mine = remembered.tasks.into_iter().collect();
    app.pending_list = Some(remembered.list);
    app.state_file = Some(file);
    {
        let (c, tx) = (client.clone(), tx.clone());
        spawn(async move {
            if let Ok(v) = c.call("providers", json!({})).await {
                let _ = tx.send(Ev::Providers(v));
            }
        });
    }
    app.refresh_tasks();
    app.refresh_git_now(&cwd);

    let mut terminal = ratatui::init();
    crossterm::execute!(std::io::stdout(), crossterm::event::EnableMouseCapture, crossterm::event::EnableBracketedPaste)?;
    let mut events = EventStream::new();
    let mut tick = tokio::time::interval(Duration::from_millis(120));
    let res: Result<()> = async {
        loop {
            if app.dirty {
                // cleared first: drawing can ask for another frame (a copy's message)
                app.dirty = false;
                terminal.draw(|f| ui::draw(f, &mut app))?;
            }
            tokio::select! {
                e = events.next() => match e {
                    Some(Ok(Event::Key(k))) => app.on_key(k),
                    Some(Ok(Event::Mouse(m))) => app.on_mouse(m),
                    Some(Ok(Event::Paste(p))) => { app.insert(&p.replace("\r\n", "\n")); app.dirty = true; }
                    Some(Ok(Event::Resize(..))) => app.dirty = true,
                    Some(Err(e)) => return Err(e.into()),
                    None => app.quit = true,
                    _ => {}
                },
                Some(ev) = rx.recv() => app.on_ev(ev),
                _ = tick.tick() => app.on_tick(),
            }
            if app.quit {
                return Ok(());
            }
        }
    }
    .await;
    let _ = crossterm::execute!(std::io::stdout(), crossterm::event::DisableMouseCapture, crossterm::event::DisableBracketedPaste);
    ratatui::restore();
    let running = app.sessions.iter().filter(|s| s.active()).count();
    if running > 0 {
        println!("{running} session(s) still running in Relay: `relay` to come back, `relay tasks` to see them");
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_text_drops_markers() {
        assert_eq!(clean_live("\n=== turn 2 ===\nhello\n[stderr] noise\nworld"), "\nhello\nworld");
        assert_eq!(clean_live("partial tok"), "partial tok");
    }

    #[test]
    fn providers_for_screen() {
        let v = json!({"providers": [
            {"name": "claude", "reachable": true, "auth": {"state": "signed_in"}, "default_model": "s", "description": "C", "features": ["sessions"]},
            {"name": "x", "reachable": false, "auth": {"state": "not_applicable"}, "default_model": null, "description": "X", "features": []}
        ], "routes": {"code": {}}});
        let (ps, routes) = parse_providers(&v);
        assert!(ps[0].ready && ps[0].sessions && ps[0].state == "ready");
        assert!(!ps[1].ready && ps[1].state == "unreachable");
        assert_eq!(routes, vec!["code"]);
    }

    #[test]
    fn folder_suggestions_match() {
        let tmp = std::env::temp_dir().join(format!("relay-tui-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(tmp.join("alpha")).unwrap();
        std::fs::create_dir_all(tmp.join("beta")).unwrap();
        let t = tmp.display().to_string();
        let s = folder_suggestions(&format!("{t}\\al"), &[]);
        assert_eq!(s, vec![format!("{t}\\alpha")]);
        let s = folder_suggestions(&t, &["C:\\other".into(), format!("{t}\\beta")]);
        assert_eq!(s[0], t);
        assert!(s.contains(&format!("{t}\\beta")));
        assert!(!s.contains(&"C:\\other".to_string()));
    }

    /// A screen drawn with sample sessions; RELAY_TUI_SNAPSHOT=<file> saves it as text.
    async fn sample_app() -> App {
        let dir = std::env::temp_dir().join(format!("relay-tui-snap-{}", uuid::Uuid::new_v4().simple()));
        let paths = Paths::at(&dir);
        paths.ensure().unwrap();
        std::fs::write(paths.relay_toml(), "port = 0\n").unwrap();
        let rapp = crate::app::App::open(paths).unwrap();
        let (addr, _h) = crate::server::start(rapp.clone(), 0).await.unwrap();
        let key = crate::install::new_key();
        rapp.db.add_key("t", &key, "client", None).unwrap();
        let client = Arc::new(Client::connect_to(&format!("http://{addr}"), &key).await.unwrap());
        let (tx, _rx) = unbounded_channel();
        let mut app = App::new(client, tx, "C:\\Users\\A\\relay".into());
        let (ps, routes) = parse_providers(&json!({"providers": [
            {"name": "claude", "reachable": true, "auth": {"state": "signed_in"}, "default_model": "claude-sonnet-5-5", "description": "Claude Code", "features": ["sessions"]},
            {"name": "opencode", "reachable": true, "auth": {"state": "not_applicable"}, "default_model": "deepseek-free", "description": "OpenCode", "features": []},
            {"name": "ollama-laptop", "reachable": false, "auth": {"state": "not_applicable"}, "default_model": null, "description": "Ollama", "features": []}
        ]}));
        app.providers = ps;
        app.routes = routes;
        app.default_provider = Some("claude".into());
        app.default_model = Some("claude-sonnet-5-5".into());
        app.git.insert("C:\\Users\\A\\relay".into(), Some(git::Summary { branch: "relay-cli".into(), ahead: 3, behind: 0, has_upstream: true, changed: 4 }));
        app.git.insert("C:\\Users\\A\\crew".into(), Some(git::Summary { branch: "main".into(), ..Default::default() }));
        app.git.insert("C:\\Users\\A\\Downloads".into(), None);
        let mk = |uid: u64, title: &str, cwd: &str, state: &str| {
            let mut s = Session::draft(uid, cwd.into());
            s.task_id = Some(format!("t{uid}"));
            s.title = title.into();
            s.state = state.into();
            s.provider = Some("claude".into());
            s.model = Some("claude-sonnet-5-5".into());
            s.created = (chrono::Utc::now() - chrono::Duration::minutes(uid as i64 * 7)).to_rfc3339();
            s
        };
        let mut a = mk(2, "Restart refuses with tasks", "C:\\Users\\A\\relay", "running");
        a.items = vec![
            Item::User("why does relay restart refuse while tasks are running?".into()),
            Item::Tool { name: "Read".into(), arg: "src\\service.rs".into() },
            Item::Tool { name: "Grep".into(), arg: "restart".into() },
            Item::Answer("Restart stops the service process, and every running task lives inside it. Killing it would lose their output, so `restart` checks the task table first:\n```rust\nif running > 0 && !opts.wait { bail!(\"busy\") }\n```\n**--wait** lets them finish first.".into()),
            Item::User("add a --wait-timeout flag".into()),
            Item::Tool { name: "Edit".into(), arg: "src\\main.rs".into() },
        ];
        a.turn_started = Some(Instant::now());
        a.last_tool = Some("Edit src\\main.rs".into());
        let b = mk(3, "Crew widget hot update", "C:\\Users\\A\\crew", "done");
        let mut c = mk(4, "InstrucTwin quiz screen", "C:\\Users\\A\\crew", "needs_input");
        c.question = Some("Allow Bash: npm test?".into());
        let d = mk(5, "Blackboard export", "C:\\Users\\A\\Downloads", "failed");
        app.sessions.extend([a, b, c, d]);
        for i in 0..25u64 {
            let mut o = mk(10 + i, &format!("You are building a widget for Crew {i}"), "C:\\Users\\A\\Downloads", "done");
            o.created = (chrono::Utc::now() - chrono::Duration::hours(20 + i as i64 * 10)).to_rfc3339();
            // the even ones were started here, the odd ones by Crew (headless)
            if i % 2 == 1 {
                o.caller = Some("crew".into());
            }
            app.sessions.push(o);
        }
        app.mine = app.sessions.iter().filter(|s| s.caller.is_none()).filter_map(|s| s.task_id.clone()).collect();
        app
    }

    fn render(app: &mut App, w: u16, h: u16) -> String {
        let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
        t.draw(|f| ui::draw(f, app)).unwrap();
        let buf = t.backend().buffer().clone();
        let mut out = String::new();
        for y in 0..h {
            let mut line = String::new();
            for x in 0..w {
                line.push_str(buf[(x, y)].symbol());
            }
            out.push_str(line.trim_end());
            out.push('\n');
        }
        out
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn screens_render() {
        let mut app = sample_app().await;
        let mut all = String::new();
        let mut shot = |name: &str, app: &mut App| {
            let s = render(app, 140, 34);
            all.push_str(&format!("===== {name} =====\n{s}"));
            s
        };
        let s = shot("start", &mut app);
        assert!(s.contains("Relay") && s.contains("Sessions") && s.contains("Ask anything"), "{s}");
        app.selected = 2;
        let s = shot("chat", &mut app);
        assert!(s.contains("● Read src\\service.rs") && s.contains("Edit src\\main.rs…") && s.contains("relay-cli ↑3 ~4"), "{s}");
        assert!(s.contains("Older") && s.contains("Restart refuses w… 14m"), "compact rows: {s}");
        assert!(!s.contains("no git"), "{s}");
        // a selected old session scrolls into view
        app.selected = 30;
        let s = shot("scrolled", &mut app);
        let row = s.lines().position(|l| l.starts_with("▌✓ You are building"));
        assert!(row.is_some_and(|y| y < 31), "selected row visible: {s}");
        assert!(s.lines().any(|l| l.starts_with("▌  Downloads")), "its folder line: {s}");
        assert!(!s.contains("Crew 1 "), "headless ones are not in this list: {s}");
        // in a git folder every session shows its branch, not just the selected one
        app.selected = 2;
        let s = shot("git lines", &mut app);
        assert!(s.lines().any(|l| l.starts_with("   crew  ⎇ main")), "{s}");

        // the headless list
        app.list = List::Headless;
        app.selected = 11;
        let s = shot("headless", &mut app);
        assert!(s.contains("Headless") && s.contains("[sessions]") && s.contains("by crew"), "{s}");
        assert!(s.contains("headless · started by crew through Relay"), "{s}");
        assert!(!s.contains("Restart refuses"), "{s}");

        // small: chips with initials, S/H on top
        app.sidebar = SidebarSize::Small;
        let s = shot("small headless", &mut app);
        assert!(s.lines().next().unwrap().starts_with(" S H") && s.contains(" YA "), "{s}");
        app.list = List::Sessions;
        app.selected = 2;
        let s = shot("small", &mut app);
        assert!(s.contains(" RR ●") && s.contains(" +  "), "{s}");
        // a click on H shows the headless list, on S the sessions again
        let h = app.hits.iter().find(|(_, h)| *h == Hit::List(List::Headless)).unwrap().0;
        app.on_mouse(crossterm::event::MouseEvent { kind: MouseEventKind::Down(MouseButton::Left), column: h.x, row: h.y, modifiers: KeyModifiers::NONE });
        assert_eq!(app.list, List::Headless);
        assert!(!app.is_mine(app.session()), "a headless session is selected");
        app.on_key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL));
        assert_eq!((app.list, app.selected), (List::Sessions, 2), "ctrl+t goes back to where it was");
        // ctrl+b cycles extended -> small -> hidden -> extended
        app.on_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL));
        assert_eq!(app.sidebar, SidebarSize::Hidden);
        app.on_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL));
        assert_eq!(app.sidebar, SidebarSize::Extended);
        app.selected = 2;
        app.input = "/".into();
        let s = shot("commands", &mut app);
        assert!(s.contains("/provider") && s.contains("/git"), "{s}");
        app.input.clear();
        app.selected = 4;
        let s = shot("needs input", &mut app);
        assert!(s.contains("? Allow Bash: npm test?") && s.contains("y allow"), "{s}");
        app.selected = 2;
        app.overlay = Overlay::Provider(ProviderView { sel: 0, model: 1, test: None, apps: None });
        app.models.insert("claude".into(), vec!["claude-fable-5-2".into(), "claude-sonnet-5-5".into(), "claude-opus-5-5".into()]);
        let s = shot("provider", &mut app);
        assert!(s.contains("Provider and model") && s.contains("● claude-sonnet-5-5"), "{s}");
        // the same list for apps, with only those that can answer them
        let count = app.providers.len();
        assert!(count > 1);
        (0..count).for_each(|i| app.providers[i].answers = i == 0);
        app.overlay = Overlay::Provider(ProviderView { sel: 0, model: 0, test: None, apps: Some("claude:claude-opus-5-5".into()) });
        app.align_model();
        let s = shot("apps", &mut app);
        assert!(s.contains("Model for apps") && s.contains("● claude-opus-5-5"), "{s}");
        assert!(!s.contains(&app.providers[1].description), "{s}");
        app.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert!(matches!(&app.overlay, Overlay::Provider(v) if v.sel == 0), "nothing else to go to");
        let home = Paths::at(std::env::temp_dir().join(format!("relay-tui-apps-{}", uuid::Uuid::new_v4())));
        home.ensure().unwrap();
        std::sync::Arc::get_mut(&mut app.client).unwrap().home = Some(home.clone());
        app.on_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(crate::apps::current(&home).unwrap(), ["claude:claude-sonnet-5-5"]);
        assert!(matches!(app.overlay, Overlay::None));
        let _ = std::fs::remove_dir_all(&home.root);
        app.overlay = Overlay::Git(GitView {
            cwd: "C:\\Users\\A\\relay".into(),
            tab: GitTab::Branches,
            sel: 0,
            detail: Some(git::Detail {
                branches: git::parse_branches("*\trefs/heads/relay-cli\tahead 3\trefs/remotes/origin/relay-cli\t1700000000\tclient: commands\n \trefs/heads/main\t\trefs/remotes/origin/main\t1699990000\tantigravity: stdin\n"),
                changes: git::parse_changes(" M src/main.rs\nA  src/client.rs\n", "210\t3\tsrc/main.rs\n560\t0\tsrc/client.rs\n"),
                log: vec![],
                worktrees: vec![],
            }),
            diff: None,
            new_branch: None,
        });
        let s = shot("git", &mut app);
        assert!(s.contains("Branches") && s.contains("* relay-cli") && s.contains("Changes 2"), "{s}");
        app.overlay = Overlay::New(NewView {
            folder: "C:\\Users\\A\\re".into(),
            sugg: vec!["C:\\Users\\A\\relay".into(), "C:\\Users\\A\\crew".into()],
            sel: 0,
            focus: NewFocus::Folder,
            provider: 0,
            model: 0,
            mode: 0,
            resumable: vec![json!({"id": "s1", "title": "Fix agy model list", "last_activity": chrono::Utc::now().to_rfc3339()})],
            resume_sel: 0,
            resume_for: (String::new(), String::new()),
        });
        let s = shot("new session", &mut app);
        assert!(s.contains("New session") && s.contains("+ new git worktree from relay-cli") && s.contains("Fix agy model list"), "{s}");
        // every screen at awkward sizes: no panics
        let overlays: Vec<fn(&mut App)> = vec![
            |a| a.overlay = Overlay::None,
            |a| a.overlay = Overlay::Help,
            |a| a.overlay = Overlay::Provider(ProviderView { sel: 0, model: 0, test: Some("testing".into()), apps: None }),
            |a| a.overlay = Overlay::Provider(ProviderView { sel: 0, model: 0, test: None, apps: Some(String::new()) }),
            |a| a.overlay = Overlay::Tasks(TasksView { rows: vec![json!({"task_id": "t1", "state": "running", "prompt": "x"})], sel: 0, tail: vec!["a".into()] }),
            |a| a.overlay = Overlay::Git(GitView { cwd: "C:\\x".into(), tab: GitTab::Changes, sel: 0, detail: None, diff: Some(("f".into(), vec!["+a".into()], 0)), new_branch: None }),
            |a| a.overlay = Overlay::Git(GitView { cwd: "C:\\x".into(), tab: GitTab::Log, sel: 0, detail: Some(git::Detail::default()), diff: None, new_branch: Some("b".into()) }),
            |a| a.overlay = Overlay::New(NewView { folder: String::new(), sugg: vec![], sel: 0, focus: NewFocus::Resume, provider: 9, model: 9, mode: 0, resumable: vec![], resume_sel: 0, resume_for: (String::new(), String::new()) }),
        ];
        for (w, h) in [(80, 20), (60, 10), (30, 6), (200, 60), (1, 1)] {
            for set in &overlays {
                set(&mut app);
                for sel in [1u64, 2, 4] {
                    app.selected = sel;
                    render(&mut app, w, h);
                }
            }
        }
        app.selected = 2;
        app.overlay = Overlay::None;
        app.sidebar = SidebarSize::Hidden;
        let s = shot("no sidebar", &mut app);
        assert!(!s.contains("Sessions  "), "{s}");
        if let Ok(p) = std::env::var("RELAY_TUI_SNAPSHOT") {
            std::fs::write(p, all).unwrap();
        }
    }

    #[test]
    fn turn_text_and_streaming() {
        let mut s = Session::draft(1, "C:\\x".into());
        s.items.push(Item::User("q1".into()));
        s.items.push(Item::Answer("old".into()));
        s.items.push(Item::User("q2".into()));
        s.push_text("\nnew ");
        s.push_text("text");
        s.items.push(Item::Tool { name: "Read".into(), arg: "a".into() });
        s.push_text("more");
        assert_eq!(s.turn_text(), "new text\nmore");
    }
}
