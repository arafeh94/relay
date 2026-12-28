//! One provider call: build the argv, spawn, feed the prompt, parse output,
//! and classify the result.

use crate::fieldpath::{self, FieldSpec};
use crate::matcher;
use crate::provider::{PromptMode, Provider};
use crate::spawn::{self, Job};
use crate::template::{self, Vars};
use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;

/// Windows' command line limit is 32767 chars; leave room for the rest.
pub const MAX_ARG_PROMPT: usize = 24_000;

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FailKind {
    Unreachable,
    Auth,
    Limit { reset: Option<DateTime<Utc>> },
    Timeout,
    Error,
    Cancelled,
    Config,
}

impl FailKind {
    pub fn name(&self) -> &'static str {
        match self {
            FailKind::Unreachable => "unreachable",
            FailKind::Auth => "auth",
            FailKind::Limit { .. } => "limit",
            FailKind::Timeout => "timeout",
            FailKind::Error => "error",
            FailKind::Cancelled => "cancelled",
            FailKind::Config => "config",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Failure {
    #[serde(flatten)]
    pub kind: FailKind,
    pub message: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Outcome {
    pub answer: String,
    pub session: Option<String>,
    pub model: Option<String>,
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub context: Option<u64>,
    /// How many times the model was called (Claude Code's assistant messages); None when the CLI doesn't tell.
    pub calls: Option<u64>,
    /// The part of `tokens_in` read from the prompt cache; None when the CLI doesn't tell.
    pub tokens_cached: Option<u64>,
    pub tool_seen: bool,
    pub any_output: bool,
    pub exit_code: Option<i32>,
    pub duration_ms: u64,
    pub failure: Option<Failure>,
    /// Mode "answer": its CLI isn't the version Relay checked, so that has to be checked again.
    #[serde(skip)]
    pub unchecked: bool,
    /// Native structured output (the provider's `[schema] result` field).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structured: Option<Value>,
    #[serde(skip)]
    pub stderr_tail: String,
}

impl Outcome {
    pub fn ok(&self) -> bool {
        self.failure.is_none()
    }
    pub fn fail(kind: FailKind, message: impl Into<String>) -> Outcome {
        Outcome { failure: Some(Failure { kind, message: message.into() }), ..Default::default() }
    }
}

/// Live output: (stream, text) where stream is "text" (answer/stream fields),
/// "event" (a raw JSON line), or "stderr".
pub type LogSink = Arc<dyn Fn(&str, &str) + Send + Sync>;

pub struct RunRequest {
    pub provider: Arc<Provider>,
    pub model: Option<String>,
    pub prompt: String,
    pub cwd: PathBuf,
    /// Args inserted at `{args}` (or appended): mode, resume, needs_input ...
    pub section_args: Vec<String>,
    /// Extra placeholder values (session, task, relay_mcp_config, schema_file ...).
    pub vars: Vec<(String, String)>,
    /// Extra content blocks for a stdin-jsonl user message (images).
    pub extra_blocks: Vec<Value>,
    /// Extra env (resolved secrets are added by the runner).
    pub env: std::collections::BTreeMap<String, String>,
    pub work_dir: PathBuf,
    pub timeout: Duration,
    /// Field spec for native structured output (from `[schema] result`).
    pub structured_spec: Option<String>,
    /// Run under a detached agent host using this folder (tasks), so the run
    /// survives a Relay restart. None = run directly (one-shot calls).
    pub host_dir: Option<PathBuf>,
    /// Extra notes kept with a hosted run (mode, turn) for reattaching.
    pub meta: Value,
}

pub struct RunControl {
    pub cancel: CancellationToken,
    pub steer: Option<mpsc::UnboundedReceiver<String>>,
    /// Whole lines for the CLI's stdin as they are (stdin-jsonl, run directly): what stops one of its agents.
    pub lines: Option<broadcast::Sender<String>>,
    pub log: Option<LogSink>,
    /// Called with the child pid once spawned.
    pub on_pid: Option<Box<dyn FnOnce(u32) + Send>>,
    /// Extra time added to the timeout (time spent waiting in needs_input).
    pub extend: Option<tokio::sync::watch::Receiver<Duration>>,
    /// Called as soon as the session id is first seen (and when it changes),
    /// so it survives a restart of Relay in the middle of a turn.
    pub on_session: Option<Arc<dyn Fn(&str) + Send + Sync>>,
}

/// What a one-shot call has beside its prompt: who listens while it runs, what stops it, and environment of its own.
#[derive(Clone, Default)]
pub struct Live {
    pub log: Option<LogSink>,
    pub cancel: CancellationToken,
    pub on_session: Option<Arc<dyn Fn(&str) + Send + Sync>>,
    pub env: std::collections::BTreeMap<String, String>,
    pub lines: Option<broadcast::Sender<String>>,
    /// More placeholder values, and time it may be quiet beyond its timeout (its agents work meanwhile).
    pub vars: Vec<(String, String)>,
    pub extend: Option<tokio::sync::watch::Receiver<Duration>>,
    /// Who asked.
    pub by: Option<String>,
}

impl Default for RunControl {
    fn default() -> Self {
        RunControl { cancel: CancellationToken::new(), steer: None, lines: None, log: None, on_pid: None, extend: None, on_session: None }
    }
}

/// Resolve the provider's env (cred: secrets) plus extra values.
pub fn provider_env(p: &Provider, vars: &Vars) -> Result<std::collections::BTreeMap<String, String>> {
    let mut env = std::collections::BTreeMap::new();
    for (k, v) in &p.env {
        let v = vars.subst(v)?;
        env.insert(k.clone(), crate::secrets::resolve(&v)?);
    }
    Ok(env)
}

pub fn base_vars(p: &Provider, model: Option<&str>, cwd: &std::path::Path) -> Vars {
    let mut v = Vars::new(&p.path_map);
    v.set("cwd", cwd.to_string_lossy());
    v.set("cwd_name", cwd.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
    v.set_opt("endpoint", p.endpoint.clone());
    v.set_opt("model", model.map(String::from).or_else(|| p.default_model()));
    v
}

/// Build the argv (without resolving the program).
pub fn build_argv(req: &RunRequest, vars: &Vars) -> Result<Vec<String>> {
    let p = &req.provider;
    let mut section = Vec::new();
    if let Some(m) = &p.model {
        if vars.get("model").is_some() && !m.args.is_empty() {
            section.extend(vars.subst_all(&m.args)?);
        }
    }
    section.extend(vars.subst_all(&req.section_args)?);
    let mut argv = Vec::new();
    let mut placed = false;
    let mut prompt_placed = false;
    for item in &p.run {
        if item == "{args}" {
            argv.extend(section.iter().cloned());
            placed = true;
            continue;
        }
        if template::has_placeholder(item, "prompt") {
            prompt_placed = true;
        }
        argv.push(vars.subst(item)?);
    }
    if !placed {
        argv.extend(section);
    }
    if p.prompt == PromptMode::Arg && !prompt_placed {
        argv.push(req.prompt.clone());
    }
    Ok(argv)
}

struct OutState {
    text: Vec<FieldSpec>,
    stream: Vec<FieldSpec>,
    session: Vec<FieldSpec>,
    tin: Vec<FieldSpec>,
    tout: Vec<FieldSpec>,
    context: Vec<FieldSpec>,
    error: Vec<FieldSpec>,
    error_text: Vec<FieldSpec>,
    tool: Vec<FieldSpec>,
    done: Vec<FieldSpec>,
    model: Vec<FieldSpec>,
    answer: Vec<String>,
    streamed: String,
    session_id: Option<String>,
    model_id: Option<String>,
    tokens_in: u64,
    tokens_out: u64,
    ctx: Option<u64>,
    /// Ids of the model's messages: one a call, however many events each comes in.
    messages: std::collections::HashSet<String>,
    cached: Option<u64>,
    is_error: bool,
    err_text: Vec<String>,
    tool_seen: bool,
    text_last: bool,
    structured_spec: Option<FieldSpec>,
    /// A schema'd ask: the content block of Claude Code's StructuredOutput call, whose input is the answer.
    structured_block: Option<i64>,
    /// A schema'd ask's prose before its answer, held back: streamed if it is the JSON answer itself (a provider
    /// that writes it as text), dropped if a StructuredOutput call follows (a lead-in sentence).
    held: String,
    holding: bool,
    structured: Option<Value>,
    agents: crate::agents::Agents,
    commands: crate::commands::Commands,
    /// In mode "answer": the CLI may have no tools, and says so before anything it writes counts.
    only_answers: bool,
    /// It said so, or it is one that was checked for it.
    unarmed: bool,
    /// Then all that it may write.
    events: Vec<FieldSpec>,
    /// What it had or did all the same.
    armed: Option<String>,
    /// The version of the CLI that was checked for this mode, and whether another one ran.
    checked_version: Option<String>,
    unchecked: bool,
}

impl OutState {
    fn new(p: &Provider) -> OutState {
        let o = &p.output;
        OutState {
            text: fieldpath::specs(&o.text.0),
            stream: fieldpath::specs(&o.stream.0),
            session: fieldpath::specs(&o.session.0),
            tin: fieldpath::specs(&o.tokens_in.0),
            tout: fieldpath::specs(&o.tokens_out.0),
            context: fieldpath::specs(&o.context.0),
            error: fieldpath::specs(&o.error.0),
            error_text: fieldpath::specs(&o.error_text.0),
            tool: fieldpath::specs(&o.tool.0),
            done: fieldpath::specs(&o.done.0),
            model: fieldpath::specs(&o.model.0),
            answer: vec![],
            streamed: String::new(),
            session_id: None,
            model_id: None,
            tokens_in: 0,
            tokens_out: 0,
            ctx: None,
            messages: Default::default(),
            cached: None,
            is_error: false,
            err_text: vec![],
            tool_seen: false,
            text_last: o.text_last,
            structured_spec: None,
            structured: None,
            structured_block: None,
            held: String::new(),
            holding: false,
            agents: Default::default(),
            commands: Default::default(),
            only_answers: p.only_answers,
            unarmed: p.only_answers && p.answer.as_ref().is_some_and(|a| !a.events.is_empty()),
            events: p.answer.as_ref().map(|a| fieldpath::specs(&a.events)).unwrap_or_default(),
            armed: None,
            checked_version: p.checked_version.clone(),
            unchecked: false,
        }
    }

    /// What a schema'd ask streams live: the answer's JSON as it is written (Claude Code writes it as the input of
    /// its StructuredOutput tool, which the provider's text stream never carries), not the prose around it.
    fn structured_pieces(&mut self, ev: &Value, prose: Vec<String>) -> Vec<String> {
        let e = ev.get("event").unwrap_or(&Value::Null);
        let index = e.get("index").and_then(Value::as_i64);
        match e.get("type").and_then(Value::as_str) {
            Some("content_block_start") => {
                let b = &e["content_block"];
                if b.get("type").and_then(Value::as_str) == Some("tool_use") && b.get("name").and_then(Value::as_str) == Some("StructuredOutput") {
                    self.structured_block = index;
                    self.held.clear();
                }
            }
            Some("content_block_delta") if index.is_some() && index == self.structured_block => {
                return e["delta"].get("partial_json").and_then(Value::as_str).map(|s| vec![s.to_string()]).unwrap_or_default();
            }
            _ => {}
        }
        if self.structured_block.is_some() || prose.is_empty() {
            return vec![];
        }
        if !self.holding {
            return prose;
        }
        for p in &prose {
            self.held.push_str(p);
        }
        let start = self.held.trim_start();
        if start.starts_with('{') || start.starts_with("```") {
            self.holding = false;
            return vec![std::mem::take(&mut self.held)];
        }
        vec![]
    }

    /// Why a CLI in mode "answer" is stopped at this event. It must say what it has when it starts (Claude Code's `init`),
    /// with no tool and no MCP server in it, before it writes anything; and use no tool. StructuredOutput is how a
    /// schema'd answer is given.
    fn why_armed(&mut self, ev: &Value) -> Option<String> {
        if !self.events.is_empty() {
            // One that doesn't say what it has: the check vouches for that, and it does nothing but answer.
            let did = ev.pointer("/item/type").or_else(|| ev.get("type")).and_then(Value::as_str).unwrap_or("?");
            return (!fieldpath::any_match(&self.events, ev)).then(|| format!("its CLI did something else than answer ({did})"));
        }
        let kind = ev.get("type").and_then(Value::as_str);
        let schema = self.structured_spec.is_some();
        let is_answer = |t: &Value| schema && t.as_str() == Some("StructuredOutput");
        if kind == Some("system") && ev.get("subtype").and_then(Value::as_str) == Some("init") {
            let list = |k: &str| ev.get(k).and_then(Value::as_array);
            let (Some(tools), Some(servers)) = (list("tools"), list("mcp_servers")) else {
                return Some("its CLI doesn't say which tools and MCP servers it has".into());
            };
            if let Some(t) = tools.iter().find(|t| !is_answer(t)) {
                return Some(format!("its CLI started with the tool {t}"));
            }
            if let Some(s) = servers.first() {
                return Some(format!("its CLI started with the MCP server {}", s.get("name").unwrap_or(s)));
            }
            if let (Some(was), Some(now)) = (&self.checked_version, ev.get("claude_code_version").and_then(Value::as_str)) {
                if was != now {
                    self.unchecked = true;
                    return Some(format!("its CLI is version {now} and Relay had checked {was}: ask again, and it is checked first"));
                }
            }
            self.unarmed = true;
            return None;
        }
        let blocks = ev.pointer("/message/content").and_then(Value::as_array).into_iter().flatten();
        let used = blocks.filter(|b| b.get("type").and_then(Value::as_str).is_some_and(|t| t.ends_with("tool_use"))).find(|b| !is_answer(&b["name"]));
        if let Some(b) = used {
            return Some(format!("its CLI used a tool ({})", b["name"].as_str().unwrap_or("?")));
        }
        if let Some(s) = steps(ev).first() {
            return Some(format!("its CLI used a tool ({})", plain_step(s)));
        }
        let wrote = matches!(kind, Some("assistant" | "stream_event")) || !fieldpath::strings(&self.text, ev).is_empty() || !fieldpath::strings(&self.stream, ev).is_empty();
        (!self.unarmed && wrote && !fieldpath::any_match(&self.error, ev)).then(|| "its CLI answered without saying first which tools it has".into())
    }

    /// Process one JSON event; returns (live text pieces, done?).
    fn on_event(&mut self, ev: &Value) -> (Vec<String>, bool) {
        if self.only_answers && self.armed.is_none() {
            self.armed = self.why_armed(ev);
            if self.armed.is_some() {
                return (vec![], true);
            }
        }
        let own = ev.get("parent_tool_use_id").is_none_or(Value::is_null); // not an agent's
        let mut pieces = if own { fieldpath::strings(&self.stream, ev) } else { vec![] };
        for s in &pieces {
            self.streamed.push_str(s);
        }
        if self.structured_spec.is_some() {
            pieces = self.structured_pieces(ev, pieces);
        }
        self.answer.extend(fieldpath::strings(&self.text, ev));
        if let Some(s) = fieldpath::strings(&self.session, ev).into_iter().next() {
            self.session_id = Some(s);
        }
        if let Some(m) = fieldpath::strings(&self.model, ev).into_iter().next() {
            self.model_id = Some(m);
        }
        if let Some(n) = fieldpath::sum(&self.tin, ev) {
            self.tokens_in += n;
        }
        if let Some(n) = fieldpath::sum(&self.tout, ev) {
            self.tokens_out += n;
        }
        if let Some(n) = fieldpath::sum(&self.context, ev).filter(|_| own) {
            self.ctx = Some(n);
        }
        match ev.get("type").and_then(Value::as_str) {
            Some("assistant") => {
                if let Some(id) = ev.pointer("/message/id").and_then(Value::as_str) {
                    self.messages.insert(id.to_string());
                }
            }
            Some("result") => {
                if let Some(n) = ev.pointer("/usage/cache_read_input_tokens").and_then(Value::as_u64) {
                    self.cached = Some(self.cached.unwrap_or(0) + n);
                }
            }
            _ => {}
        }
        if fieldpath::any_match(&self.error, ev) {
            self.is_error = true;
            self.err_text.extend(fieldpath::strings(&self.error_text, ev));
        }
        if fieldpath::any_match(&self.tool, ev) {
            self.tool_seen = true;
        }
        if let Some(sp) = &self.structured_spec {
            if let Some(v) = sp.extract(ev).into_iter().next() {
                self.structured = Some(v.clone());
            }
        }
        (pieces, fieldpath::any_match(&self.done, ev))
    }

    fn final_answer(&self) -> String {
        if self.text_last && !self.answer.is_empty() {
            self.answer.last().unwrap().trim().to_string()
        } else if !self.answer.is_empty() {
            self.answer.join("\n\n").trim().to_string()
        } else {
            self.streamed.trim().to_string()
        }
    }
}

/// What the agent is doing, one step per tool call it starts, for a client
/// to show while it works ("Reading src/app.rs", "Running cargo test"):
/// Claude Code's tool_use blocks and Codex's commands. The structured answer
/// (StructuredOutput) and the to-do list are not steps. A command comes whole,
/// with all its lines: the client cuts it to fit.
pub fn steps(ev: &Value) -> Vec<String> {
    let mut out = Vec::new();
    match ev.get("type").and_then(Value::as_str) {
        Some("assistant") => {
            let content = ev.pointer("/message/content").and_then(Value::as_array);
            for b in content.into_iter().flatten() {
                if b.get("type").and_then(Value::as_str) == Some("tool_use") {
                    let name = b.get("name").and_then(Value::as_str).unwrap_or("");
                    if let Some(s) = step_line(name, b.get("input").unwrap_or(&Value::Null)) {
                        out.push(s);
                    }
                }
            }
        }
        Some("item.started") => {
            let item = ev.get("item").unwrap_or(&Value::Null);
            match item.get("type").and_then(Value::as_str) {
                Some("command_execution") => {
                    if let Some(c) = item.get("command").and_then(Value::as_str) {
                        out.push(format!("Running {}", whole(c)));
                    }
                }
                Some("file_change") => out.push("Editing files".into()),
                Some("mcp_tool_call") => {
                    let tool = item.get("tool").and_then(Value::as_str).unwrap_or("a tool");
                    out.push(format!("Using {tool}"));
                }
                _ => {}
            }
        }
        _ => {}
    }
    out
}

/// What the model says before it goes on working ("Checking how the login route is set up"): the text of a message
/// that isn't its last word. Not an agent's.
fn said(ev: &Value) -> Option<String> {
    if ev.get("type").and_then(Value::as_str) != Some("assistant") || !ev.get("parent_tool_use_id").is_none_or(Value::is_null) {
        return None;
    }
    let text = ev.pointer("/message/content")?.as_array()?.iter().filter_map(|b| b.get("text").and_then(Value::as_str)).collect::<String>();
    Some(text.trim().to_string()).filter(|t| !t.is_empty())
}

/// Between what a step is for and what it runs ("Check the Dockerfile\u{1f}Running git log -1 -- Dockerfile"). Only a
/// client that asked for `events` gets the first part.
pub const WHY: char = '\u{1f}';

/// A step without what it's for: "Running git log -1 -- Dockerfile".
pub fn plain_step(step: &str) -> &str {
    step.split_once(WHY).map_or(step, |(_, what)| what)
}

/// One tool call in short: a verb, then what it acts on.
pub fn step_line(name: &str, input: &Value) -> Option<String> {
    let s = |k: &str| input.get(k).and_then(Value::as_str).map(str::trim).filter(|v| !v.is_empty());
    let path = |k: &str| s(k).map(short_path);
    let line = match name {
        "StructuredOutput" | "SubagentHandback" | "TodoWrite" | "ExitPlanMode" => return None,
        "Read" | "NotebookRead" => format!("Reading {}", path("file_path").or_else(|| path("notebook_path"))?),
        "Edit" | "MultiEdit" | "NotebookEdit" => format!("Editing {}", path("file_path").or_else(|| path("notebook_path"))?),
        "Write" => format!("Writing {}", path("file_path")?),
        // What the command is for, in the model's own words, goes first ("Check the Dockerfile"): see `plain_step`.
        "Bash" | "PowerShell" => match s("description") {
            Some(d) => format!("{}{WHY}Running {}", short(d, 120), whole(s("command")?)),
            None => format!("Running {}", whole(s("command")?)),
        },
        "Grep" => format!("Searching for {}", short(s("pattern")?, 60)),
        "Glob" => format!("Finding {}", short(s("pattern")?, 60)),
        "LS" => format!("Listing {}", path("path")?),
        "WebFetch" => format!("Fetching {}", short(s("url")?, 80)),
        "WebSearch" => format!("Searching the web for {}", short(s("query")?, 60)),
        "Skill" => format!("Using the {} skill", s("skill").or_else(|| s("command"))?),
        "Task" | "Agent" => match s("description") {
            Some(d) => format!("Starting an agent: {}", short(d, 60)),
            None => "Starting an agent".into(),
        },
        n if n.starts_with("mcp__") => {
            let mut parts = n.splitn(3, "__").skip(1);
            let (server, tool) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
            format!("Using {server}: {}", tool.replace('_', " "))
        }
        "" => return None,
        n => format!("Using {n}"),
    };
    Some(line)
}

/// A path's last three parts: enough to know the file, short enough for a line.
fn short_path(p: &str) -> String {
    let parts: Vec<&str> = p.split(['/', '\\']).filter(|x| !x.is_empty()).collect();
    if parts.len() <= 3 { parts.join("/") } else { format!("…/{}", parts[parts.len() - 3..].join("/")) }
}

/// A command with all its lines, up to 4,000 characters (a script written inline can be huge).
fn whole(t: &str) -> String {
    let t = t.trim();
    match t.char_indices().nth(4000) {
        Some((at, _)) => format!("{}…", t[..at].trim_end()),
        None => t.to_string(),
    }
}

/// The first line of `t`, at most `max` characters.
fn short(t: &str, max: usize) -> String {
    let line = t.lines().next().unwrap_or("").trim();
    if line.chars().count() <= max && !t.trim().contains('\n') {
        line.to_string()
    } else {
        format!("{}…", line.chars().take(max).collect::<String>().trim_end())
    }
}

pub fn user_message(text: &str, extra: &[Value]) -> String {
    let mut content = vec![json!({"type": "text", "text": text})];
    content.extend(extra.iter().cloned());
    // "type" is what Claude Code reads, "event" what Antigravity's agy reads; each ignores the other's field.
    let msg = json!({"event": "user", "type": "user", "message": {"role": "user", "content": content}});
    format!("{msg}\n")
}

fn tail(s: &str, n: usize) -> String {
    if s.len() <= n {
        return s.to_string();
    }
    let mut i = s.len() - n;
    while !s.is_char_boundary(i) {
        i += 1;
    }
    s[i..].to_string()
}

/// A prepared command: argv, env, and what goes to stdin.
pub struct Launch {
    pub p: Arc<Provider>,
    pub vars: Vars,
    pub argv: Vec<String>,
    pub env: std::collections::BTreeMap<String, String>,
    /// Text written to stdin first (None = stdin is not used).
    pub first_input: Option<String>,
    pub stdin_mode: PromptMode,
}

pub fn prepare(req: &RunRequest) -> Result<Launch, Outcome> {
    let p = req.provider.clone();
    let mut vars = base_vars(&p, req.model.as_deref(), &req.cwd);
    for (k, v) in &req.vars {
        vars.set(k, v.clone());
    }
    vars.set("prompt", req.prompt.clone());
    if p.prompt == PromptMode::File || p.run.iter().any(|a| template::has_placeholder(a, "prompt_file")) {
        let f = req.work_dir.join("prompt.txt");
        let _ = std::fs::create_dir_all(&req.work_dir);
        if let Err(e) = std::fs::write(&f, &req.prompt) {
            return Err(Outcome::fail(FailKind::Config, format!("can't write prompt file: {e}")));
        }
        vars.set("prompt_file", f.to_string_lossy());
    }
    if p.prompt == PromptMode::Arg && req.prompt.len() > MAX_ARG_PROMPT {
        return Err(Outcome::fail(
            FailKind::Config,
            format!(
                "prompt is {} chars, too long for a command-line argument on Windows; set prompt = \"stdin\" or \"file\" in {}.toml",
                req.prompt.len(),
                p.name
            ),
        ));
    }
    let argv = build_argv(req, &vars).map_err(|e| Outcome::fail(FailKind::Config, format!("{e:#}")))?;
    let mut env = provider_env(&p, &vars).map_err(|e| Outcome::fail(FailKind::Config, format!("{e:#}")))?;
    env.extend(req.env.clone());
    let first_input = match p.prompt {
        PromptMode::StdinJsonl => Some(user_message(&req.prompt, &req.extra_blocks)),
        PromptMode::Stdin => Some(req.prompt.clone()),
        _ => None,
    };
    Ok(Launch { stdin_mode: p.prompt, p, vars, argv, env, first_input })
}

/// Parses a CLI's stdout (line by line) into an Outcome. Shared by the direct
/// runner, the agent host and reattaching after a Relay restart.
pub struct Parser {
    st: OutState,
    format: String,
    raw_all: String,
    raw_tail: String,
    any_output: bool,
}

impl Parser {
    pub fn new(p: &Provider, structured_spec: Option<&str>) -> Parser {
        let mut st = OutState::new(p);
        st.structured_spec = structured_spec.map(FieldSpec::parse);
        st.holding = st.structured_spec.is_some();
        Parser { st, format: p.output.format.clone(), raw_all: String::new(), raw_tail: String::new(), any_output: false }
    }

    /// Mode "answer" and the CLI isn't without tools: why its answer can't be used.
    pub fn armed(&self) -> Option<String> {
        self.st.armed.clone()
    }

    fn not_answer_only(&self, p: &Provider) -> Option<Outcome> {
        let why = self.st.armed.as_ref()?;
        let fix = if self.st.unchecked { "" } else { "; fix [answer] in its file" };
        let message = format!("not_answer_only: {} was stopped, {why}{fix}", p.name);
        Some(Outcome { unchecked: self.st.unchecked, ..Outcome::fail(FailKind::Config, message) })
    }

    pub fn session(&self) -> Option<&str> {
        self.st.session_id.as_deref()
    }

    /// Feed one stdout line (with or without its newline). Returns true on the
    /// `done` event. `log`/`on_session` may be None (e.g. replaying old output).
    /// Its CLI takes a line that stops one of its agents, or one command.
    pub fn can_stop_agents(&mut self, yes: bool) {
        self.st.agents.stoppable = yes;
    }

    pub fn feed(&mut self, text: &str, log: Option<&LogSink>, on_session: Option<&Arc<dyn Fn(&str) + Send + Sync>>) -> bool {
        let emit = |stream: &str, t: &str| {
            if let Some(l) = log {
                l(stream, t);
            }
        };
        if !text.trim().is_empty() {
            self.any_output = true;
        }
        self.raw_tail = tail(&(std::mem::take(&mut self.raw_tail) + text + if text.ends_with('\n') { "" } else { "\n" }), 8192);
        match self.format.as_str() {
            "jsonl" => {
                let t = text.trim();
                match serde_json::from_str::<Value>(t) {
                    Ok(ev) => {
                        emit("event", t);
                        let before = self.st.session_id.clone();
                        let (pieces, done) = self.st.on_event(&ev);
                        if self.st.armed.is_some() {
                            return true;
                        }
                        if self.st.session_id != before {
                            if let (Some(cb), Some(s)) = (on_session, &self.st.session_id) {
                                cb(s);
                            }
                        }
                        for piece in pieces {
                            emit("text", &piece);
                        }
                        // An agent's steps are its own: a client that doesn't follow agents gets them as steps.
                        let step = if ev.get("parent_tool_use_id").is_none_or(Value::is_null) { "step" } else { "agent-step" };
                        for s in steps(&ev) {
                            emit(step, &s);
                        }
                        if let Some(said) = said(&ev) {
                            emit("said", &said);
                        }
                        for a in self.st.agents.on_event(&ev) {
                            emit("agent", &a.to_string());
                        }
                        let stoppable = self.st.agents.stoppable;
                        if let Some(c) = self.st.commands.on_event(&ev, self.st.session_id.as_deref(), stoppable) {
                            emit("command", &c.to_string());
                        }
                        return done;
                    }
                    Err(_) => {
                        if !t.is_empty() && !self.st.only_answers {
                            emit("text", &format!("{t}\n"));
                        }
                    }
                }
            }
            "json" => self.raw_all.push_str(&format!("{}\n", text.trim_end_matches(['\r', '\n']))),
            _ => {
                let line = format!("{}\n", text.trim_end_matches(['\r', '\n']));
                self.raw_all.push_str(&line);
                if !self.st.only_answers {
                    emit("text", &line);
                }
            }
        }
        false
    }

    /// Build the outcome once the process is gone. A timeout here is the quiet one ([`time_left`]); the caller
    /// rewrites the message when the hard cap stopped it ([`capped`]).
    #[allow(clippy::too_many_arguments)]
    pub fn finish(
        mut self,
        p: &Provider,
        vars: &Vars,
        timeout: Duration,
        end: Option<FailKind>,
        exit_ok: bool,
        exit_code: Option<i32>,
        stderr_text: &str,
        duration_ms: u64,
        started_wall: std::time::SystemTime,
    ) -> Outcome {
        let st = &mut self.st;
        if self.format == "json" {
            match serde_json::from_str::<Value>(self.raw_all.trim()) {
                Ok(ev) => {
                    st.on_event(&ev);
                }
                Err(_) => st.answer.push(self.raw_all.trim().to_string()),
            }
        } else if self.format == "text" {
            st.answer.push(self.raw_all.trim().to_string());
        }
        let ended_well = end.is_none() && exit_ok && !st.is_error;
        if st.only_answers && !st.unarmed && ended_well && st.armed.is_none() {
            st.armed = Some("its CLI never said which tools it has".into());
        }
        if st.only_answers && !st.unarmed {
            // Nothing it wrote counts, only why it failed.
            (st.answer, st.streamed, st.structured) = Default::default();
        }
        if st.armed.is_some() {
            return Outcome { duration_ms, ..self.not_answer_only(p).unwrap_or_default() };
        }
        let mut out = Outcome {
            answer: st.final_answer(),
            session: st.session_id.clone(),
            model: st.model_id.clone().or_else(|| vars.get("model").cloned()),
            tokens_in: st.tokens_in,
            tokens_out: st.tokens_out,
            context: st.ctx.filter(|c| *c > 0),
            calls: Some(st.messages.len() as u64).filter(|n| *n > 0),
            tokens_cached: st.cached,
            tool_seen: st.tool_seen,
            any_output: self.any_output,
            exit_code,
            duration_ms,
            failure: None,
            structured: st.structured.clone(),
            unchecked: false,
            stderr_tail: tail(stderr_text, 4000),
        };
        if out.session.is_none() {
            if let Some(re) = p.output.session_regex.as_deref().and_then(|r| regex::Regex::new(r).ok()) {
                let hay = format!("{}\n{stderr_text}", self.raw_tail);
                out.session = re.captures(&hay).and_then(|c| c.get(1).or_else(|| c.get(0))).map(|m| m.as_str().to_string());
            }
        }
        if out.session.is_none() {
            if let Some(pat) = p.output.session_file.as_deref().and_then(|g| vars.subst(g).ok()) {
                out.session = newest_session_file(&pat, started_wall);
            }
        }
        if let Some(kind) = end {
            let msg = match kind {
                FailKind::Timeout if p.only_answers => format!("took longer than {}s", p.timeout_s),
                FailKind::Timeout => format!("no output for {}s", timeout.as_secs()),
                FailKind::Error => "the agent host stopped unexpectedly".to_string(),
                _ => "cancelled".to_string(),
            };
            out.failure = Some(Failure { kind, message: msg });
            return out;
        }
        if st.is_error || !exit_ok || (!self.any_output && out.answer.is_empty()) {
            let mut msg = if !st.err_text.is_empty() {
                st.err_text.join(" ")
            } else if st.is_error && !out.answer.is_empty() {
                out.answer.clone()
            } else {
                let lines: Vec<&str> = stderr_text.lines().filter(|l| !l.trim().is_empty()).collect();
                let last = lines[lines.len().saturating_sub(3)..].join(" ");
                if !last.is_empty() {
                    last
                } else if !out.answer.is_empty() {
                    tail(&out.answer, 500)
                } else {
                    match out.exit_code {
                        Some(c) => format!("exited with code {c} and no output"),
                        None => "exited with no output".to_string(),
                    }
                }
            };
            msg = tail(msg.trim(), 1500);
            // The raw output only when nothing else was said, and never Claude Code's own "rate_limit_event" lines, which a
            // run that is allowed has too.
            let raw = if st.err_text.is_empty() && out.answer.is_empty() {
                self.raw_tail.lines().filter(|l| !l.contains("rate_limit_event")).collect::<Vec<_>>().join("\n")
            } else {
                String::new()
            };
            let haystack = if st.only_answers {
                // A limit keeps the provider from everyone's work, so it is only one if the CLI says so, and so is being
                // signed out: what the model wrote may be a stranger's words.
                let said = st.err_text.iter().filter(|t| !st.streamed.contains(t.trim())).cloned().collect::<Vec<_>>().join(" ");
                format!("{said}\n{stderr_text}")
            } else {
                format!("{msg}\n{}\n{stderr_text}\n{raw}", out.answer)
            };
            let signed_out = p.answer.as_ref().filter(|_| st.only_answers).is_some_and(|a| matcher::is_limit(&a.signed_out, &haystack));
            let kind = match &p.limits {
                _ if signed_out => FailKind::Auth,
                Some(l) if matcher::is_limit(&l.patterns, &haystack) => FailKind::Limit {
                    reset: matcher::reset_time(l.reset.as_deref(), &haystack, Utc::now()),
                },
                _ => FailKind::Error,
            };
            out.failure = Some(Failure { kind, message: msg });
        }
        out
    }
}

/// Run one provider call to completion. Tasks (with `host_dir`) run under a
/// detached agent host so they survive a Relay restart; one-shot calls run directly.
/// A run may last this many times its timeout in all, however busy the agent is.
pub const HARD_CAP: u32 = 4;

/// How long a run may still go: `timeout` past the agent's last output (a working agent isn't cut off, a stuck one
/// is), and never past [`HARD_CAP`] × `timeout` in all; `extra` is time spent waiting on a person. `Err(true)`: the
/// hard cap is reached, `Err(false)`: the agent was quiet for `timeout`.
pub fn time_left(since_start: Duration, since_output: Duration, timeout: Duration, extra: Duration) -> Result<Duration, bool> {
    let left = |limit: Duration, used: Duration| limit.checked_sub(used).filter(|d| !d.is_zero());
    let Some(all) = left(timeout * HARD_CAP + extra, since_start) else { return Err(true) };
    let Some(quiet) = left(timeout + extra, since_output) else { return Err(false) };
    Ok(all.min(quiet))
}

/// The outcome's message when the hard cap stopped a run that was still writing.
pub fn capped(mut out: Outcome, timeout: Duration) -> Outcome {
    if let Some(f) = out.failure.as_mut().filter(|f| matches!(f.kind, FailKind::Timeout)) {
        f.message = format!("ran over {}s in all", (timeout * HARD_CAP).as_secs());
    }
    out
}

pub async fn run(req: RunRequest, ctl: RunControl) -> Outcome {
    if req.provider.is_builtin_runner() {
        return crate::ollama::run(req, ctl).await;
    }
    let launch = match prepare(&req) {
        Ok(l) => l,
        Err(o) => return o,
    };
    match req.host_dir.clone() {
        Some(dir) => crate::host::run_hosted(&req, launch, ctl, &dir).await,
        None => run_direct(&req, launch, ctl).await,
    }
}

async fn run_direct(req: &RunRequest, launch: Launch, mut ctl: RunControl) -> Outcome {
    let started = Instant::now();
    let started_wall = std::time::SystemTime::now() - Duration::from_secs(2);
    let p = launch.p.clone();
    let mut cmd = match spawn::command(&launch.argv, &req.cwd, &launch.env) {
        Ok(c) => c,
        Err(e) => return Outcome::fail(FailKind::Unreachable, format!("{e:#}")),
    };
    cmd.stdin(if launch.first_input.is_some() { std::process::Stdio::piped() } else { std::process::Stdio::null() })
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return Outcome::fail(FailKind::Unreachable, format!("can't start {}: {e}", launch.argv[0])),
    };
    let job = Job::new().ok();
    if let Some(pid) = child.id() {
        if let Some(j) = &job {
            j.assign(pid);
        }
        if let Some(cb) = ctl.on_pid.take() {
            cb(pid);
        }
    }

    // stdin: prompt, then steering messages until the done event (stdin-jsonl).
    let (close_tx, mut close_rx) = tokio::sync::oneshot::channel::<()>();
    let mut steer = ctl.steer.take();
    let mut lines = ctl.lines.as_ref().map(|l| l.subscribe());
    let stoppable = lines.is_some() && launch.stdin_mode == PromptMode::StdinJsonl;
    let stdin_task = child.stdin.take().map(|mut stdin| {
        let mode = launch.stdin_mode;
        let first = launch.first_input.clone().unwrap_or_default();
        tokio::spawn(async move {
            if stdin.write_all(first.as_bytes()).await.is_err() {
                return;
            }
            let _ = stdin.flush().await;
            if mode != PromptMode::StdinJsonl {
                return; // dropping stdin closes it
            }
            loop {
                tokio::select! {
                    _ = &mut close_rx => break,
                    m = async { match steer.as_mut() { Some(r) => r.recv().await, None => std::future::pending().await } } => {
                        match m {
                            Some(text) => {
                                if stdin.write_all(user_message(&text, &[]).as_bytes()).await.is_err() { break; }
                                let _ = stdin.flush().await;
                            }
                            None => { steer = None; }
                        }
                    }
                    l = async { match lines.as_mut() { Some(r) => r.recv().await, None => std::future::pending().await } } => {
                        match l {
                            Ok(line) => {
                                if stdin.write_all(line.as_bytes()).await.is_err() { break; }
                                let _ = stdin.flush().await;
                            }
                            Err(broadcast::error::RecvError::Lagged(_)) => {}
                            Err(broadcast::error::RecvError::Closed) => { lines = None; }
                        }
                    }
                }
            }
        })
    });

    let stdout = child.stdout.take().expect("stdout piped");
    let mut stderr = child.stderr.take().expect("stderr piped");
    let log_err = ctl.log.clone();
    let err_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            match stderr.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if let Some(l) = &log_err {
                        l("stderr", &String::from_utf8_lossy(&chunk[..n]));
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if buf.len() > 64 * 1024 {
                        buf.drain(..buf.len() - 32 * 1024);
                    }
                }
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    });

    let mut parser = Parser::new(&p, req.structured_spec.as_deref());
    parser.can_stop_agents(stoppable);
    let mut close_tx = Some(close_tx);
    let mut reader = BufReader::new(stdout);
    let mut line = Vec::new();
    let run_start = tokio::time::Instant::now();
    let mut last_out = run_start;
    let mut hard_cap = false;
    let deadline = tokio::time::sleep(req.timeout);
    tokio::pin!(deadline);
    let mut end: Option<FailKind> = None;
    loop {
        line.clear();
        tokio::select! {
            r = reader.read_until(b'\n', &mut line) => {
                match r {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                last_out = tokio::time::Instant::now();
                let text = String::from_utf8_lossy(&line).into_owned();
                let done = parser.feed(&text, ctl.log.as_ref(), ctl.on_session.as_ref());
                if parser.armed().is_some() {
                    end = Some(FailKind::Config);
                    break;
                }
                if done {
                    if let Some(tx) = close_tx.take() { let _ = tx.send(()); }
                }
            }
            _ = &mut deadline => {
                let extra = ctl.extend.as_ref().map(|r| *r.borrow()).unwrap_or_default();
                let now = tokio::time::Instant::now();
                // In mode "answer" the time is for all of it, however busy the model is.
                let quiet = if p.only_answers { now - run_start } else { now - last_out };
                match time_left(now - run_start, quiet, req.timeout, extra) {
                    Ok(left) => {
                        deadline.as_mut().reset(now + left);
                        continue;
                    }
                    Err(cap) => {
                        hard_cap = cap;
                        end = Some(FailKind::Timeout);
                        break;
                    }
                }
            }
            _ = ctl.cancel.cancelled() => { end = Some(FailKind::Cancelled); break; }
        }
    }
    if end.is_some() {
        if let Some(j) = &job {
            j.terminate();
        }
        let _ = child.start_kill();
    }
    if let Some(tx) = close_tx.take() {
        let _ = tx.send(());
    }
    let status = tokio::select! {
        s = child.wait() => s.ok(),
        _ = tokio::time::sleep(Duration::from_secs(10)) => {
            if let Some(j) = &job { j.terminate(); }
            let _ = child.start_kill();
            child.wait().await.ok()
        }
    };
    if let Some(t) = stdin_task {
        t.abort();
    }
    if let Some(log) = ctl.log.as_ref().filter(|_| end.is_none()) {
        for a in parser.st.agents.end() {
            log("agent", &a.to_string());
        }
    }
    let stderr_text = tokio::time::timeout(Duration::from_secs(5), err_task).await.ok().and_then(|r| r.ok()).unwrap_or_default();
    if let Some(stopped) = parser.not_answer_only(&p) {
        return Outcome { duration_ms: started.elapsed().as_millis() as u64, ..stopped };
    }
    let out = parser.finish(
        &p,
        &launch.vars,
        req.timeout,
        end,
        status.map(|s| s.success()).unwrap_or(false),
        status.and_then(|s| s.code()),
        &stderr_text,
        started.elapsed().as_millis() as u64,
        started_wall,
    );
    if hard_cap { capped(out, req.timeout) } else { out }
}

/// Stem of the newest file matching `pattern` (case-insensitive, `~` = home)
/// that was modified since `since`.
pub fn newest_session_file(pattern: &str, since: std::time::SystemTime) -> Option<String> {
    let pat = match pattern.strip_prefix("~/").or_else(|| pattern.strip_prefix("~\\")) {
        Some(rest) => dirs::home_dir()?.join(rest).to_string_lossy().into_owned(),
        None => pattern.to_string(),
    };
    let opts = glob::MatchOptions { case_sensitive: false, ..Default::default() };
    glob::glob_with(&pat.replace('\\', "/"), opts)
        .ok()?
        .flatten()
        .filter_map(|f| std::fs::metadata(&f).and_then(|m| m.modified()).ok().filter(|t| *t >= since).map(|t| (t, f)))
        .max_by_key(|(t, _)| *t)
        .and_then(|(_, f)| f.file_stem().map(|s| s.to_string_lossy().into_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argv_places_section_args() {
        let mut p = Provider { name: "x".into(), run: vec!["ori".into(), "claude".into(), "--model".into(), "{model}".into(), "--".into(), "-p".into(), "{args}".into()], ..Default::default() };
        p.model = Some(crate::provider::ModelSec { args: vec![], default: Some("m:free".into()) });
        let req = RunRequest {
            provider: Arc::new(p.clone()),
            model: None,
            prompt: "hi".into(),
            cwd: PathBuf::from("C:\\w"),
            section_args: vec!["--resume".into(), "{session}".into()],
            vars: vec![],
            extra_blocks: vec![],
            env: Default::default(),
            work_dir: PathBuf::from("."),
            timeout: Duration::from_secs(1),
            structured_spec: None,
            host_dir: None,
            meta: Value::Null,
        };
        let mut v = base_vars(&p, None, &req.cwd);
        v.set("session", "s1").set("prompt", "hi");
        let a = build_argv(&req, &v).unwrap();
        assert_eq!(a, vec!["ori", "claude", "--model", "m:free", "--", "-p", "--resume", "s1", "hi"]);
    }

    /// What a starter's parser streams live for these events (a schema'd ask when `schema` is set).
    fn live_with(starter: &str, schema: bool, lines: &[&str]) -> String {
        let text = crate::install::STARTERS.iter().find(|(n, _)| *n == format!("{starter}.toml")).unwrap().1;
        let (p, _) = crate::provider::parse_provider(text, Some(starter)).unwrap();
        let mut parser = Parser::new(&p, if schema { Some("structured_output") } else { None });
        let mut live = String::new();
        for l in lines {
            let (pieces, _) = parser.st.on_event(&serde_json::from_str::<Value>(l).unwrap());
            live.extend(pieces);
        }
        live
    }

    #[test]
    fn a_working_agent_runs_on_a_quiet_one_stops_and_the_cap_ends_both() {
        let t = Duration::from_secs(1800);
        let s = Duration::from_secs;
        // 50 minutes in, output a minute ago: 29 minutes more.
        assert_eq!(time_left(s(3000), s(60), t, Duration::ZERO), Ok(s(1740)));
        // Quiet for the whole timeout: stopped, not by the cap.
        assert_eq!(time_left(s(1800), s(1800), t, Duration::ZERO), Err(false));
        // Busy, but four timeouts in all: the cap.
        assert_eq!(time_left(s(7200), s(5), t, Duration::ZERO), Err(true));
        // Near the cap, the cap is what's left.
        assert_eq!(time_left(s(7000), s(5), t, Duration::ZERO), Ok(s(200)));
        // Time waiting on a person doesn't count.
        assert_eq!(time_left(s(1900), s(1900), t, s(300)), Ok(s(200)));
    }

    #[test]
    fn tool_calls_become_steps() {
        let ev: Value = serde_json::from_str(r#"{"type":"assistant","message":{"content":[
            {"type":"text","text":"Let me look."},
            {"type":"tool_use","id":"a","name":"Bash","input":{"command":"git diff dev...HEAD --stat","description":"x"}},
            {"type":"tool_use","id":"b","name":"Read","input":{"file_path":"C:\\Users\\a\\repo\\src\\routes\\bank.ts"}},
            {"type":"tool_use","id":"c","name":"StructuredOutput","input":{}},
            {"type":"tool_use","id":"d","name":"mcp__crew__jira_get_issue","input":{}}]}}"#).unwrap();
        assert_eq!(steps(&ev), vec!["x\u{1f}Running git diff dev...HEAD --stat", "Reading …/src/routes/bank.ts", "Using crew: jira get issue"]);
        let codex: Value = serde_json::from_str(r#"{"type":"item.started","item":{"id":"i","type":"command_execution","command":"cargo test\nmore"}}"#).unwrap();
        assert_eq!(steps(&codex), vec!["Running cargo test\nmore"]);
        let told = step_line("Bash", &json!({"command": "git log -1", "description": "Show the last commit"})).unwrap();
        assert_eq!(told, "Show the last commit\u{1f}Running git log -1");
        assert_eq!(plain_step(&told), "Running git log -1");
        assert_eq!(plain_step("Reading a.rs"), "Reading a.rs");
        assert_eq!(whole(&"é".repeat(5000)).chars().count(), 4001);
        assert!(steps(&serde_json::from_str::<Value>(r#"{"type":"user","message":{"content":[]}}"#).unwrap()).is_empty());
    }

    const LEAD_IN: &str = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Let me check."}}}"#;
    const TOOL: &str = r#"{"type":"stream_event","event":{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"t1","name":"StructuredOutput","input":{}}}}"#;
    const JSON1: &str = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"answer\":\"Ye"}}}"#;
    const JSON2: &str = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"s\"}"}}}"#;

    #[test]
    fn schema_asks_stream_the_structured_answer_not_the_lead_in() {
        assert_eq!(live_with("claude", true, &[LEAD_IN, TOOL, JSON1, JSON2]), "{\"answer\":\"Yes\"}");
    }

    #[test]
    fn schema_asks_answered_in_text_still_stream() {
        let piece = |s: &str| format!(r#"{{"type":"stream_event","event":{{"type":"content_block_delta","index":0,"delta":{{"type":"text_delta","text":{}}}}}}}"#, serde_json::to_string(s).unwrap());
        assert_eq!(live_with("claude", true, &[&piece("{\"answer\":"), &piece("\"Yes\"}")]), "{\"answer\":\"Yes\"}");
    }

    #[test]
    fn asks_without_a_schema_stream_text_as_before() {
        assert_eq!(live_with("claude", false, &[LEAD_IN, TOOL, JSON1]), "Let me check.");
    }

    /// Feed a starter's output lines through the real parser.
    fn parse_with(starter: &str, lines: &[&str], exit_ok: bool) -> Outcome {
        let text = crate::install::STARTERS.iter().find(|(n, _)| *n == format!("{starter}.toml")).unwrap().1;
        let (p, _) = crate::provider::parse_provider(text, Some(starter)).unwrap();
        let mut parser = Parser::new(&p, None);
        for l in lines {
            parser.feed(l, None, None);
        }
        let vars = Vars::new(&p.path_map);
        parser.finish(&p, &vars, Duration::from_secs(1), None, exit_ok, Some(if exit_ok { 0 } else { 1 }), "", 0, std::time::SystemTime::now())
    }

    #[test]
    fn codex_events_parse() {
        // Captured from codex-cli 0.169.0.
        let o = parse_with("codex", &[
            r#"{"type":"thread.started","thread_id":"01a238d6-077c"}"#,
            r#"{"type":"turn.started"}"#,
            r#"{"type":"item.started","item":{"id":"item_0","type":"command_execution","command":"echo hi","aggregated_output":"","exit_code":null,"status":"in_progress"}}"#,
            r#"{"type":"item.completed","item":{"id":"item_0","type":"command_execution","command":"echo hi","aggregated_output":"hi\r\n","exit_code":0,"status":"completed"}}"#,
            r#"{"type":"item.completed","item":{"id":"item_1","type":"agent_message","text":"hi"}}"#,
            r#"{"type":"turn.completed","usage":{"input_tokens":33383,"cached_input_tokens":16384,"output_tokens":147}}"#,
        ], true);
        assert!(o.ok(), "{:?}", o.failure);
        assert_eq!((o.answer.as_str(), o.session.as_deref()), ("hi", Some("01a238d6-077c")));
        assert_eq!((o.tokens_in, o.tokens_out, o.tool_seen), (33383, 147, true));

        let o = parse_with("codex", &[
            r#"{"type":"thread.started","thread_id":"t"}"#,
            r#"{"type":"item.completed","item":{"id":"item_0","type":"error","message":"Model metadata for `x` not found."}}"#,
            r#"{"type":"error","message":"The 'x' model is not supported when using Codex with a ChatGPT account."}"#,
            r#"{"type":"turn.failed","error":{"message":"The 'x' model is not supported when using Codex with a ChatGPT account."}}"#,
        ], false);
        let f = o.failure.unwrap();
        assert!(f.message.contains("is not supported"), "{}", f.message);
    }

    #[test]
    fn a_stdin_message_is_read_by_claude_and_by_agy() {
        // Claude Code reads "type", Antigravity's agy reads "event" (checked against both CLIs).
        let line = user_message("hi", &[]);
        assert!(line.ends_with('\n'));
        let v: Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(v["type"], "user");
        assert_eq!(v["event"], "user");
        assert_eq!(v["message"]["content"][0]["text"], "hi");
    }

    #[test]
    fn antigravity_takes_its_prompt_on_stdin() {
        let text = crate::install::STARTERS.iter().find(|(n, _)| *n == "antigravity.toml").unwrap().1;
        let (p, _) = crate::provider::parse_provider(text, Some("antigravity")).unwrap();
        assert_eq!(p.prompt, PromptMode::StdinJsonl);
        assert!(p.run.iter().any(|a| a == "--input-format"));
        assert!(!p.run.iter().any(|a| a.contains("{prompt}")));
    }

    #[test]
    fn antigravity_events_parse() {
        // Shapes from the Antigravity CLI headless docs (antigravity.google/docs/cli/headless).
        let o = parse_with("antigravity", &[
            r#"{"event":"init","conversation_id":"c3b66b04-uuid","init":{"cwd":"/p","tools":["run_command"],"permission_mode":"request-review","model":"gemini-4-neon-high"}}"#,
            r#"{"event":"step_update","step_update":{"conversation_id":"c3b66b04-uuid","step_index":0,"state":"DONE","step_type":"user_input","text_delta":"say hello"}}"#,
            r#"{"event":"step_update","step_update":{"conversation_id":"c3b66b04-uuid","step_index":1,"state":"DONE","step_type":"tool","tool_name":"run_command","duration_seconds":0.07,"tool_info":{"name":"run_command","parameters":{"CommandLine":"echo hi"},"output":"hi\r\n"}}}"#,
            r#"{"event":"step_update","step_update":{"conversation_id":"c3b66b04-uuid","step_index":2,"state":"ACTIVE","step_type":"agent_response","text_delta":"Hel"}}"#,
            r#"{"event":"step_update","step_update":{"conversation_id":"c3b66b04-uuid","step_index":2,"state":"DONE","step_type":"agent_response","text_delta":"lo there","usage":{"input_tokens":5,"output_tokens":5}}}"#,
            r#"{"event":"result","result":{"conversation_id":"c3b66b04-uuid","status":"SUCCESS","response":"Hello there\n","duration_seconds":6.88,"num_turns":1,"usage":{"input_tokens":10418,"output_tokens":589,"thinking_tokens":551,"cache_read_tokens":8113,"total_tokens":11007}}}"#,
        ], true);
        assert!(o.ok(), "{:?}", o.failure);
        assert_eq!(o.answer, "Hello there");
        assert_eq!((o.session.as_deref(), o.model.as_deref()), (Some("c3b66b04-uuid"), Some("gemini-4-neon-high")));
        assert_eq!((o.tokens_in, o.tokens_out, o.tool_seen), (10418, 589, true), "per-step usage not counted twice");

        let o = parse_with("antigravity", &[
            r#"{"event":"init","conversation_id":"c2","init":{"cwd":"/p","tools":[],"permission_mode":"request-review"}}"#,
            r#"{"event":"result","result":{"conversation_id":"c2","status":"ERROR","response":"","error":"RESOURCE_EXHAUSTED: You have exhausted your quota for this model.","duration_seconds":0,"num_turns":0,"usage":{}}}"#,
        ], false);
        let f = o.failure.unwrap();
        assert!(matches!(f.kind, FailKind::Limit { .. }), "{:?}", f.kind);
        assert!(f.message.contains("exhausted your quota"), "{}", f.message);

        let o = parse_with("antigravity", &[
            r#"{"event":"result","result":{"conversation_id":"","status":"ERROR","response":"","error":"invalid model selection \"x\"","duration_seconds":0,"num_turns":0,"usage":{}}}"#,
        ], false);
        let f = o.failure.unwrap();
        assert!(matches!(f.kind, FailKind::Error), "{:?}", f.kind);
        assert!(f.message.contains("invalid model selection"), "{}", f.message);
    }

    #[test]
    fn qwen_events_parse() {
        // Shapes from Qwen Code 0.29.2 (packages/cli/src/nonInteractive/types.ts).
        let o = parse_with("qwen", &[
            r#"{"type":"system","subtype":"init","session_id":"q-1","model":"qwen3.7-max","permission_mode":"plan"}"#,
            r#"{"type":"stream_event","session_id":"q-1","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Pa"}}}"#,
            r#"{"type":"assistant","session_id":"q-1","message":{"model":"qwen3.7-max","content":[{"type":"tool_use","id":"t1","name":"read_file","input":{}}]}}"#,
            r#"{"type":"user","session_id":"q-1","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"x"}]}}"#,
            r#"{"type":"result","subtype":"success","session_id":"q-1","is_error":false,"result":"Paris.","usage":{"input_tokens":900,"output_tokens":12,"cache_read_input_tokens":800}}"#,
        ], true);
        assert!(o.ok(), "{:?}", o.failure);
        assert_eq!((o.answer.as_str(), o.session.as_deref(), o.model.as_deref()), ("Paris.", Some("q-1"), Some("qwen3.7-max")));
        assert_eq!((o.tokens_in, o.tokens_out, o.tool_seen), (900, 12, true));

        let o = parse_with("qwen", &[
            r#"{"type":"system","subtype":"init","session_id":"q-2","model":"m"}"#,
            r#"{"type":"result","subtype":"error_during_execution","session_id":"q-2","is_error":true,"error":{"message":"You've used up your weekly credits. Your credits are expected to reset in 2 days and 3 hours."}}"#,
        ], false);
        let f = o.failure.unwrap();
        assert!(matches!(f.kind, FailKind::Limit { .. }), "{:?} {}", f.kind, f.message);
    }
}
