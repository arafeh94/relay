//! `relay` with no command: a chat screen in the terminal. Every conversation
//! is a Relay task (so a provider session). The open one is large, up to three
//! others run live beside it, and ← opens the history of all of them. Each
//! works in its own folder, whose git state is shown.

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
    /// `diff`: an edit's lines, ('-' | '+' | ' ', text).
    Tool { name: String, arg: String, diff: Vec<(char, String)> },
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
    /// An answer is on its way to Relay: the question it still reports is the old one.
    pub answering: bool,
    /// When the question on screen came up.
    pub asked: Option<Instant>,
    /// When its last turn ended: a list of tasks asked for before that is out of date.
    pub settled: Option<Instant>,
    /// Another AI was picked: the next message goes to it, with a summary of this chat.
    pub switch: bool,
    /// The first task of a chat that went on with another AI (deleting it deletes them all).
    pub root: Option<String>,
}

impl Session {
    fn draft(uid: u64, cwd: String) -> Session {
        Session {
            uid,
            task_id: None,
            title: NEW.into(),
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
            answering: false,
            asked: None,
            settled: None,
            switch: false,
            root: None,
        }
    }

    pub fn active(&self) -> bool {
        matches!(self.state.as_str(), "queued" | "running")
    }

    /// A question to show, with the moment it came up.
    fn ask(&mut self, q: Option<String>) {
        if q != self.question {
            self.asked = q.is_some().then(Instant::now);
        }
        self.question = q;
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
    /// It has the answer-only mode.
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
    /// The picked change, under the list: (path, diff).
    pub preview: Option<(String, Vec<String>)>,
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

pub struct TasksView {
    pub rows: Vec<Value>,
    pub sel: usize,
    pub tail: Vec<String>,
}

/// ← : every chat, the picked one readable beside the list.
pub struct HistView {
    pub query: String,
    pub sel: Option<u64>,
}

pub enum Overlay {
    None,
    History(HistView),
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

/// The title of a chat before its first message.
pub const NEW: &str = "New chat";

pub const COMMANDS: &[Cmd] = &[
    Cmd { name: "/new", about: "New chat, or continue one" },
    Cmd { name: "/provider", about: "Switch AI or model" },
    Cmd { name: "/git", about: "Branches and changes" },
    Cmd { name: "/tasks", about: "Every task" },
    Cmd { name: "/history", about: "Every chat, same as ←" },
    Cmd { name: "/clear", about: "Forget this chat so far" },
    Cmd { name: "/compact", about: "Shorten what the AI remembers" },
    Cmd { name: "/run", about: "Start another chat beside this one" },
    Cmd { name: "/resume", about: "Continue a chat from a terminal" },
    Cmd { name: "/retry", about: "Send the last message again" },
    Cmd { name: "/cancel", about: "Stop the AI" },
    Cmd { name: "/apps", about: "The model that answers apps" },
    Cmd { name: "/help", about: "Shortcuts" },
    Cmd { name: "/quit", about: "Leave, chats keep running" },
];

pub enum Ev {
    Tasks(Vec<Value>),
    Providers(Value),
    Opened { uid: u64, msgs: Vec<(String, String)>, live: String, log_next: u64, ev_next: u64, state: String, question: Option<String>, error: Option<String> },
    Started { uid: u64, res: Result<Value, String> },
    Continued { uid: u64, res: Result<(u64, u64), String> },
    Live { task: String, text: String },
    Tools { task: String, steps: Vec<md::ToolStep> },
    State { task: String, state: String },
    Queue { task: String, pos: Option<u64> },
    Question { task: String, q: String },
    Answered { uid: u64, res: Result<(), String> },
    Done { task: String, result: Value },
    Git(String, Option<git::Summary>),
    GitDetail(String, git::Detail),
    GitDiff(String, String),
    /// (folder, path, diff) of the picked change.
    GitPreview(String, String, String),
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

/// Ctrl+B shows or hides the chats beside the open one.
#[derive(Debug, Clone, Copy, PartialEq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SidebarSize {
    #[default]
    #[serde(alias = "small")]
    Extended,
    Hidden,
}

impl SidebarSize {
    pub fn next(self) -> SidebarSize {
        match self {
            SidebarSize::Extended => SidebarSize::Hidden,
            SidebarSize::Hidden => SidebarSize::Extended,
        }
    }
}

/// Which chats the history lists: the ones started from this terminal, or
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
    /// Titles of chats that went on with another AI (their own first prompt is Relay's summary).
    #[serde(default)]
    pub titles: HashMap<String, String>,
}

impl Remembered {
    pub fn load(file: &std::path::Path) -> Remembered {
        std::fs::read_to_string(file).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    /// Save, keeping task ids another terminal added meanwhile.
    pub fn save(&self, file: &std::path::Path) {
        let Remembered { mut tasks, mut titles, .. } = Remembered::load(file);
        for t in &self.tasks {
            if !tasks.contains(t) {
                tasks.push(t.clone());
            }
        }
        let skip = tasks.len().saturating_sub(2000);
        let tasks = tasks.split_off(skip);
        titles.extend(self.titles.clone());
        titles.retain(|t, _| tasks.contains(t));
        let out = Remembered { sidebar: self.sidebar, list: self.list, tasks, titles };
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
    /// Where the choices and own tasks are kept (none in tests).
    pub state_file: Option<std::path::PathBuf>,
    /// ctrl+d was pressed on this session: a second one deletes it.
    pub confirm_delete: Option<u64>,
    /// The chat beside the open one that Tab picked.
    pub focus: Option<u64>,
    /// The last frame had room for the chats beside.
    pub side_shown: bool,
    /// Relay's list of tasks came in at least once.
    pub tasks_loaded: bool,
    pub titles: HashMap<String, String>,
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
    /// Panes a selection can live in, from the last frame.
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
    /// Show this list in the history.
    List(List),
    /// Pick this chat in the history.
    Pick(u64),
    /// Answer a chat's question.
    Answer(u64, Reply),
    SwitchAi,
    Retry,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Reply {
    Allow,
    Deny,
    Always,
}

/// How the first message of a handed-over task starts (sessions.rs, handoff).
pub const TAKEN_OVER: &str = "You are taking over a task another agent";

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
                last_state = state.clone();
            }
            // looked up each time: the next question can come before the state is seen to change
            if state == "needs_input" {
                if let Ok(s) = c.call("task_status", json!({"task_id": task})).await {
                    if let Some(q) = crate::client::question_of(&s) {
                        let _ = tx.send(Ev::Question { task: task.clone(), q });
                    }
                }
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

/// An answer from a transcript, its "[tool: Bash]" lines as steps.
fn answer_items(t: &str) -> Vec<Item> {
    let (mut out, mut text) = (vec![], String::new());
    let flush = |text: &mut String, out: &mut Vec<Item>| {
        let t = std::mem::take(text);
        if !t.trim().is_empty() {
            out.push(Item::Answer(t.trim_matches('\n').to_string()));
        }
    };
    for l in t.lines() {
        match l.trim().strip_prefix("[tool: ").and_then(|x| x.strip_suffix(']')) {
            Some(name) => {
                flush(&mut text, &mut out);
                out.push(Item::Tool { name: name.into(), arg: String::new(), diff: vec![] });
            }
            None => {
                text.push_str(l);
                text.push('\n');
            }
        }
    }
    flush(&mut text, &mut out);
    out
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
            confirm_delete: None,
            focus: None,
            side_shown: false,
            tasks_loaded: false,
            titles: HashMap::new(),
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
        // the history opens on the list the chat belongs to
        let list = if self.is_mine(self.session()) { List::Sessions } else { List::Headless };
        if list != self.list {
            self.list = list;
            self.save_state();
        }
        self.overlay = Overlay::None;
        self.focus = None;
        self.dirty = true;
        self.ensure_loaded(uid);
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

    /// Indexes of the chats in the current list.
    pub fn shown(&self) -> Vec<usize> {
        let want = self.list == List::Sessions;
        (0..self.sessions.len()).filter(|&i| self.is_mine(&self.sessions[i]) == want).collect()
    }

    /// The chats beside the open one: those with a question first, then the
    /// working ones, then the latest finished.
    pub fn side(&self) -> Vec<u64> {
        let rank = |s: &Session| match s.state.as_str() {
            "needs_input" => 0,
            "queued" | "running" => 1,
            _ => 2,
        };
        let mut v: Vec<&Session> = self.sessions.iter().filter(|s| s.uid != self.selected && s.task_id.is_some() && self.is_mine(s)).collect();
        v.sort_by_key(|s| rank(s));
        v.iter().take(3).map(|s| s.uid).collect()
    }

    /// Nothing was ever started on this Relay.
    pub fn first_run(&self) -> bool {
        self.tasks_loaded && self.sessions.iter().all(|s| s.task_id.is_none() && s.items.is_empty())
    }

    /// The chat Alt+Y and Alt+N answer: the open one, else the first one beside it.
    pub fn answers_to(&self) -> Option<u64> {
        let asks = |s: &Session| s.state == "needs_input" && s.question.is_some();
        if asks(self.session()) {
            return Some(self.selected);
        }
        let side = if self.side_shown { self.side() } else { vec![] };
        side.into_iter().find(|u| self.sessions.iter().any(|s| s.uid == *u && asks(s)))
    }

    // ---------- history ----------

    /// Indexes of the chats the history lists: this list's, matching the search.
    pub fn hist_list(&self) -> Vec<usize> {
        let q = if let Overlay::History(h) = &self.overlay { h.query.to_lowercase() } else { String::new() };
        let has = |s: &Session| {
            let all = format!("{} {} {} {}", s.title, s.cwd.rsplit(['\\', '/']).next().unwrap_or(""), s.provider.as_deref().unwrap_or(""), s.caller.as_deref().unwrap_or("")).to_lowercase();
            q.split_whitespace().all(|w| all.contains(w))
        };
        self.shown().into_iter().filter(|&i| (self.sessions[i].task_id.is_some() || !self.sessions[i].items.is_empty()) && has(&self.sessions[i])).collect()
    }

    pub fn open_history(&mut self) {
        self.focus = None;
        self.overlay = Overlay::History(HistView { query: String::new(), sel: Some(self.selected) });
        self.hist_fix();
    }

    /// Keep the pick on a listed chat, and load it to read beside the list.
    fn hist_fix(&mut self) {
        let uids: Vec<u64> = self.hist_list().into_iter().map(|i| self.sessions[i].uid).collect();
        let Overlay::History(h) = &mut self.overlay else { return };
        if !h.sel.is_some_and(|u| uids.contains(&u)) {
            h.sel = uids.first().copied();
        }
        if let Some(u) = h.sel {
            self.ensure_loaded(u);
        }
    }

    fn hist_move(&mut self, delta: i64) {
        let uids: Vec<u64> = self.hist_list().into_iter().map(|i| self.sessions[i].uid).collect();
        let Overlay::History(h) = &mut self.overlay else { return };
        if uids.is_empty() {
            return;
        }
        let i = uids.iter().position(|u| Some(*u) == h.sel).unwrap_or(0) as i64;
        h.sel = Some(uids[(i + delta).rem_euclid(uids.len() as i64) as usize]);
        self.hist_fix();
    }

    fn hist_tab(&mut self, list: List) {
        self.list = list;
        self.save_state();
        self.hist_fix();
        self.dirty = true;
    }

    fn save_state(&self) {
        if let Some(f) = &self.state_file {
            Remembered { sidebar: self.sidebar, list: self.list, tasks: self.mine.iter().cloned().collect(), titles: self.titles.clone() }.save(f);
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

    fn ensure_loaded(&mut self, uid: u64) {
        let (c, tx) = (self.client.clone(), self.tx.clone());
        let Some(s) = self.by_uid(uid) else { return };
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
            let error = st["error"].as_str().filter(|_| state == "failed").map(String::from);
            let _ = tx.send(Ev::Opened { uid, msgs, live, log_next, ev_next, state, question, error });
        });
    }

    fn load_resume_transcript(&mut self, uid: u64, provider: String, session: String) {
        let (c, tx) = (self.client.clone(), self.tx.clone());
        spawn(async move {
            let msgs = c.call("transcript", json!({"provider": provider, "session": session, "format": "json"})).await.map(|v| msgs_of(&v)).unwrap_or_default();
            let _ = tx.send(Ev::Opened { uid, msgs, live: String::new(), log_next: 0, ev_next: 0, state: "draft".into(), question: None, error: None });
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
            let uid = s.uid;
            return self.answer(uid, answer);
        }
        if s.active() || s.loading && s.task_id.is_some() {
            s.queued.push(text.clone());
            s.items.push(Item::Queued(text));
            s.touch();
            return;
        }
        let to = s.switch.then(|| s.provider.clone().unwrap_or_default());
        if let Some(p) = &to {
            s.items.push(Item::Divider(format!("{p} goes on from a summary")));
        }
        s.items.push(Item::User(text.clone()));
        s.turn_started = Some(Instant::now());
        s.last_tool = to.as_ref().map(|p| format!("Passing the chat to {p}"));
        s.footer = None;
        s.state = "queued".into();
        s.touch();
        let uid = s.uid;
        match s.task_id.clone() {
            None => {
                if s.title == NEW {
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
            Some(task) if s.switch => {
                s.polling = true;
                let args = json!({"task_id": task, "provider": s.provider, "model": s.model, "prompt": text});
                spawn(async move {
                    let res = c.call("handoff", args).await.map_err(err_text);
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

    /// Answer a chat's question, the open one's or one beside it.
    fn answer(&mut self, uid: u64, answer: String) {
        let (c, tx) = (self.client.clone(), self.tx.clone());
        let Some(s) = self.by_uid(uid).filter(|s| s.state == "needs_input") else { return };
        let Some(task) = s.task_id.clone() else { return };
        let q = s.question.clone().unwrap_or_default();
        s.items.push(match answer.as_str() {
            "allow" => Item::Note(format!("You allowed {q}")),
            "allow_session" => Item::Note(format!("You always allow {q}")),
            "deny" => Item::Note(format!("You denied {q}")),
            t => Item::User(t.to_string()),
        });
        s.ask(None);
        s.answering = true;
        s.state = "running".into();
        s.touch();
        spawn(async move {
            let res = c.call("respond", json!({"task_id": task, "answer": answer})).await.map(|_| ()).map_err(err_text);
            let _ = tx.send(Ev::Answered { uid, res });
        });
    }

    fn reply(&mut self, uid: u64, r: Reply) {
        // a question that came up this moment wasn't read yet: the key was meant for something else
        if self.sessions.iter().any(|s| s.uid == uid && s.asked.is_some_and(|t| t.elapsed() < Duration::from_millis(400))) {
            return;
        }
        let word = match r {
            Reply::Allow => "allow",
            Reply::Deny => "deny",
            Reply::Always => "allow_session",
        };
        self.answer(uid, word.into());
    }

    /// Send the last message again, after a turn that failed or was stopped.
    fn retry(&mut self) {
        let s = self.session();
        if s.active() || s.state == "needs_input" {
            return self.error("the AI is still working");
        }
        match s.items.iter().rev().find_map(|i| if let Item::User(t) = i { Some(t.clone()) } else { None }) {
            Some(t) => self.send(t),
            None => self.info("nothing to send again"),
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

    /// `/run <prompt>`: another chat in this folder, running beside this one.
    fn run_beside(&mut self, prompt: String) {
        let cwd = self.session().cwd.clone();
        let keep = self.selected;
        let uid = self.new_draft(cwd);
        self.selected = uid;
        self.send(prompt);
        self.selected = keep;
        self.info("started beside this chat");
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
                    Overlay::Provider(v) => v.sel = at(v.sel),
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
                self.tasks_loaded = true;
                // a chat that went on with another AI is one chat: its last task stands for it
                let id_of = |r: &Value| r["task_id"].as_str().unwrap_or("").to_string();
                let up: HashMap<String, String> = rows.iter().filter(|r| self.mine.contains(&id_of(r))).filter_map(|r| Some((id_of(r), r["parent"].as_str()?.to_string()))).collect();
                let gone: HashSet<&String> = up.values().collect();
                self.sessions.retain(|s| !s.task_id.as_ref().is_some_and(|t| gone.contains(t)));
                if !self.sessions.iter().any(|s| s.uid == self.selected) {
                    self.selected = self.new_draft(self.launch_cwd.clone());
                }
                for r in rows.iter().filter(|r| (r["parent"].is_null() || up.contains_key(&id_of(r))) && !gone.contains(&id_of(r))) {
                    let id = r["task_id"].as_str().unwrap_or("").to_string();
                    let state = r["state"].as_str().unwrap_or("").to_string();
                    if let Some(s) = self.by_task(&id) {
                        let stale = s.settled.is_some_and(|t| t.elapsed() < Duration::from_secs(5));
                        if !s.polling && s.state != state && !stale {
                            // it went on somewhere else: read it again
                            if matches!(state.as_str(), "queued" | "running" | "needs_input") {
                                s.loaded = false;
                            }
                            s.state = state;
                            s.touch();
                        }
                        continue;
                    }
                    let uid = self.next_uid;
                    self.next_uid += 1;
                    let mut s = Session::draft(uid, String::new());
                    s.title = self.title_of(r);
                    let mut root = up.get(&id);
                    while let Some(p) = root.and_then(|t| up.get(t)) {
                        root = Some(p);
                    }
                    s.root = root.cloned();
                    s.task_id = Some(id);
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
                self.hist_fix();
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
            Ev::Opened { uid, msgs, live, log_next, ev_next, state, question, error } => {
                let (c, tx) = (self.client.clone(), self.tx.clone());
                let Some(s) = self.by_uid(uid) else { return };
                s.loading = false;
                s.loaded = true;
                let mut items: Vec<Item> = msgs
                    .into_iter()
                    .filter(|(_, t)| !t.trim().is_empty() && t.lines().any(|l| !l.trim().is_empty() && l.trim() != "[tool result]"))
                    .flat_map(|(role, t)| match role.as_str() {
                        // the first message of a chat that came from another AI: Relay's summary, then what was asked
                        "user" => match t.starts_with(TAKEN_OVER).then(|| t.rsplit_once("\n\nNext: ")).flatten() {
                            Some((_, next)) => vec![Item::Divider("goes on from a summary".into()), Item::User(next.to_string())],
                            None => vec![Item::User(t)],
                        },
                        _ => answer_items(&t),
                    })
                    .collect();
                if !live.trim().is_empty() {
                    items.push(Item::Answer(live.trim_start_matches('\n').to_string()));
                }
                items.extend(error.map(Item::Error));
                // nothing came back (Relay was away): what is on screen stays
                if !items.is_empty() {
                    s.items = items;
                }
                if s.state != "draft" {
                    s.state = state.clone();
                }
                s.ask(question);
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
                    if let Some(s) = self.sessions.iter().find(|s| s.uid == uid && s.switch) {
                        self.titles.insert(id.to_string(), s.title.clone());
                    }
                    if let Some(f) = &self.state_file {
                        Remembered { sidebar: self.sidebar, list: self.list, tasks: vec![id.to_string()], titles: self.titles.clone() }.save(f);
                    }
                }
                let Some(s) = self.by_uid(uid) else { return };
                match res {
                    Ok(v) => {
                        let id = v["task_id"].as_str().unwrap_or("").to_string();
                        if let Some(old) = s.task_id.replace(id.clone()) {
                            s.root.get_or_insert(old);
                        }
                        s.switch = false;
                        s.last_tool = None;
                        s.state = v["state"].as_str().unwrap_or("queued").to_string();
                        if let Some(cwd) = v["cwd"].as_str() {
                            s.cwd = cwd.to_string();
                        }
                        s.resume = None;
                        s.touch();
                        poll(c, tx, id, s.cwd.clone(), 0, 0);
                    }
                    Err(e) => {
                        s.state = if s.task_id.is_some() { "failed" } else { "draft" }.into();
                        s.last_tool = None;
                        s.turn_started = None;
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
                        s.items.push(Item::Tool { name: st.name, arg: st.arg, diff: st.diff });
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
                        if state == "needs_input" && s.answering {
                            return;
                        }
                        if state != "needs_input" {
                            s.ask(None);
                        }
                        s.state = state;
                        s.touch();
                    }
                }
            }
            Ev::Question { task, q } => {
                if let Some(s) = self.by_task(&task) {
                    if s.answering || s.question.as_ref() == Some(&q) {
                        return;
                    }
                    s.ask(Some(q));
                    s.state = "needs_input".into();
                    s.touch();
                }
            }
            Ev::Answered { uid, res } => {
                if let Some(s) = self.by_uid(uid) {
                    s.answering = false;
                }
                if let Err(e) = res {
                    self.error(e);
                }
            }
            Ev::Done { task, result } => {
                let next = {
                    let Some(s) = self.by_task(&task) else { return };
                    s.polling = false;
                    s.ask(None);
                    s.answering = false;
                    s.settled = Some(Instant::now());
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
                self.load_git_preview();
            }
            Ev::GitDiff(title, text) => {
                if let Overlay::Git(g) = &mut self.overlay {
                    g.diff = Some((title, text.lines().map(String::from).collect(), 0));
                }
            }
            Ev::GitPreview(cwd, path, text) => {
                if let Overlay::Git(g) = &mut self.overlay {
                    if g.cwd == cwd && g.detail.as_ref().and_then(|d| d.changes.get(g.sel)).is_some_and(|c| c.path == path) {
                        g.preview = Some((path, text.lines().map(String::from).collect()));
                    }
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
                Err(e) if e.contains("tool not found") => self.error("this Relay service can't delete chats yet: it can once the new version is installed"),
                Err(e) => self.error(format!("couldn't delete: {e}")),
            },
        }
    }

    fn on_tick(&mut self) {
        if self.last_tasks.elapsed() > Duration::from_secs(3) {
            self.refresh_tasks();
        }
        self.ensure_loaded(self.selected);
        if self.side_shown {
            for u in self.side() {
                self.ensure_loaded(u);
            }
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

    /// The same list for the model that answers apps.
    fn open_apps(&mut self) {
        let Some(home) = self.client.home.clone() else { return self.error("only on the PC where Relay runs") };
        let now = match crate::apps::current(&home) {
            Ok(c) => c.into_iter().next().unwrap_or_default(),
            Err(e) => return self.error(err_text(e)),
        };
        let name = now.split(':').next().unwrap_or("");
        if self.providers.is_empty() {
            return self.error("no provider here yet");
        }
        let sel = self.providers.iter().position(|p| p.name == name).or_else(|| self.providers.iter().position(|p| p.answers)).unwrap_or(0);
        self.overlay = Overlay::Provider(ProviderView { sel, model: 0, test: None, apps: Some(now) });
        self.load_models_for_sel();
        self.refresh_models();
    }

    fn set_apps(&mut self, provider: String, model: Option<String>) {
        let (Some(home), Some(model)) = (self.client.home.clone(), model) else { return self.error("its models aren't here yet, nothing was changed") };
        match crate::apps::set(&home, &provider, &model) {
            Ok(()) => self.info(format!("{provider} {model} answers apps now")),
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
            self.overlay = Overlay::Git(GitView { cwd: cwd.clone(), tab: GitTab::Branches, sel: 0, detail: None, diff: None, preview: None, new_branch: None });
        }
        let tx = self.tx.clone();
        spawn(async move {
            let c2 = cwd.clone();
            if let Ok(d) = tokio::task::spawn_blocking(move || git::detail(std::path::Path::new(&c2))).await {
                let _ = tx.send(Ev::GitDetail(cwd, d));
            }
        });
    }

    /// The diff of the picked change, for under the list.
    fn load_git_preview(&mut self) {
        let Overlay::Git(g) = &mut self.overlay else { return };
        let Some(ch) = g.detail.as_ref().filter(|_| g.tab == GitTab::Changes).and_then(|d| d.changes.get(g.sel)).cloned() else { return };
        if g.preview.as_ref().is_some_and(|(p, _)| *p != ch.path) {
            g.preview = None;
        }
        let (tx, cwd) = (self.tx.clone(), g.cwd.clone());
        spawn(async move {
            let (dir, path) = (cwd.clone(), ch.path.clone());
            if let Ok(d) = tokio::task::spawn_blocking(move || git::diff(std::path::Path::new(&dir), &ch)).await {
                let _ = tx.send(Ev::GitPreview(cwd, path, d));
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
                s.title = crate::client::one_line(r["title"].as_str().or(r["first_prompt"].as_str()).unwrap_or("Continued chat"), 60);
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
            "/history" => self.open_history(),
            "/retry" => self.retry(),
            "/help" => self.overlay = Overlay::Help,
            "/cancel" | "/stop" => self.cancel_turn(),
            "/quit" | "/exit" => self.quit = true,
            "/run" if !rest.is_empty() => self.run_beside(rest),
            "/run" => self.info("/run <prompt>: starts another chat in this folder"),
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
            return self.info("nothing to clear: this chat hasn't started");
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
        self.info(format!("{p} can't forget a chat: this is a new one in the same folder"));
    }

    /// ctrl+d: ask, then delete the chat in Relay (for every app).
    fn ask_delete(&mut self) {
        let uid = match &self.overlay {
            Overlay::History(h) => match h.sel {
                Some(u) => u,
                None => return,
            },
            _ => self.selected,
        };
        let Some(s) = self.sessions.iter().find(|s| s.uid == uid) else { return };
        if self.confirm_delete == Some(uid) {
            let Some(task) = s.root.clone().or(s.task_id.clone()) else { return };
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
                return self.info("nothing to delete: this chat hasn't started");
            }
            self.remove_session(uid);
            return self.info("dropped the unsent chat");
        }
        self.confirm_delete = Some(uid);
    }

    /// Take a chat off the screen; its neighbour in the list takes its place.
    fn remove_session(&mut self, uid: u64) {
        let near = |list: Vec<usize>, a: &App| {
            let k = list.iter().position(|&i| a.sessions[i].uid == uid)?;
            list.get(k + 1).or(k.checked_sub(1).and_then(|j| list.get(j))).map(|&i| a.sessions[i].uid)
        };
        let next = near(self.shown(), self);
        let pick = near(self.hist_list(), self);
        if let Some(t) = self.sessions.iter().find(|s| s.uid == uid).and_then(|s| s.task_id.clone()) {
            self.mine.remove(&t);
        }
        self.sessions.retain(|s| s.uid != uid);
        self.focus = self.focus.filter(|u| *u != uid);
        if self.selected == uid {
            self.selected = match next {
                Some(n) => n,
                None => self.new_draft(self.launch_cwd.clone()),
            };
            self.ensure_loaded(self.selected);
        }
        if let Overlay::History(h) = &mut self.overlay {
            if h.sel == Some(uid) {
                h.sel = pick;
            }
        }
        self.hist_fix();
        self.dirty = true;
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
                    self.info("press ctrl+c again to quit, chats keep running");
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
            (KeyCode::Char(ch @ ('y' | 'n' | 'a')), false, true) => {
                if let Some(uid) = self.answers_to() {
                    match ch {
                        'y' => self.reply(uid, Reply::Allow),
                        'n' => self.reply(uid, Reply::Deny),
                        // only the open chat offers it
                        _ if uid == self.selected => self.reply(uid, Reply::Always),
                        _ => {}
                    }
                }
                return;
            }
            (KeyCode::Char('s'), false, true) => {
                self.open_provider();
                return self.refresh_models();
            }
            (KeyCode::Char('r'), false, true) => return self.retry(),
            (KeyCode::Char('g'), true, _) => return self.open_git(false),
            (KeyCode::Up, _, true) => return self.move_selection(-1),
            (KeyCode::Down, _, true) => return self.move_selection(1),
            _ => {}
        }
        if !matches!(self.overlay, Overlay::None) {
            return self.on_overlay_key(k);
        }
        if self.on_focus_key(k, ctrl) {
            return;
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
            KeyCode::Tab => self.focus = if self.side_shown { self.side().first().copied() } else { None },
            KeyCode::Left if self.input.is_empty() => self.open_history(),
            KeyCode::Left => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Right => self.cursor = (self.cursor + 1).min(self.input.chars().count()),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.input.chars().count(),
            KeyCode::Up | KeyCode::Down if self.input.is_empty() && self.first_run() => self.next_ai(k.code == KeyCode::Down),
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

    /// Keys while Tab has picked a chat beside. False: the key belongs to the prompt.
    fn on_focus_key(&mut self, k: KeyEvent, ctrl: bool) -> bool {
        let Some(uid) = self.focus else { return false };
        let side = self.side();
        let Some(i) = side.iter().position(|u| *u == uid).filter(|_| self.side_shown) else {
            self.focus = None;
            return false;
        };
        let asks = self.sessions.iter().any(|s| s.uid == uid && s.question.is_some());
        match k.code {
            KeyCode::Tab => self.focus = side.get(i + 1).copied(),
            KeyCode::BackTab => self.focus = i.checked_sub(1).map(|j| side[j]),
            KeyCode::Enter => self.select(uid),
            KeyCode::Esc => self.focus = None,
            KeyCode::Char('y') if asks && !ctrl => self.reply(uid, Reply::Allow),
            KeyCode::Char('n') if asks && !ctrl => self.reply(uid, Reply::Deny),
            _ => {
                self.focus = None;
                return false;
            }
        }
        true
    }

    /// The first run: ↑ ↓ pick the AI that answers.
    fn next_ai(&mut self, down: bool) {
        let ready: Vec<Provider> = self.providers.iter().filter(|p| p.ready).cloned().collect();
        if ready.is_empty() {
            return;
        }
        let now = self.shown_provider(self.session()).0;
        let i = ready.iter().position(|p| p.name == now).unwrap_or(0);
        let p = &ready[if down { i + 1 } else { i + ready.len() - 1 } % ready.len()];
        self.default_provider = Some(p.name.clone());
        self.default_model = p.default_model.clone();
        let s = self.session_mut();
        s.provider = Some(p.name.clone());
        s.model = p.default_model.clone();
    }

    /// A task's title: its first prompt, or the title kept for one that came from another AI.
    pub fn title_of(&self, r: &Value) -> String {
        let prompt = r["prompt"].as_str().unwrap_or("");
        match r["task_id"].as_str().and_then(|t| self.titles.get(t)) {
            Some(t) => t.clone(),
            None if prompt.starts_with(TAKEN_OVER) => "Continued chat".into(),
            None => crate::client::one_line(prompt, 60),
        }
    }

    fn on_overlay_key(&mut self, k: KeyEvent) {
        let code = k.code;
        let mut close = false;
        let mut after: Option<Box<dyn FnOnce(&mut App)>> = None;
        match &mut self.overlay {
            Overlay::None => {}
            Overlay::Help => close = true,
            Overlay::History(h) => match code {
                KeyCode::Esc if !h.query.is_empty() => {
                    h.query.clear();
                    after = Some(Box::new(|a| a.hist_fix()));
                }
                KeyCode::Esc => close = true,
                KeyCode::Up => after = Some(Box::new(|a| a.hist_move(-1))),
                KeyCode::Down => after = Some(Box::new(|a| a.hist_move(1))),
                KeyCode::Right | KeyCode::Enter => {
                    if let Some(u) = h.sel {
                        after = Some(Box::new(move |a| a.select(u)));
                    }
                }
                KeyCode::Tab => after = Some(Box::new(|a| a.hist_tab(if a.list == List::Sessions { List::Headless } else { List::Sessions }))),
                KeyCode::Backspace => {
                    h.query.pop();
                    after = Some(Box::new(|a| a.hist_fix()));
                }
                KeyCode::Char(c) if !k.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => {
                    h.query.push(c);
                    after = Some(Box::new(|a| a.hist_fix()));
                }
                _ => {}
            },
            Overlay::Provider(v) => {
                let n = self.providers.len().max(1);
                match code {
                    KeyCode::Esc => close = true,
                    KeyCode::Up => {
                        v.sel = (v.sel + n - 1) % n;
                        v.test = None;
                        after = Some(Box::new(|a| a.load_models_for_sel()));
                    }
                    KeyCode::Down => {
                        v.sel = (v.sel + 1) % n;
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
                                let now = a.shown_provider(a.session());
                                let busy = a.session().active() || a.session().state == "needs_input";
                                let shown = format!("{} {}", p.name, model.clone().unwrap_or_default());
                                if busy {
                                    a.info(format!("new chats use {}, this one is still working", p.name));
                                } else if now != (p.name.clone(), model.clone().unwrap_or_default()) {
                                    let s = a.session_mut();
                                    s.provider = Some(p.name.clone());
                                    s.model = model.clone();
                                    s.resume = None;
                                    // a chat that has started goes over with the next message
                                    s.switch = s.task_id.is_some();
                                    s.touch();
                                    let go = if s.switch { ", your next message goes to it" } else { "" };
                                    a.info(format!("{shown}{go}"));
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
                            after = Some(Box::new(|a| a.load_git_preview()));
                        }
                        KeyCode::BackTab | KeyCode::Left => {
                            g.tab = match g.tab {
                                GitTab::Branches => GitTab::Worktrees,
                                GitTab::Changes => GitTab::Branches,
                                GitTab::Log => GitTab::Changes,
                                GitTab::Worktrees => GitTab::Log,
                            };
                            g.sel = 0;
                            after = Some(Box::new(|a| a.load_git_preview()));
                        }
                        KeyCode::Up | KeyCode::Down => {
                            g.sel = if code == KeyCode::Up { (g.sel + rows - 1) % rows } else { (g.sel + 1) % rows };
                            after = Some(Box::new(|a| a.load_git_preview()));
                        }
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
        s.title = self.title_of(r);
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
                    Some(Hit::List(l)) => self.hist_tab(l),
                    Some(Hit::Pick(u)) => {
                        let again = matches!(&self.overlay, Overlay::History(h) if h.sel == Some(u));
                        if again {
                            return self.select(u);
                        }
                        if let Overlay::History(h) = &mut self.overlay {
                            h.sel = Some(u);
                        }
                        self.hist_fix();
                    }
                    Some(Hit::Answer(u, r)) => self.reply(u, r),
                    Some(Hit::SwitchAi) => {
                        self.open_provider();
                        self.refresh_models();
                    }
                    Some(Hit::Retry) => self.retry(),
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
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let uid = match &self.overlay {
                    Overlay::None => Some(self.selected),
                    Overlay::History(h) => h.sel,
                    _ => None,
                };
                self.sel = None;
                self.dirty = true;
                if let Some(s) = uid.and_then(|u| self.by_uid(u)) {
                    s.scroll = if m.kind == MouseEventKind::ScrollUp { s.scroll + 3 } else { s.scroll.saturating_sub(3) };
                }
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
    app.titles = remembered.titles;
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
        println!("{running} chat(s) still running in Relay: `relay` to come back, `relay tasks` to see them");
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
            Item::Tool { name: "Read".into(), arg: "src\\service.rs".into(), diff: vec![] },
            Item::Tool { name: "Grep".into(), arg: "restart".into(), diff: vec![] },
            Item::Answer("Restart stops the service process, and every running task lives inside it. Killing it would lose their output, so `restart` checks the task table first:\n```rust\nif running > 0 && !opts.wait { bail!(\"busy\") }\n```\n**--wait** lets them finish first.".into()),
            Item::User("add a --wait-timeout flag".into()),
            Item::Tool { name: "Edit".into(), arg: "src\\main.rs".into(), diff: md::edit_diff("if running > 0 && !opts.wait {\n}", "if running > 0 && !opts.wait && !opts.force {\n    wait_for_tasks(opts.wait_timeout)?;\n}") },
            Item::Tool { name: "Bash".into(), arg: "cargo test restart".into(), diff: vec![] },
        ];
        a.turn_started = Some(Instant::now());
        a.last_tool = Some("Bash cargo test restart".into());
        let mut b = mk(3, "Crew widget hot update", "C:\\Users\\A\\crew", "done");
        b.items = vec![Item::User("update it".into()), Item::Answer("Changed two files.\n\nThe widget now updates **in place**.".into())];
        let mut c = mk(4, "InstrucTwin quiz screen", "C:\\Users\\A\\crew", "needs_input");
        c.question = Some("Bash: npm test".into());
        let mut d = mk(5, "Blackboard export", "C:\\Users\\A\\Downloads", "failed");
        d.items = vec![Item::User("export the course".into()), Item::Error("claude reached its usage limit, resets at 16:00".into())];
        let mut e = mk(6, "Stackfall themes", "C:\\Users\\A\\crew", "running");
        e.items = vec![Item::User("draw the themes".into()), Item::Tool { name: "Read".into(), arg: "theme.rs".into(), diff: vec![] }, Item::Answer("Drawing theme 7 of 11".into())];
        app.sessions.extend([a, b, c, d, e]);
        app.sessions.iter_mut().for_each(|s| s.loaded = true);
        app.tasks_loaded = true;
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

    /// The screen as text; with RELAY_TUI_SNAPSHOT=<folder> also in colour, as <name>.json.
    fn shot(app: &mut App, name: &str, w: u16, h: u16) -> String {
        let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
        t.draw(|f| ui::draw(f, app)).unwrap();
        let buf = t.backend().buffer().clone();
        let rows: Vec<Vec<Value>> = (0..h).map(|y| (0..w).map(|x| { let c = &buf[(x, y)]; json!([c.symbol(), c.fg.to_string(), c.bg.to_string(), c.modifier.contains(ratatui::style::Modifier::BOLD)]) }).collect()).collect();
        if let Ok(d) = std::env::var("RELAY_TUI_SNAPSHOT") {
            if !name.is_empty() {
                std::fs::write(format!("{d}/{name}.json"), json!(rows).to_string()).unwrap();
            }
        }
        rows.iter().map(|r| r.iter().map(|c| c[0].as_str().unwrap_or(" ")).collect::<String>().trim_end().to_string() + "\n").collect()
    }

    fn key(app: &mut App, code: KeyCode, mods: KeyModifiers) {
        app.on_key(KeyEvent::new(code, mods));
    }

    const NO: KeyModifiers = KeyModifiers::NONE;

    #[tokio::test(flavor = "multi_thread")]
    async fn screens_render() {
        let mut app = sample_app().await;
        let s = shot(&mut app, "01-start", 120, 36);
        assert!(s.contains("What should we work on today?") && s.contains("Ask anything") && s.contains("relay on relay-cli ↑3 ~4"), "{s}");
        // beside it: the one with a question first, then the working ones
        assert_eq!(app.side(), [4, 2, 6]);
        assert!(s.contains("Can I run this command?") && s.contains("alt+y Allow") && s.contains("Bash cargo test restart"), "{s}");
        assert!(s.contains("Drawing theme 7 of 11") && s.contains("▄▄▄"), "a bar for a counted step: {s}");

        app.selected = 2;
        let s = shot(&mut app, "02-working", 120, 36);
        assert!(s.contains("› why does relay restart refuse") && s.contains("Read 1 file, searched once"), "earlier steps in one line: {s}");
        assert!(s.contains("✓ Edit src\\main.rs  +2  -1") && s.contains("+ if running > 0 && !opts.wait && !opts.force {"), "{s}");
        assert!(s.contains("● Bash cargo test restart") && s.contains("esc esc stop"), "{s}");
        assert_eq!(app.side(), [4, 6, 3]);
        assert!(s.contains("The widget now updates in place.") && !s.contains("Changed two files"), "how a finished one ended: {s}");

        app.selected = 4;
        let s = shot(&mut app, "03-needs-answer", 120, 36);
        assert!(s.contains("Needs your answer") && s.contains("alt+a Always"), "{s}");
        app.selected = 5;
        let s = shot(&mut app, "05-failed", 120, 36);
        assert!(s.contains("claude reached its usage limit") && s.contains("alt+s Switch AI") && s.contains("alt+r Retry"), "{s}");

        // tab goes through the chats beside and back to the prompt; enter opens one large
        app.selected = 2;
        shot(&mut app, "", 120, 36);
        key(&mut app, KeyCode::Tab, NO);
        assert_eq!(app.focus, Some(4));
        let s = shot(&mut app, "06-side-picked", 120, 36);
        assert!(s.contains(" y Allow ") && s.contains("enter open it large"), "{s}");
        for want in [Some(6), Some(3), None] {
            key(&mut app, KeyCode::Tab, NO);
            assert_eq!(app.focus, want);
        }
        key(&mut app, KeyCode::Tab, NO);
        key(&mut app, KeyCode::Char('h'), NO);
        assert_eq!((app.focus, app.input.as_str()), (None, "h"), "other keys are for the prompt");
        app.input.clear();
        app.cursor = 0;
        key(&mut app, KeyCode::Tab, NO);
        key(&mut app, KeyCode::Tab, NO);
        key(&mut app, KeyCode::Enter, NO);
        assert_eq!((app.selected, app.focus), (6, None));

        // alt+y answers the question on screen, not one that came up this very moment
        app.selected = 2;
        shot(&mut app, "", 120, 36);
        assert_eq!(app.answers_to(), Some(4));
        app.by_uid(4).unwrap().asked = Some(Instant::now());
        key(&mut app, KeyCode::Char('y'), KeyModifiers::ALT);
        assert_eq!(app.by_uid(4).unwrap().state, "needs_input");
        app.by_uid(4).unwrap().asked = None;
        key(&mut app, KeyCode::Char('a'), KeyModifiers::ALT);
        assert_eq!(app.by_uid(4).unwrap().state, "needs_input", "always is only for the open chat");
        key(&mut app, KeyCode::Char('y'), KeyModifiers::ALT);
        let c = app.by_uid(4).unwrap();
        assert_eq!((c.state.as_str(), c.answering), ("running", true));
        assert_eq!(c.items.last(), Some(&Item::Note("You allowed Bash: npm test".into())));
        // the old question, reported once more meanwhile, stays away
        app.on_ev(Ev::Question { task: "t4".into(), q: "Bash: npm test".into() });
        assert!(app.by_uid(4).unwrap().question.is_none());
        app.on_ev(Ev::Answered { uid: 4, res: Ok(()) });
        app.on_ev(Ev::Question { task: "t4".into(), q: "Bash: npm run build".into() });
        assert_eq!(app.by_uid(4).unwrap().state, "needs_input");
        app.input.clear();

        // ctrl+b and narrow windows: the open chat alone, the others counted
        key(&mut app, KeyCode::Char('b'), KeyModifiers::CONTROL);
        let s = shot(&mut app, "19-side-hidden", 120, 36);
        assert!(s.contains("? 1 needs you") && s.contains("● 1 working") && !s.contains("Can I run"), "{s}");
        key(&mut app, KeyCode::Char('b'), KeyModifiers::CONTROL);
        let s = shot(&mut app, "20-narrow", 80, 34);
        assert!(s.contains("? 1 needs you") && !s.contains("Can I run"), "{s}");
        key(&mut app, KeyCode::Tab, NO);
        assert_eq!(app.focus, None, "nothing beside to pick");

        app.input = "/".into();
        let s = shot(&mut app, "12-commands", 120, 36);
        assert!(s.contains("/provider") && s.contains("Every chat, same as ←"), "{s}");
        app.input.clear();
        key(&mut app, KeyCode::Char('?'), NO);
        let s = shot(&mut app, "17-shortcuts", 120, 36);
        assert!(s.contains("always allow") && s.contains("ctrl+c twice"), "{s}");
        key(&mut app, KeyCode::Esc, NO);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn left_arrow_opens_the_history() {
        let mut app = sample_app().await;
        app.selected = 2;
        // while typing it moves the cursor
        app.insert("ab");
        key(&mut app, KeyCode::Left, NO);
        assert!(matches!(app.overlay, Overlay::None) && app.cursor == 1);
        app.input.clear();
        app.cursor = 0;
        key(&mut app, KeyCode::Left, NO);
        let sel = |a: &App| if let Overlay::History(h) = &a.overlay { h.sel } else { None };
        assert_eq!(sel(&app), Some(2), "on the open chat");
        let s = shot(&mut app, "07-history", 120, 36);
        assert!(s.contains("Type to search") && s.contains("Mine") && s.contains("relay  Bash cargo test restart"), "{s}");
        assert!(!s.contains("Crew 1 "), "the ones apps started are apart: {s}");
        key(&mut app, KeyCode::Down, NO);
        assert_eq!(sel(&app), Some(3));
        let s = shot(&mut app, "", 120, 36);
        assert!(s.contains("Changed two files."), "readable beside the list: {s}");
        // typing searches titles, folders and AIs
        for c in "crew them".chars() {
            key(&mut app, KeyCode::Char(c), NO);
        }
        assert_eq!(sel(&app), Some(6));
        let s = shot(&mut app, "08-history-search", 120, 36);
        assert!(s.contains("1 found") && !s.contains("Restart refuses"), "{s}");
        key(&mut app, KeyCode::Char('x'), NO);
        assert!(shot(&mut app, "", 120, 36).contains("Nothing found"));
        key(&mut app, KeyCode::Esc, NO);
        assert!(matches!(&app.overlay, Overlay::History(h) if h.query.is_empty()), "esc clears the search first");
        // the ones apps started
        key(&mut app, KeyCode::Tab, NO);
        let s = shot(&mut app, "09-history-apps", 120, 36);
        assert!(s.contains("Started by crew") && s.contains("12 chats"), "{s}");
        key(&mut app, KeyCode::Tab, NO);
        // delete asks here too, about the picked chat
        app.overlay = Overlay::History(HistView { query: String::new(), sel: Some(3) });
        key(&mut app, KeyCode::Char('d'), KeyModifiers::CONTROL);
        let s = shot(&mut app, "11-delete", 120, 36);
        assert!(app.confirm_delete == Some(3) && s.contains("Delete this chat?") && s.contains("esc keep"), "{s}");
        let s = shot(&mut app, "", 70, 30);
        assert!(s.contains("Delete this chat?"), "without room for the preview: {s}");
        key(&mut app, KeyCode::Esc, NO);
        assert!(app.confirm_delete.is_none() && matches!(app.overlay, Overlay::History(_)));
        app.on_ev(Ev::Deleted { uid: 3, res: Ok(()) });
        assert!(sel(&app) == Some(4) && app.selected == 2, "the next one is picked, the open chat stays");
        // → opens the picked one, a long list scrolls to it
        key(&mut app, KeyCode::Up, NO);
        key(&mut app, KeyCode::Up, NO);
        let last = sel(&app).unwrap();
        assert!(shot(&mut app, "", 120, 36).contains("Crew 24"), "round to the last one");
        key(&mut app, KeyCode::Right, NO);
        assert!(app.selected == last && matches!(app.overlay, Overlay::None));
        // nothing yet
        app.sessions.retain(|s| s.task_id.is_none());
        app.selected = 1;
        let s = shot(&mut app, "18-first-run", 120, 36);
        assert!(s.contains("Relay found 2 AIs on this PC") && s.contains("Nothing here yet"), "{s}");
        key(&mut app, KeyCode::Down, NO);
        assert_eq!(app.session().provider.as_deref(), Some("opencode"));
        key(&mut app, KeyCode::Left, NO);
        assert!(shot(&mut app, "10-history-empty", 120, 36).contains("No chats yet"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn tools_render() {
        let mut app = sample_app().await;
        app.selected = 3;
        app.overlay = Overlay::Provider(ProviderView { sel: 1, model: 1, test: None, apps: None });
        app.models.insert("claude".into(), vec!["claude-fable-5-2".into(), "claude-sonnet-5-5".into(), "claude-opus-5-5".into()]);
        app.models.insert("opencode".into(), vec!["deepseek-free".into(), "glm-free".into()]);
        let s = shot(&mut app, "13-switch-ai", 120, 36);
        assert!(s.contains("Switch AI") && s.contains(" glm-free ") && s.contains("It gets a summary of this chat"), "{s}");
        // a chat that has started goes over with the next message
        key(&mut app, KeyCode::Enter, NO);
        assert!(app.session().switch && app.session().model.as_deref() == Some("glm-free"));
        app.session_mut().switch = false;
        // the same list for apps, with what is different for those without the answer-only mode
        (0..app.providers.len()).for_each(|i| app.providers[i].answers = i == 0);
        app.overlay = Overlay::Provider(ProviderView { sel: 0, model: 0, test: None, apps: Some("claude:claude-opus-5-5".into()) });
        app.align_model();
        assert!(matches!(&app.overlay, Overlay::Provider(v) if v.model == 2));
        let s = shot(&mut app, "", 140, 34);
        assert!(s.contains("AI for apps") && s.contains(" claude-opus-5-5 "), "{s}");
        let Overlay::Provider(v) = &mut app.overlay else { unreachable!() };
        v.sel = 1;
        let s = shot(&mut app, "", 200, 34);
        assert!(s.contains(crate::apps::NO_ANSWER), "{s}");
        let Overlay::Provider(v) = &mut app.overlay else { unreachable!() };
        v.sel = 0;
        let home = Paths::at(std::env::temp_dir().join(format!("relay-tui-apps-{}", uuid::Uuid::new_v4())));
        home.ensure().unwrap();
        std::sync::Arc::get_mut(&mut app.client).unwrap().home = Some(home.clone());
        key(&mut app, KeyCode::Left, NO);
        key(&mut app, KeyCode::Enter, NO);
        assert_eq!(crate::apps::current(&home).unwrap(), ["claude:claude-sonnet-5-5"]);
        assert!(matches!(app.overlay, Overlay::None));
        let _ = std::fs::remove_dir_all(&home.root);
        let diff = "diff --git a/src/main.rs b/src/main.rs\n--- a/src/main.rs\n+++ b/src/main.rs\n@@ -188,3 +188,4 @@ fn restart\n fn restart(opts: &Opts) {\n-    if running > 0 {\n+    if running > 0 && !opts.force {\n+        wait_for_tasks()?;\n     }\n";
        let lines: Vec<String> = diff.lines().map(String::from).collect();
        let rows = ui::diff_rows(&lines);
        assert_eq!(rows[1], ('-', Some(189), "    if running > 0 {".into()));
        assert_eq!(rows[3], ('+', Some(190), "        wait_for_tasks()?;".into()));
        assert_eq!(rows[4], (' ', Some(191), "    }".into()));
        let git = |tab: GitTab| {
            Overlay::Git(GitView {
                cwd: "C:\\Users\\A\\relay".into(),
                tab,
                sel: 0,
                detail: Some(git::Detail {
                    branches: git::parse_branches("*\trefs/heads/relay-cli\tahead 3\trefs/remotes/origin/relay-cli\t1700000000\tclient: commands\n \trefs/heads/main\t\trefs/remotes/origin/main\t1699990000\tantigravity: stdin\n"),
                    changes: git::parse_changes(" M src/main.rs\nA  src/client.rs\n", "210\t3\tsrc/main.rs\n560\t0\tsrc/client.rs\n"),
                    log: vec![],
                    worktrees: vec![],
                }),
                diff: None,
                preview: Some(("src\\main.rs".into(), lines.clone())),
                new_branch: None,
            })
        };
        app.overlay = git(GitTab::Changes);
        let s = shot(&mut app, "15-git", 120, 36);
        assert!(s.contains("Changes 2") && s.contains("+210  -3") && s.contains("190 +         wait_for_tasks()?;"), "{s}");
        app.overlay = git(GitTab::Branches);
        let s = shot(&mut app, "15-git-branches", 120, 36);
        assert!(s.contains("● relay-cli") && s.contains("↑3"), "{s}");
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
        let s = shot(&mut app, "14-new-chat", 120, 36);
        assert!(s.contains("+ Own copy of the folder") && s.contains("Fix agy model list") && s.contains(" readonly "), "{s}");
        app.overlay = Overlay::Tasks(TasksView { rows: vec![json!({"task_id": "t2", "state": "running", "prompt": "Restart refuses tasks", "provider": "claude"}), json!({"task_id": "t9", "state": "failed", "prompt": "Node cleanup", "provider": "codex"})], sel: 0, tail: vec!["running 14 tests".into(), "test restart_waits ... ok".into()] });
        let s = shot(&mut app, "16-tasks", 120, 36);
        assert!(s.contains("1 working, 0 need you") && s.contains("Failed") && s.contains("restart_waits"), "{s}");
        // every screen at awkward sizes: no panics
        let overlays: Vec<fn(&mut App)> = vec![
            |a| a.overlay = Overlay::None,
            |a| {
                a.overlay = Overlay::None;
                a.input = "/".into();
            },
            |a| a.overlay = Overlay::Help,
            |a| a.overlay = Overlay::History(HistView { query: String::new(), sel: Some(3) }),
            |a| a.overlay = Overlay::History(HistView { query: "zzz".into(), sel: None }),
            |a| a.overlay = Overlay::Provider(ProviderView { sel: 0, model: 0, test: Some("testing".into()), apps: None }),
            |a| a.overlay = Overlay::Provider(ProviderView { sel: 0, model: 0, test: None, apps: Some(String::new()) }),
            |a| a.overlay = Overlay::Tasks(TasksView { rows: vec![json!({"task_id": "t1", "state": "running", "prompt": "x"})], sel: 0, tail: vec!["a".into()] }),
            |a| a.overlay = Overlay::Git(GitView { cwd: "C:\\x".into(), tab: GitTab::Changes, sel: 0, detail: None, diff: Some(("f".into(), vec!["+a".into()], 0)), preview: None, new_branch: None }),
            |a| a.overlay = Overlay::Git(GitView { cwd: "C:\\x".into(), tab: GitTab::Log, sel: 0, detail: Some(git::Detail::default()), diff: None, preview: None, new_branch: Some("b".into()) }),
            |a| a.overlay = Overlay::New(NewView { folder: String::new(), sugg: vec![], sel: 0, focus: NewFocus::Resume, provider: 9, model: 9, mode: 0, resumable: vec![], resume_sel: 0, resume_for: (String::new(), String::new()) }),
        ];
        for (w, h) in [(120, 12), (100, 5), (92, 9), (80, 20), (60, 10), (30, 6), (200, 60), (9, 40), (3, 3), (1, 1)] {
            for set in &overlays {
                app.input.clear();
                set(&mut app);
                for sel in [1u64, 2, 4, 5] {
                    app.selected = sel;
                    app.confirm_delete = (sel == 4).then_some(4);
                    shot(&mut app, "", w, h);
                }
            }
        }
    }

    /// A chat that went on with another AI is one chat: only its last task is listed, and deleting starts at the first.
    #[tokio::test(flavor = "multi_thread")]
    async fn handed_over_chats_stay_one() {
        let mut app = sample_app().await;
        app.mine.insert("n1".into());
        app.titles.insert("n1".into(), "Crew widget hot update".into());
        let row = |id: &str, parent: Value, prompt: &str| json!({"task_id": id, "state": "done", "provider": "opencode", "prompt": prompt, "parent": parent, "created": chrono::Utc::now().to_rfc3339()});
        app.on_ev(Ev::Tasks(vec![row("n1", json!("t3"), &format!("{TAKEN_OVER} (claude) started")), row("t3", Value::Null, "update it"), row("sub", json!("t2"), "a part of another task")]));
        assert!(!app.sessions.iter().any(|s| matches!(s.task_id.as_deref(), Some("t3" | "sub"))));
        let s = app.sessions.iter().find(|s| s.task_id.as_deref() == Some("n1")).unwrap();
        assert_eq!((s.title.as_str(), s.root.as_deref()), ("Crew widget hot update", Some("t3")));
        let uid = s.uid;
        app.on_ev(Ev::Opened { uid, msgs: vec![("user".into(), format!("{TAKEN_OVER} (claude) started.\n\nSummary: x\n\nNext: and the icon?"))], live: String::new(), log_next: 0, ev_next: 0, state: "done".into(), question: None, error: None });
        assert_eq!(app.by_uid(uid).unwrap().items[1], Item::User("and the icon?".into()));
        // steps in a transcript are steps here too, their raw results are left out
        app.on_ev(Ev::Opened { uid, msgs: vec![("user".into(), "hi".into()), ("assistant".into(), "Looking.\n[tool: Bash]".into()), ("user".into(), "[tool result]".into()), ("assistant".into(), "Done.".into())], live: String::new(), log_next: 0, ev_next: 0, state: "done".into(), question: None, error: None });
        assert_eq!(app.by_uid(uid).unwrap().items, [Item::User("hi".into()), Item::Answer("Looking.".into()), Item::Tool { name: "Bash".into(), arg: String::new(), diff: vec![] }, Item::Answer("Done.".into())]);
        // one that failed earlier says why, with a way on
        app.selected = uid;
        app.on_ev(Ev::Opened { uid, msgs: vec![("user".into(), "hi".into())], live: String::new(), log_next: 0, ev_next: 0, state: "failed".into(), question: None, error: Some("usage limit".into()) });
        let s = shot(&mut app, "", 120, 36);
        assert!(s.contains("usage limit") && s.contains("alt+s Switch AI"), "{s}");
    }

    #[test]
    fn what_is_remembered() {
        let f = std::env::temp_dir().join(format!("relay-tui-{}.json", uuid::Uuid::new_v4().simple()));
        // a file from before: three sizes, no titles
        std::fs::write(&f, r#"{"sidebar": "small", "list": "headless", "tasks": ["a"]}"#).unwrap();
        let r = Remembered::load(&f);
        assert_eq!((r.sidebar, r.tasks.len()), (SidebarSize::Extended, 1));
        Remembered { sidebar: SidebarSize::Hidden, list: List::Sessions, tasks: vec!["b".into()], titles: [("b".to_string(), "T".to_string())].into() }.save(&f);
        let r = Remembered::load(&f);
        assert_eq!((r.sidebar, r.tasks, r.titles["b"].as_str()), (SidebarSize::Hidden, vec!["a".to_string(), "b".into()], "T"));
        let _ = std::fs::remove_file(&f);
    }

    #[test]
    fn counted_steps() {
        assert_eq!(ui::progress("Drawing theme 7 of 11"), Some((7, 11)));
        assert_eq!(ui::progress("(3 of 4) done."), Some((3, 4)));
        assert_eq!(ui::progress("one of 11, 5 of 2, 1 of 1"), None);
    }

    #[test]
    fn turn_text_and_streaming() {
        let mut s = Session::draft(1, "C:\\x".into());
        s.items.push(Item::User("q1".into()));
        s.items.push(Item::Answer("old".into()));
        s.items.push(Item::User("q2".into()));
        s.push_text("\nnew ");
        s.push_text("text");
        s.items.push(Item::Tool { name: "Read".into(), arg: "a".into(), diff: vec![] });
        s.push_text("more");
        assert_eq!(s.turn_text(), "new text\nmore");
    }
}
