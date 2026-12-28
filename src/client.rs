//! `relay ask`, `relay run`, `relay tasks` ...: the terminal side of the MCP
//! tools. Each command connects to the running service (starting it if needed)
//! with the stdio key, calls one tool and prints the answer for people;
//! `--json` prints the tool's JSON as it is.

use crate::paths::Paths;
use anyhow::{Context, Result, bail};
use rmcp::{
    ClientHandler, ServiceExt,
    model::{CallToolRequestParams, ProgressNotificationParam},
    service::{NotificationContext, RoleClient, RunningService},
    transport::{StreamableHttpClientTransport, streamable_http_client::StreamableHttpClientTransportConfig},
};
use serde_json::{Map, Value, json};
use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;

/// Where an agent's connection file (`relay-mcp.json`) reaches Relay, and its key.
pub fn of_config(srv: &Value) -> Option<(String, String)> {
    let (url, key) = match srv["env"]["RELAY_AGENT_URL"].as_str() {
        Some(u) => (u, srv["env"]["RELAY_AGENT_KEY"].as_str()?),
        None => (srv["url"].as_str()?, srv["headers"]["Authorization"].as_str()?.trim_start_matches("Bearer ")),
    };
    Some((url.into(), key.into()))
}

/// Forwards `ask` stream text (progress notification messages) to whoever listens.
#[derive(Clone, Default)]
pub struct Handler {
    tx: Arc<Mutex<Option<mpsc::UnboundedSender<String>>>>,
}

impl ClientHandler for Handler {
    #[allow(refining_impl_trait)]
    fn on_progress(&self, p: ProgressNotificationParam, _: NotificationContext<RoleClient>) -> impl std::future::Future<Output = ()> + Send + '_ {
        if let (Some(tx), Some(m)) = (self.tx.lock().unwrap().as_ref(), p.message) {
            let _ = tx.send(m);
        }
        std::future::ready(())
    }
}

pub struct Client {
    svc: RunningService<RoleClient, Handler>,
    handler: Handler,
    /// This user's Relay folder, when connected through it: tasks started
    /// from the terminal are noted there (the rest show as headless).
    pub home: Option<Paths>,
}

impl Client {
    /// Connect to the service on this PC, starting it if nothing answers.
    pub async fn connect(paths: &Paths) -> Result<Client> {
        let base = format!("http://127.0.0.1:{}", crate::shim::port(paths));
        let key = std::fs::read_to_string(paths.stdio_key()).context("Relay isn't installed for this user (no stdio key): run `relay install`")?;
        let exe = paths.root.join("bin").join("relay.exe");
        let exe = if exe.exists() { exe } else { std::env::current_exe()? };
        crate::shim::ensure_service_with(&base, &exe).await?;
        let mut c = Self::connect_to(&base, key.trim()).await?;
        c.home = Some(paths.clone());
        Ok(c)
    }

    /// Connect as an agent, with the file Relay wrote for its task.
    pub async fn connect_as(file: &std::path::Path) -> Result<Client> {
        let text = std::fs::read_to_string(file).with_context(|| format!("can't read {} (it is there only while the agent's turn runs)", file.display()))?;
        let v: Value = serde_json::from_str(&text)?;
        let srv = &v["mcpServers"]["relay"];
        let Some((url, key)) = of_config(srv) else { bail!("{} is not an agent's file", file.display()) };
        Self::connect_to(url.trim_end_matches("/mcp"), &key).await
    }

    /// Note a task this terminal started.
    pub fn mine(&self, task: &str) {
        if let Some(p) = &self.home {
            crate::tui::remember_task(p, task);
        }
    }

    pub async fn connect_to(base: &str, key: &str) -> Result<Client> {
        let handler = Handler::default();
        let t = StreamableHttpClientTransport::with_client(crate::portowner::client(base), StreamableHttpClientTransportConfig::with_uri(format!("{base}/mcp")).auth_header(key.to_string()));
        let svc = handler.clone().serve(t).await.map_err(|e| match crate::portowner::refused(base) {
            Some(why) => anyhow::anyhow!("can't connect to Relay at {base}: {why}"),
            None => anyhow::Error::new(e).context(format!("can't connect to Relay at {base}")),
        })?;
        Ok(Client { svc, handler, home: None })
    }

    /// Call a tool. A tool error comes back as Err with the tool's message.
    pub async fn call(&self, tool: &str, args: Value) -> Result<Value> {
        let map = match args {
            Value::Object(m) => m.into_iter().filter(|(_, v)| !v.is_null()).collect(),
            _ => Map::new(),
        };
        let r = self.svc.call_tool(CallToolRequestParams::new(tool.to_string()).with_arguments(map)).await.with_context(|| format!("{tool} failed"))?;
        let text = r.content.iter().filter_map(|c| c.as_text().map(|t| t.text.clone())).collect::<Vec<_>>().join("\n");
        let v = serde_json::from_str(&text).unwrap_or(Value::String(text));
        if r.is_error == Some(true) {
            return Err(ToolError(v).into());
        }
        Ok(v)
    }

    /// Call a tool with `stream: true`; `on_text` gets the text as it arrives.
    pub async fn call_streaming(&self, tool: &str, mut args: Value, mut on_text: impl FnMut(&str)) -> Result<Value> {
        args["stream"] = json!(true);
        let (tx, mut rx) = mpsc::unbounded_channel();
        *self.handler.tx.lock().unwrap() = Some(tx);
        let call = self.call(tool, args);
        tokio::pin!(call);
        let r = loop {
            tokio::select! {
                r = &mut call => break r,
                Some(t) = rx.recv() => on_text(&t),
            }
        };
        *self.handler.tx.lock().unwrap() = None;
        while let Ok(t) = rx.try_recv() {
            on_text(&t);
        }
        r
    }
}

/// A tool answered with an error: its JSON (or text).
#[derive(Debug)]
pub struct ToolError(pub Value);

impl std::fmt::Display for ToolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            Value::String(s) => write!(f, "{s}"),
            v => {
                let msg = v["error"].as_str().or(v["message"].as_str()).map(String::from);
                write!(f, "{}", msg.unwrap_or_else(|| v.to_string()))
            }
        }
    }
}

impl std::error::Error for ToolError {}

// ---------- formatting ----------

fn s(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}

/// First line of `text`, at most `max` characters (with … when cut).
pub fn one_line(text: &str, max: usize) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    if line.chars().count() <= max {
        line.to_string()
    } else {
        format!("{}…", line.chars().take(max.saturating_sub(1)).collect::<String>())
    }
}

/// "12s", "4m 05s", "2h 03m", "3d 4h".
pub fn duration(secs: i64) -> String {
    let secs = secs.max(0);
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m {:02}s", secs / 60, secs % 60),
        3600..86400 => format!("{}h {:02}m", secs / 3600, (secs % 3600) / 60),
        _ => format!("{}d {}h", secs / 86400, (secs % 86400) / 3600),
    }
}

/// One unit, for lists: "now", "5m", "19h", "3d".
pub fn age(secs: i64) -> String {
    match secs.max(0) {
        0..60 => "now".into(),
        s @ 60..3600 => format!("{}m", s / 60),
        s @ 3600..86400 => format!("{}h", s / 3600),
        s => format!("{}d", s / 86400),
    }
}

/// How long ago an RFC 3339 time was ("5m ago"), or the text itself if it doesn't parse.
pub fn ago(t: &str) -> String {
    match chrono::DateTime::parse_from_rfc3339(t) {
        Ok(d) => match age((chrono::Utc::now() - d.with_timezone(&chrono::Utc)).num_seconds()) {
            n if n == "now" => n,
            n => format!("{n} ago"),
        },
        Err(_) => t.to_string(),
    }
}

/// Columns padded to the widest cell (the last column isn't padded).
pub fn table(header: &[&str], rows: &[Vec<String>]) -> String {
    let n = header.len();
    let mut w: Vec<usize> = header.iter().map(|h| h.chars().count()).collect();
    for r in rows {
        for (i, c) in r.iter().enumerate().take(n) {
            w[i] = w[i].max(c.chars().count());
        }
    }
    let line = |cells: Vec<&str>| {
        let mut out = String::new();
        for (i, c) in cells.iter().enumerate() {
            if i + 1 < cells.len() {
                out.push_str(&format!("{c}{}  ", " ".repeat(w[i] - c.chars().count())));
            } else {
                out.push_str(c);
            }
        }
        out.trim_end().to_string()
    };
    let mut out = vec![line(header.to_vec())];
    for r in rows {
        out.push(line(r.iter().map(String::as_str).collect()));
    }
    out.join("\n")
}

pub fn fmt_providers(v: &Value) -> String {
    let rows: Vec<Vec<String>> = v["providers"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|p| {
            let state = if p["reachable"] == false {
                "unreachable".to_string()
            } else {
                match s(&p["auth"]["state"]) {
                    "signed_out" => "signed out".into(),
                    _ if p["bench"].as_array().is_some_and(|b| !b.is_empty()) => "benched".into(),
                    _ => "ready".into(),
                }
            };
            let q = &p["queue"];
            let busy = q["running"].as_i64().unwrap_or(0) + q["queued"].as_i64().unwrap_or(0);
            vec![
                s(&p["name"]).to_string(),
                state,
                p["default_model"].as_str().unwrap_or("-").to_string(),
                if busy > 0 { format!("{busy} busy") } else { String::new() },
                one_line(s(&p["description"]), 60),
            ]
        })
        .collect();
    let mut out = table(&["PROVIDER", "STATE", "MODEL", "", "DESCRIPTION"], &rows);
    if let Some(r) = v["routes"].as_object().filter(|r| !r.is_empty()) {
        out.push_str("\n\nRoutes");
        for (name, route) in r {
            let chain: Vec<&str> = route["chain"].as_array().into_iter().flatten().filter_map(|c| c.as_str()).collect();
            out.push_str(&format!("\n  {name:<12} {}", chain.join(" → ")));
        }
    }
    let t = v["templates"].as_array().map(|t| t.len()).unwrap_or(0);
    if t > 0 {
        out.push_str(&format!("\n\n{t} template(s) not set up yet: relay providers --json shows how"));
    }
    out
}

pub fn fmt_models(v: &Value) -> String {
    let mut out = Vec::new();
    for p in v.as_array().into_iter().flatten() {
        let def = s(&p["default"]);
        let mut head = s(&p["provider"]).to_string();
        if let Some(e) = p["error"].as_str() {
            head.push_str(&format!("  (error: {})", one_line(e, 80)));
        }
        out.push(head);
        for m in p["models"].as_array().into_iter().flatten() {
            let name = s(&m["model"]);
            let mut tags = Vec::new();
            if name == def {
                tags.push("default");
            }
            if m["free"] == true {
                tags.push("free");
            }
            out.push(format!("  {name}{}", if tags.is_empty() { String::new() } else { format!("  ({})", tags.join(", ")) }));
        }
        out.push(String::new());
    }
    out.join("\n").trim_end().to_string()
}

pub fn fmt_tasks(v: &Value) -> String {
    let rows: Vec<Vec<String>> = v
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| {
            vec![
                s(&t["task_id"]).to_string(),
                s(&t["state"]).replace('_', " "),
                s(&t["provider"]).to_string(),
                ago(s(&t["created"])),
                one_line(s(&t["prompt"]), 70),
            ]
        })
        .collect();
    if rows.is_empty() {
        return "no tasks".into();
    }
    table(&["ID", "STATE", "PROVIDER", "STARTED", "TASK"], &rows)
}

pub fn fmt_status(v: &Value) -> String {
    let mut out = vec![format!("{}  {}", s(&v["task_id"]), s(&v["state"]).replace('_', " "))];
    let mut kv = |k: &str, val: String| {
        if !val.is_empty() {
            out.push(format!("  {k:<10}{val}"));
        }
    };
    let pm = match (v["provider"].as_str(), v["model"].as_str()) {
        (Some(p), Some(m)) => format!("{p} · {m}"),
        (Some(p), None) => p.into(),
        _ => String::new(),
    };
    kv("provider", pm);
    kv("cwd", s(&v["cwd"]).into());
    kv("branch", s(&v["branch"]).into());
    kv("mode", s(&v["mode"]).into());
    kv("elapsed", v["elapsed_s"].as_i64().map(duration).unwrap_or_default());
    kv("turns", v["turns"].as_i64().map(|t| t.to_string()).unwrap_or_default());
    kv("queue", v["queue_position"].as_i64().map(|q| format!("#{q}")).unwrap_or_default());
    if let Some(c) = v["context"].as_object() {
        if let Some(p) = c.get("pct").and_then(|p| p.as_f64()) {
            kv("context", format!("{p:.0}%"));
        }
    }
    kv("question", question_of(v).unwrap_or_default());
    kv("error", v["error"].as_str().map(|e| one_line(e, 100)).unwrap_or_default());
    let kids: Vec<String> = v["children"].as_array().into_iter().flatten().map(|c| format!("{} ({})", s(&c["task_id"]), s(&c["state"]))).collect();
    kv("children", kids.join(", "));
    out.join("\n")
}

/// The answer of an `ask` or `task_result`: text, or the JSON when a schema was used.
pub fn answer_text(v: &Value) -> String {
    match (&v["answer"], &v["json"]) {
        (Value::String(a), _) => a.clone(),
        (_, j) if !j.is_null() => serde_json::to_string_pretty(j).unwrap_or_default(),
        _ => String::new(),
    }
}

/// The one grey line under an answer: who answered, time, tokens, files changed.
pub fn footer(v: &Value) -> String {
    let mut parts = Vec::new();
    match (v["provider"].as_str(), v["model"].as_str()) {
        (Some(p), Some(m)) => parts.push(format!("{p} · {m}")),
        (Some(p), None) => parts.push(p.to_string()),
        _ => {}
    }
    if let Some(ms) = v["duration_ms"].as_i64() {
        parts.push(format!("{:.1}s", ms as f64 / 1000.0));
    }
    let (ti, to) = (v["tokens_in"].as_i64().unwrap_or(0), v["tokens_out"].as_i64().unwrap_or(0));
    if ti + to > 0 {
        parts.push(format!("{ti} in / {to} out"));
    }
    if let Some(c) = v["changes"].as_object() {
        let n = |k: &str| c.get(k).and_then(|x| x.as_array()).map(|a| a.len()).unwrap_or(0);
        let (a, m, d) = (n("added"), n("modified"), n("deleted"));
        if a + m + d > 0 {
            parts.push(format!("files +{a} ~{m} -{d}"));
        }
    }
    for sk in v["skipped"].as_array().into_iter().flatten() {
        let who = sk["target"].as_str().or(sk.as_str()).unwrap_or("?");
        parts.push(format!("skipped {who}"));
    }
    parts.join(" · ")
}

pub fn fmt_sessions(v: &Value) -> String {
    let rows: Vec<Vec<String>> = v
        .as_array()
        .into_iter()
        .flatten()
        .map(|x| {
            let title = x["title"].as_str().or(x["first_prompt"].as_str()).unwrap_or("");
            vec![s(&x["id"]).to_string(), x["last_activity"].as_str().map(ago).unwrap_or_default(), s(&x["cwd"]).to_string(), one_line(title, 60)]
        })
        .collect();
    if rows.is_empty() {
        return "no sessions".into();
    }
    table(&["SESSION", "LAST", "FOLDER", "FIRST PROMPT"], &rows)
}

// ---------- commands ----------

pub struct Target {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub route: Option<String>,
    pub mode: Option<String>,
}

impl Target {
    fn into_json(self, mut v: Value) -> Value {
        v["provider"] = json!(self.provider);
        v["model"] = json!(self.model);
        v["route"] = json!(self.route);
        v["mode"] = json!(self.mode);
        v
    }
}

fn print_json(v: &Value) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(v)?);
    Ok(())
}

/// `relay ask`: stream the answer to stdout, then the footer to stderr.
pub async fn ask(c: &Client, prompt: String, target: Target, cwd: Option<String>, as_json: bool) -> Result<()> {
    let args = target.into_json(json!({"prompt": prompt, "cwd": cwd}));
    if as_json {
        return print_json(&c.call("ask", args).await?);
    }
    let mut shown = String::new();
    let mut out = std::io::stdout();
    let r = c
        .call_streaming("ask", args, |t| {
            shown.push_str(t);
            let _ = out.write_all(t.as_bytes());
            let _ = out.flush();
        })
        .await;
    let v = match r {
        Ok(v) => v,
        Err(e) => {
            if !shown.is_empty() {
                println!();
            }
            return Err(e);
        }
    };
    let answer = answer_text(&v);
    // Print what the stream didn't (all of it when the provider doesn't stream).
    if let Some(rest) = answer.strip_prefix(shown.as_str()) {
        print!("{rest}");
    } else if shown.trim() != answer.trim() {
        print!("{}{answer}", if shown.is_empty() { "" } else { "\n\n" });
    }
    let end = if shown.is_empty() { &answer } else { &shown };
    if !end.ends_with('\n') {
        println!();
    }
    let f = footer(&v);
    if !f.is_empty() {
        eprintln!("\n{f}");
    }
    Ok(())
}

/// `relay run`: start a task; with `follow`, show its log until it ends, then its answer.
pub async fn run(c: &Client, prompt: String, target: Target, cwd: String, isolate: bool, follow: bool, as_json: bool) -> Result<()> {
    let args = target.into_json(json!({"prompt": prompt, "cwd": cwd, "isolate": if isolate { json!(true) } else { Value::Null }}));
    let v = c.call("run_task", args).await?;
    c.mine(s(&v["task_id"]));
    if as_json && !follow {
        return print_json(&v);
    }
    let id = s(&v["task_id"]).to_string();
    let mut line = format!("task {id} {}", s(&v["state"]));
    if let Some(b) = v["branch"].as_str() {
        line.push_str(&format!(" on branch {b}"));
    }
    eprintln!("{line}");
    if !follow {
        eprintln!("follow it: relay log {id} -f   ·   answer: relay result {id} --wait 600   ·   next turn: relay continue {id} \"...\"");
        return Ok(());
    }
    let shown = log_from(c, &id, 0, true).await?;
    finish(c, &id, &shown, as_json).await
}

/// `relay log`: print a task's output; with `follow`, keep printing until it ends.
pub async fn log(c: &Client, id: &str, follow: bool) -> Result<()> {
    log_from(c, id, 0, follow).await.map(|_| ())
}

/// The end of a task's output so far (where the next turn's text will start).
pub async fn log_end(c: &Client, id: &str) -> Result<u64> {
    let mut since = 0u64;
    loop {
        let v = c.call("task_log", json!({"task_id": id, "since": since})).await?;
        since = v["next"].as_u64().unwrap_or(since);
        if v["more"] != true {
            return Ok(since);
        }
    }
}

async fn log_from(c: &Client, id: &str, mut since: u64, follow: bool) -> Result<String> {
    let mut out = std::io::stdout();
    let mut shown = String::new();
    loop {
        let v = c.call("task_log", json!({"task_id": id, "since": since})).await?;
        let text = s(&v["text"]);
        if !text.is_empty() {
            out.write_all(text.as_bytes())?;
            out.flush()?;
            shown.push_str(text);
        }
        since = v["next"].as_u64().unwrap_or(since);
        if v["more"] == true {
            continue;
        }
        let active = matches!(s(&v["state"]), "queued" | "running");
        if !follow || !active {
            if follow && s(&v["state"]) == "needs_input" {
                eprintln!("\n{id} needs input: relay status {id}");
            }
            return Ok(shown);
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// `relay continue`: one more turn in a task's session; shows the reply as it comes.
pub async fn cont(c: &Client, id: &str, prompt: String, as_json: bool) -> Result<()> {
    let since = log_end(c, id).await?;
    let v = c.call("continue_task", json!({"task_id": id, "prompt": prompt})).await?;
    if as_json {
        return print_json(&v);
    }
    eprintln!("task {id} turn {}", v["turn"]);
    let shown = log_from(c, id, since, true).await?;
    finish(c, id, &shown, false).await
}

/// `relay resume`: send a prompt into an existing session (one started in a
/// terminal too); it becomes a task, followed like `relay run -f`.
pub async fn resume(c: &Client, provider: &str, session: &str, prompt: String, cwd: Option<String>, mode: Option<String>, as_json: bool) -> Result<()> {
    let v = c.call("resume_session", json!({"provider": provider, "session": session, "prompt": prompt, "cwd": cwd, "mode": mode})).await?;
    c.mine(s(&v["task_id"]));
    if as_json {
        return print_json(&v);
    }
    let id = s(&v["task_id"]).to_string();
    eprintln!("task {id}: session {session} on {provider}");
    let shown = log_from(c, &id, 0, true).await?;
    finish(c, &id, &shown, false).await
}

/// `relay transcript`: a task's or a session's conversation.
pub async fn transcript(c: &Client, task: Option<&str>, provider: Option<&str>, session: Option<&str>, format: &str) -> Result<()> {
    let v = c.call("transcript", json!({"task_id": task, "provider": provider, "session": session, "format": format})).await?;
    match v {
        Value::String(t) => println!("{}", t.trim_end()),
        v if format == "json" => print_json(&v)?,
        v => println!("{}", v["text"].as_str().map(String::from).unwrap_or_else(|| serde_json::to_string_pretty(&v).unwrap_or_default())),
    }
    Ok(())
}

/// After following a task's log: the answer unless the log already showed it,
/// then the summary line.
async fn finish(c: &Client, id: &str, shown: &str, as_json: bool) -> Result<()> {
    if as_json {
        return result(c, id, Some(5), true).await;
    }
    let v = c.call("task_result", json!({"task_id": id, "wait_s": 5})).await?;
    let state = s(&v["state"]);
    let answer = answer_text(&v);
    if !answer.trim().is_empty() && !shown.contains(answer.trim()) {
        println!("{}{}", if shown.is_empty() || shown.ends_with("\n\n") { "" } else { "\n" }, answer.trim_end());
    }
    if let Some(q) = question_of(&v) {
        println!("needs input: {q}");
    }
    if let Some(e) = v["error"].as_str() {
        println!("error: {e}");
    }
    let f = footer(&v);
    eprintln!("\n{state}{}", if f.is_empty() { String::new() } else { format!(" · {f}") });
    eprintln!("next turn: relay continue {id} \"...\"");
    if state == "failed" {
        std::process::exit(1);
    }
    Ok(())
}

/// What a task asks to be allowed, in a line: "Bash: npm test".
pub fn question_of(v: &Value) -> Option<String> {
    let q = &v["pending_question"];
    let tool = q["tool"].as_str()?;
    let input = &q["input"];
    let said = ["command", "file_path", "path", "url", "query"].iter().find_map(|k| input[*k].as_str()).map(String::from);
    let said = said.unwrap_or_else(|| if input.is_null() { String::new() } else { input.to_string() });
    Some(if said.is_empty() { tool.to_string() } else { format!("{tool}: {}", one_line(&said, 400)) })
}

/// `relay result`: the answer of a task, optionally waiting for it.
pub async fn result(c: &Client, id: &str, wait: Option<u64>, as_json: bool) -> Result<()> {
    let v = c.call("task_result", json!({"task_id": id, "wait_s": wait})).await?;
    if as_json {
        return print_json(&v);
    }
    let state = s(&v["state"]);
    if matches!(state, "queued" | "running") {
        println!("{id} is still {state}: relay result {id} --wait 600");
        return Ok(());
    }
    let answer = answer_text(&v);
    if !answer.is_empty() {
        println!("{}", answer.trim_end());
    }
    if let Some(q) = question_of(&v) {
        println!("needs input: {q}");
    }
    if let Some(e) = v["error"].as_str() {
        println!("error: {e}");
    }
    let f = footer(&v);
    eprintln!("\n{state}{}", if f.is_empty() { String::new() } else { format!(" · {f}") });
    if state == "failed" {
        std::process::exit(1);
    }
    Ok(())
}

/// How long piped input may be silent when there is a prompt without it.
const INPUT_WAIT: Duration = Duration::from_secs(120);

/// The prompt: the arguments, plus whatever is piped in (`git diff | relay ask "review this"`).
/// A script or an agent often starts a command with an input that is open but never gets anything, nor ends. Next to a
/// prompt that is waited for only so long, and then it is an error: leaving it out could drop what a slow command
/// before the `|` still had to say. Without a prompt in the arguments the input is all there is, so it has no limit.
pub fn prompt_from(words: Vec<String>) -> Result<String> {
    use std::io::IsTerminal;
    let joined = words.join(" ");
    let args = if joined.trim() == "-" { "" } else { joined.trim() };
    let mut piped = String::new();
    if !std::io::stdin().is_terminal() {
        let wait = std::env::var("RELAY_INPUT_WAIT_S").ok().and_then(|s| s.parse().ok()).map_or(INPUT_WAIT, Duration::from_secs);
        piped = read_piped(std::io::stdin(), (!args.is_empty()).then_some(wait), || eprintln!("relay: waiting for the piped input to end (nothing to pipe? add `< /dev/null`, in PowerShell `$null |`)"))?;
    }
    combine_prompt(args, &piped)
}

/// All of `input`; an error when it is silent for `limit`. `note` is called once when nothing came for 3 seconds.
fn read_piped(mut input: impl std::io::Read + Send + 'static, limit: Option<Duration>, note: impl FnOnce()) -> Result<String> {
    use std::sync::mpsc::RecvTimeoutError::Timeout;
    let (tx, rx) = std::sync::mpsc::channel();
    // Left behind when the input stays silent: nothing can end a read of a pipe, but the process ends with the error.
    std::thread::spawn(move || {
        let mut buf = vec![0; 64 * 1024];
        loop {
            let r = match input.read(&mut buf) {
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                r => r.map(|n| buf[..n].to_vec()),
            };
            let last = r.as_ref().map_or(true, |b| b.is_empty());
            if tx.send(r).is_err() || last {
                return;
            }
        }
    });
    let mut all = Vec::new();
    let mut note = Some(note);
    let mut heard = std::time::Instant::now();
    loop {
        let quiet = heard.elapsed();
        if limit.is_some_and(|l| quiet >= l) {
            bail!("the piped input was silent for {} and didn't end, so nothing was asked. Nothing to pipe? Add `< /dev/null` (in PowerShell `$null |`)", duration(quiet.as_secs() as i64));
        }
        let first = Duration::from_secs(3).saturating_sub(quiet);
        let left = limit.map_or(Duration::from_secs(3600), |l| l - quiet);
        match rx.recv_timeout(if note.is_some() { left.min(first) } else { left }) {
            Ok(Ok(b)) if b.is_empty() => break,
            Ok(Ok(b)) => {
                all.extend(b);
                heard = std::time::Instant::now();
            }
            Ok(Err(e)) => return Err(e).context("can't read the piped input"),
            Err(Timeout) if heard.elapsed() >= Duration::from_secs(3) => {
                if let Some(n) = note.take() {
                    n();
                }
            }
            Err(Timeout) => {}
            Err(_) => bail!("can't read the piped input"),
        }
    }
    String::from_utf8(all).context("the piped input is not UTF-8 text")
}

pub fn combine_prompt(args: &str, piped: &str) -> Result<String> {
    match (args.is_empty(), piped.trim().is_empty()) {
        (true, true) => bail!("give a prompt: relay ask \"your question\" (or pipe it in)"),
        (false, true) => Ok(args.to_string()),
        (true, false) => Ok(piped.to_string()),
        (false, false) => Ok(format!("{args}\n\n{piped}")),
    }
}

pub fn print(v: &Value, as_json: bool, fmt: fn(&Value) -> String) -> Result<()> {
    if as_json {
        return print_json(v);
    }
    println!("{}", fmt(v));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(duration(5), "5s");
        assert_eq!(duration(65), "1m 05s");
        assert_eq!(duration(7380), "2h 03m");
        assert_eq!(duration(90000), "1d 1h");
        assert_eq!(duration(-3), "0s");
        assert_eq!(age(30), "now");
        assert_eq!(age(70700), "19h");
        assert_eq!(age(200000), "2d");
    }

    #[test]
    fn one_line_cuts() {
        assert_eq!(one_line("\n  hello world\nsecond", 50), "hello world");
        assert_eq!(one_line("abcdefgh", 5), "abcd…");
    }

    #[test]
    fn tables_align() {
        let t = table(&["A", "BB", "C"], &[vec!["xxx".into(), "y".into(), "z z".into()]]);
        assert_eq!(t, "A    BB  C\nxxx  y   z z");
    }

    #[test]
    fn providers_table() {
        let v = json!({"providers": [
            {"name": "claude", "reachable": true, "auth": {"state": "signed_in"}, "bench": [], "default_model": "sonnet", "queue": {"running": 1, "queued": 0}, "description": "Claude Code"},
            {"name": "ollama", "reachable": false, "auth": {"state": "not_applicable"}, "bench": [], "default_model": null, "queue": {}, "description": "Ollama"}
        ], "routes": {"code": {"chain": ["claude", "deepcode"]}}, "templates": []});
        let t = fmt_providers(&v);
        assert!(t.contains("claude    ready        sonnet  1 busy  Claude Code"), "{t}");
        assert!(t.contains("ollama    unreachable  -"), "{t}");
        assert!(t.contains("code         claude → deepcode"), "{t}");
    }

    #[test]
    fn footer_and_answer() {
        let v = json!({"answer": "hi", "provider": "claude", "model": "sonnet", "duration_ms": 1234, "tokens_in": 10, "tokens_out": 3,
                       "changes": {"added": ["a"], "modified": [], "deleted": []}, "skipped": [{"target": "deepcode", "reason": "x"}]});
        assert_eq!(answer_text(&v), "hi");
        assert_eq!(footer(&v), "claude · sonnet · 1.2s · 10 in / 3 out · files +1 ~0 -0 · skipped deepcode");
        assert_eq!(answer_text(&json!({"answer": null, "json": {"a": 1}})), "{\n  \"a\": 1\n}");
    }

    #[test]
    fn a_permission_question_says_what_for() {
        let q = |v: Value| question_of(&json!({"pending_question": v}));
        assert_eq!(q(json!({"tool": "Bash", "input": {"command": "rm -r build", "description": "x"}})).unwrap(), "Bash: rm -r build");
        assert_eq!(q(json!({"tool": "Edit", "input": {"old": "a"}})).unwrap(), "Edit: {\"old\":\"a\"}");
        assert_eq!(q(Value::Null), None);
        let t = fmt_status(&json!({"task_id": "t", "state": "needs_input", "context": {"pct": 41.6}, "pending_question": {"tool": "Bash", "input": {"command": "npm test"}}}));
        assert!(t.contains("Bash: npm test") && t.contains("42%"), "{t}");
    }

    #[test]
    fn prompts() {
        assert_eq!(combine_prompt("review this", "diff\n").unwrap(), "review this\n\ndiff\n");
        assert_eq!(combine_prompt("hi", "  \n").unwrap(), "hi");
        assert_eq!(combine_prompt("", "from pipe").unwrap(), "from pipe");
        assert!(combine_prompt("", "").is_err());
    }

    #[test]
    fn tool_error_message() {
        assert_eq!(ToolError(json!({"error": "no such task"})).to_string(), "no such task");
        assert_eq!(ToolError(json!("plain")).to_string(), "plain");
    }
}
