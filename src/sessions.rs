//! Sessions, transcripts, btw, steer, slash, handoff, usage, auto-compact (R3).
//! Session/transcript/usage formats come from small named parsers referenced
//! in provider files (`claude-jsonl`, `opencode-cli`, `deepcode-jsonl`,
//! `opencode-stats`) or the generic `files` source.

use crate::app::{App, Target};
use crate::features::Prepared;
use crate::provider::{Mode, Provider};
use crate::task_tools::{self, NewTask, RunTaskArgs, get_row, start_task, start_turn};
use crate::tasks::ACTIVE;
use crate::tools::{RelayServer, caller, parse_mode, to_json};
use axum::http::request::Parts;
use rmcp::{handler::server::tool::Extension, handler::server::wrapper::Parameters, schemars, tool, tool_router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, Serialize)]
pub struct SessionInfo {
    pub id: String,
    pub cwd: Option<String>,
    pub first_prompt: Option<String>,
    pub last_activity: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Msg {
    pub role: String,
    pub text: String,
}

fn home() -> PathBuf {
    dirs::home_dir().unwrap_or_default()
}

fn expand(p: &str) -> String {
    match p.strip_prefix("~/").or_else(|| p.strip_prefix("~\\")) {
        Some(rest) => home().join(rest).to_string_lossy().into_owned(),
        None => p.to_string(),
    }
}

/// Claude Code's config folder for this provider: its own `[env]
/// CLAUDE_CONFIG_DIR` (a profile such as claude-work), else Relay's
/// CLAUDE_CONFIG_DIR, else ~/.claude.
pub fn claude_dir_for(p: &Provider) -> PathBuf {
    if let Some(v) = p.env.get("CLAUDE_CONFIG_DIR") {
        // No path_map: Relay reads these files itself, on this PC.
        match crate::template::Vars::new(&Default::default()).subst(v) {
            Ok(s) if !s.trim().is_empty() => return PathBuf::from(expand(s.trim())),
            _ => {}
        }
    }
    crate::install::claude_dir()
}

/// Claude Code's projects folder for this provider.
pub fn claude_projects(p: &Provider) -> PathBuf {
    claude_dir_for(p).join("projects")
}

fn mtime(p: &Path) -> Option<chrono::DateTime<chrono::Utc>> {
    std::fs::metadata(p).ok()?.modified().ok().map(Into::into)
}

fn same_path(a: &str, b: &str) -> bool {
    let n = |s: &str| s.replace('/', "\\").trim_end_matches('\\').to_ascii_lowercase();
    n(a) == n(b)
}

fn short(s: &str, n: usize) -> String {
    let t: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.chars().count() > n { format!("{}…", t.chars().take(n).collect::<String>()) } else { t }
}

/// Text of a Claude-style message content (string or blocks).
fn content_text(c: &Value, with_tools: bool) -> String {
    match c {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|b| match b.get("type").and_then(|t| t.as_str()) {
                Some("text") => b.get("text").and_then(|t| t.as_str()).map(String::from),
                Some("tool_use") if with_tools => Some(format!("[tool: {}]", b.get("name").and_then(|n| n.as_str()).unwrap_or("?"))),
                Some("tool_result") if with_tools => Some("[tool result]".into()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn is_real_prompt(t: &str) -> bool {
    let t = t.trim();
    !t.is_empty() && !t.starts_with('<') && !t.starts_with("[tool result]") && !t.starts_with("Caveat:")
}

/// Scan a Claude-style session file: cwd (any early line), first real prompt.
fn scan_claude_file(f: &Path, id_field: Option<&str>, cwd_field: &str) -> Option<SessionInfo> {
    use std::io::BufRead;
    let file = std::fs::File::open(f).ok()?;
    let mut id = f.file_stem()?.to_string_lossy().to_string();
    let mut cwd = None;
    let mut first = None;
    for line in std::io::BufReader::new(file).lines().take(400).map_while(Result::ok) {
        let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
        if cwd.is_none() {
            cwd = v.get(cwd_field).and_then(|c| c.as_str()).map(String::from);
        }
        if let Some(fid) = id_field {
            if let Some(x) = v.get(fid).and_then(|x| x.as_str()) {
                id = x.to_string();
            }
        }
        if first.is_none() && v.get("type").and_then(|t| t.as_str()) == Some("user") && v.get("isMeta").is_none() {
            let t = content_text(v.pointer("/message/content").unwrap_or(&Value::Null), false);
            if is_real_prompt(&t) {
                first = Some(short(&t, 160));
            }
        }
        if cwd.is_some() && first.is_some() {
            break;
        }
    }
    Some(SessionInfo { id, cwd, first_prompt: first, last_activity: mtime(f).map(|t| t.to_rfc3339()), title: None })
}

fn glob_files(pattern: &str) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = glob::glob(&expand(pattern).replace('\\', "/")).map(|g| g.flatten().collect()).unwrap_or_default();
    files.sort_by_key(|f| std::cmp::Reverse(mtime(f)));
    files
}

async fn run_json(p: &Provider, argv: &[&str], cwd: &Path) -> Result<Value, String> {
    let argv: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
    let vars = crate::run::base_vars(p, None, cwd);
    let env = crate::run::provider_env(p, &vars).map_err(|e| format!("{e:#}"))?;
    let (ok, out, err) = crate::spawn::run_capture(&argv, cwd, &env, Duration::from_secs(60)).await.map_err(|e| format!("{e:#}"))?;
    if !ok && out.trim().is_empty() {
        return Err(err.lines().last().unwrap_or("command failed").to_string());
    }
    serde_json::from_str(out.trim()).map_err(|e| format!("not JSON: {e}"))
}

fn cli_name(p: &Provider) -> String {
    p.run.first().cloned().unwrap_or_default()
}

pub async fn list_sessions(p: &Provider, cwd: Option<&str>, limit: usize) -> Result<Vec<SessionInfo>, String> {
    let s = p.sessions.as_ref().ok_or_else(|| format!("not supported by {}", p.name))?;
    let keep = |x: &SessionInfo| cwd.is_none_or(|c| x.cwd.as_deref().is_some_and(|y| same_path(c, y)));
    let parser = s.parser.as_deref().unwrap_or(s.source.as_str());
    match parser {
        "claude-jsonl" => {
            let pat = claude_projects(p).join("*").join("*.jsonl");
            let mut out = vec![];
            for f in glob_files(&pat.to_string_lossy()) {
                if let Some(i) = scan_claude_file(&f, None, "cwd") {
                    if keep(&i) {
                        out.push(i);
                        if out.len() >= limit {
                            break;
                        }
                    }
                }
            }
            Ok(out)
        }
        "opencode-cli" => {
            let dir = cwd.map(PathBuf::from).unwrap_or_else(home);
            let v = run_json(p, &[&cli_name(p), "session", "list", "--format", "json"], &dir).await?;
            let to_time = |ms: Option<i64>| ms.and_then(|m| chrono::DateTime::from_timestamp_millis(m)).map(|t| t.to_rfc3339());
            Ok(v.as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .map(|x| SessionInfo {
                    id: x["id"].as_str().unwrap_or("").into(),
                    cwd: x["directory"].as_str().map(String::from),
                    first_prompt: None,
                    title: x["title"].as_str().map(String::from),
                    last_activity: to_time(x["updated"].as_i64()),
                })
                .filter(keep)
                .take(limit)
                .collect())
        }
        "deepcode-jsonl" => {
            let mut out = vec![];
            for f in glob_files("~/.deepcode/projects/*/*.jsonl") {
                let text = std::fs::read_to_string(&f).unwrap_or_default();
                let first = text
                    .lines()
                    .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                    .find(|v| v["role"] == "user")
                    .and_then(|v| v["content"].as_str().map(|s| short(s, 160)));
                out.push(SessionInfo {
                    id: f.file_stem().unwrap_or_default().to_string_lossy().into(),
                    cwd: None,
                    first_prompt: first,
                    last_activity: mtime(&f).map(|t| t.to_rfc3339()),
                    title: f.parent().and_then(|d| d.file_name()).map(|n| format!("project {}", n.to_string_lossy())),
                });
                if out.len() >= limit {
                    break;
                }
            }
            Ok(out)
        }
        "files" => {
            let pat = s.glob.as_deref().ok_or("[sessions] source = \"files\" needs `glob`")?;
            let id_field = s.id.as_deref().filter(|x| *x != "filename");
            let cwd_field = s.cwd.as_deref().unwrap_or("cwd");
            let mut out = vec![];
            for f in glob_files(pat) {
                if let Some(i) = scan_claude_file(&f, id_field, cwd_field) {
                    if keep(&i) {
                        out.push(i);
                        if out.len() >= limit {
                            break;
                        }
                    }
                }
            }
            Ok(out)
        }
        other => Err(format!("unknown sessions parser '{other}' (claude-jsonl, opencode-cli, deepcode-jsonl, files)")),
    }
}

fn find_file(pattern: &str, id: &str) -> Option<PathBuf> {
    glob_files(pattern).into_iter().find(|f| f.file_stem().is_some_and(|s| s.to_string_lossy() == id))
}

pub async fn load_transcript(p: &Provider, session: &str, cwd: Option<&str>) -> Result<Vec<Msg>, String> {
    let t = p.transcript.as_ref().ok_or_else(|| format!("transcript not supported by {}", p.name))?;
    let parser = t.parser.as_deref().unwrap_or(t.source.as_str());
    let claude_file = |f: PathBuf| -> Vec<Msg> {
        let text = std::fs::read_to_string(f).unwrap_or_default();
        text.lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter(|v| matches!(v["type"].as_str(), Some("user") | Some("assistant")) && v.get("isMeta").is_none())
            .filter_map(|v| {
                let text = content_text(v.pointer("/message/content").unwrap_or(&Value::Null), true);
                (!text.trim().is_empty()).then(|| Msg { role: v["type"].as_str().unwrap().into(), text })
            })
            .collect()
    };
    match parser {
        "claude-jsonl" | "files" => {
            let pat = match (parser, p.sessions.as_ref().and_then(|s| s.glob.clone())) {
                ("files", Some(g)) => g,
                _ => claude_projects(p).join("*").join("*.jsonl").to_string_lossy().into_owned(),
            };
            let f = find_file(&pat, session).ok_or_else(|| format!("no session file for {session}"))?;
            Ok(claude_file(f))
        }
        "opencode-cli" => {
            let dir = cwd.map(PathBuf::from).unwrap_or_else(home);
            let v = run_json(p, &[&cli_name(p), "session", "export", session], &dir).await?;
            Ok(v["messages"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .iter()
                .filter_map(|m| {
                    let role = m["type"].as_str().unwrap_or("").to_string();
                    let text = if role == "user" {
                        m["text"].as_str().unwrap_or("").to_string()
                    } else {
                        m["content"]
                            .as_array()
                            .map(|a| {
                                a.iter()
                                    .filter_map(|b| match b["type"].as_str() {
                                        Some("text") => b["text"].as_str().map(String::from),
                                        Some("tool") => Some(format!("[tool: {}]", b["name"].as_str().unwrap_or("?"))),
                                        _ => None,
                                    })
                                    .collect::<Vec<_>>()
                                    .join("\n")
                            })
                            .unwrap_or_default()
                    };
                    (!text.trim().is_empty()).then_some(Msg { role, text })
                })
                .collect())
        }
        "deepcode-jsonl" => {
            let f = find_file("~/.deepcode/projects/*/*.jsonl", session).ok_or_else(|| format!("no session file for {session}"))?;
            let text = std::fs::read_to_string(f).unwrap_or_default();
            Ok(text
                .lines()
                .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                .filter(|v| matches!(v["role"].as_str(), Some("user") | Some("assistant")))
                .map(|v| Msg { role: v["role"].as_str().unwrap().into(), text: v["content"].as_str().map(String::from).unwrap_or_else(|| v["content"].to_string()) })
                .collect())
        }
        other => Err(format!("unknown transcript parser '{other}'")),
    }
}

fn render(msgs: &[Msg], format: &str) -> Value {
    match format {
        "json" => json!(msgs),
        "md" => Value::String(msgs.iter().map(|m| format!("### {}\n\n{}\n", m.role, m.text)).collect::<Vec<_>>().join("\n")),
        _ => Value::String(msgs.iter().map(|m| format!("[{}] {}", m.role, m.text)).collect::<Vec<_>>().join("\n\n")),
    }
}

/// Transcript of a task: the provider's session if it has a parser, else Relay's turns.
pub async fn task_transcript(app: &App, row: &crate::tasks::TaskRow) -> Vec<Msg> {
    if let (Some(pn), Some(s)) = (&row.provider, &row.session) {
        if let Some(p) = app.config().providers.get(pn) {
            if let Ok(m) = load_transcript(p, s, Some(&row.cwd)).await {
                if !m.is_empty() {
                    return m;
                }
            }
        }
    }
    let mut out = vec![];
    for t in app.db.turns(&row.id).unwrap_or_default() {
        out.push(Msg { role: "user".into(), text: t.prompt.clone() });
        if let Some(a) = t.answer.filter(|a| !a.is_empty()) {
            out.push(Msg { role: "assistant".into(), text: a });
        } else if let Some(e) = t.error {
            out.push(Msg { role: "assistant".into(), text: format!("[failed: {e}]") });
        }
    }
    out
}

fn log_tail(app: &App, id: &str, n: usize) -> String {
    let data = std::fs::read(app.paths.task_dir(id).join("output.log")).unwrap_or_default();
    let s = String::from_utf8_lossy(&data[data.len().saturating_sub(n)..]).into_owned();
    s
}

// ---------- usage ----------

fn num(v: &Value) -> f64 {
    v.as_f64().unwrap_or(0.0)
}

fn fmt_n(n: f64) -> String {
    if n >= 1e6 { format!("{:.1}M", n / 1e6) } else if n >= 1e3 { format!("{:.1}k", n / 1e3) } else { format!("{n}") }
}

/// Normalize a provider's usage output to {plan, bars, rows, note}.
pub fn normalize_usage(parser: &str, out: &str) -> Value {
    let parsed: Option<Value> = serde_json::from_str(out.trim()).ok();
    match (parser, parsed) {
        ("opencode-stats", Some(j)) => {
            let mut rows = vec![
                json!(["sessions", j["sessions"]]),
                json!(["prompts", j["prompts"]]),
                json!(["tokens in", fmt_n(num(&j["tokens"]["input"]))]),
                json!(["tokens out", fmt_n(num(&j["tokens"]["output"]))]),
                json!(["cache read", fmt_n(num(&j["tokens"]["cache"]["read"]))]),
                json!(["cost", format!("${:.2}", num(&j["cost"]))]),
            ];
            let mut models: Vec<&Value> = j["models"].as_array().map(|a| a.iter().collect()).unwrap_or_default();
            models.sort_by(|a, b| num(&b["cost"]).partial_cmp(&num(&a["cost"])).unwrap_or(std::cmp::Ordering::Equal));
            for m in models.iter().take(6) {
                let name = format!("{}/{}", m["model"]["providerID"].as_str().unwrap_or("?"), m["model"]["id"].as_str().unwrap_or("?"));
                rows.push(json!([name, format!("{} steps, ${:.2}", m["steps"], num(&m["cost"]))]));
            }
            json!({"plan": null, "bars": [], "rows": rows, "note": "OpenCode's own totals (all time)"})
        }
        (_, Some(j)) => json!({"plan": null, "bars": [], "rows": [], "raw": j, "note": "raw output (no named parser)"}),
        (_, None) => json!({"plan": null, "bars": [], "rows": [], "raw": out.trim().chars().take(4000).collect::<String>(), "note": "not JSON"}),
    }
}

fn relay_usage(app: &App, provider: Option<&str>, days: i64) -> Value {
    let since = (chrono::Utc::now() - chrono::Duration::days(days)).to_rfc3339();
    let rows = app
        .db
        .with(|c| {
            let mut s = c.prepare(
                "SELECT provider, model, COUNT(*), SUM(ok), SUM(duration_ms), SUM(tokens_in), SUM(tokens_out)
                 FROM calls WHERE at >= ?1 AND (?2 IS NULL OR provider = ?2) GROUP BY provider, model ORDER BY COUNT(*) DESC",
            )?;
            let r = s.query_map(rusqlite::params![since, provider], |r| {
                Ok(json!({"provider": r.get::<_, String>(0)?, "model": r.get::<_, String>(1)?, "calls": r.get::<_, i64>(2)?,
                          "ok": r.get::<_, i64>(3)?, "duration_s": r.get::<_, i64>(4)? / 1000,
                          "tokens_in": r.get::<_, i64>(5)?, "tokens_out": r.get::<_, i64>(6)?}))
            })?;
            r.collect::<rusqlite::Result<Vec<_>>>()
        })
        .unwrap_or_default();
    json!({"days": days, "by_model": rows})
}

// ---------- auto-compact ----------

/// After a turn: compact the session when the context is over the threshold.
/// Returns true when a compact turn was started (it finishes the task itself).
pub async fn maybe_auto_compact(app: &Arc<App>, task: &str) -> bool {
    let Ok(Some(row)) = app.db.task_get(task) else { return false };
    if !row.auto_compact {
        return false;
    }
    let cfg = app.config();
    let Some(p) = row.provider.as_ref().and_then(|n| cfg.providers.get(n).cloned()) else { return false };
    let (Some(cmd), Some(_)) = (p.context.as_ref().and_then(|c| c.compact.clone()), p.slash.as_ref()) else { return false };
    let turns = app.db.turns(task).unwrap_or_default();
    if turns.last().is_some_and(|t| t.kind == "compact") {
        return false;
    }
    let used = turns.iter().rev().find_map(|t| t.context).unwrap_or(0) as f64;
    let Some(window) = p.context_window(row.model.as_deref()) else { return false };
    if window == 0 || used / window as f64 * 100.0 < cfg.relay.auto_compact_pct as f64 {
        return false;
    }
    let mut row = row;
    row.state = "done".into();
    start_turn(app, &row, cmd, "compact").is_ok()
}

// ---------- tools ----------

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct SessionsArgs {
    pub provider: String,
    /// Only sessions started in this folder.
    pub cwd: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ResumeArgs {
    pub provider: String,
    pub session: String,
    pub prompt: String,
    /// Folder to run in (default: the session's own folder).
    pub cwd: Option<String>,
    pub mode: Option<String>,
    /// false = no Windows toast for this task.
    pub notify: Option<bool>,
    #[serde(flatten)]
    pub own: crate::brought::Own,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct TranscriptArgs {
    pub task_id: Option<String>,
    pub provider: Option<String>,
    pub session: Option<String>,
    /// text (default) | md | json
    pub format: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct BtwArgs {
    pub task_id: String,
    pub question: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct SteerArgs {
    pub task_id: String,
    pub message: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct SlashArgs {
    pub task_id: String,
    /// e.g. /compact
    pub command: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct HandoffArgs {
    pub task_id: String,
    /// Target provider (with optional model), or `route`.
    pub provider: Option<String>,
    pub model: Option<String>,
    pub route: Option<String>,
    /// What the new agent should do next (default: finish the task).
    pub prompt: Option<String>,
    pub mode: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct UsageArgs {
    pub provider: Option<String>,
    /// Days of Relay's own call log (default 7).
    pub days: Option<i64>,
}

#[tool_router(router = session_router, vis = "pub")]
impl RelayServer {
    #[tool(description = "Past sessions of a provider, including ones started in a terminal: id, cwd, first prompt, last activity.")]
    async fn sessions(&self, Parameters(a): Parameters<SessionsArgs>) -> Result<String, String> {
        let p = self.app.config().provider(&a.provider)?;
        to_json(list_sessions(&p, a.cwd.as_deref(), a.limit.unwrap_or(20)).await?)
    }

    #[tool(description = "Adopt an existing session (e.g. one started in a terminal) as a Relay task and send it a prompt. Returns task_id.")]
    async fn resume_session(&self, Parameters(a): Parameters<ResumeArgs>, Extension(parts): Extension<Parts>) -> Result<String, String> {
        let p = self.app.config().provider(&a.provider)?;
        if p.resume.is_none() {
            return Err(format!("{} has no [resume] section", p.name));
        }
        let cwd = match a.cwd.clone() {
            Some(c) => c,
            None => list_sessions(&p, None, 500)
                .await
                .ok()
                .and_then(|l| l.into_iter().find(|s| s.id == a.session))
                .and_then(|s| s.cwd)
                .ok_or("give `cwd`: the session's folder isn't known")?,
        };
        let args = RunTaskArgs { prompt: a.prompt, cwd, provider: Some(a.provider), mode: a.mode, notify: a.notify, own: a.own, ..Default::default() };
        to_json(start_task(&self.app, NewTask { args, caller: caller(&parts), resume_session: Some(a.session), adopted: true, ..Default::default() }).await?)
    }

    #[tool(description = "The conversation of a task, or of a provider session. format: text (default), md or json.")]
    async fn transcript(&self, Parameters(a): Parameters<TranscriptArgs>) -> Result<String, String> {
        let fmt = a.format.as_deref().unwrap_or("text");
        let msgs = match (&a.task_id, &a.provider, &a.session) {
            (Some(id), _, _) => task_transcript(&self.app, &get_row(&self.app, id)?).await,
            (None, Some(p), Some(s)) => load_transcript(&*self.app.config().provider(p)?, s, None).await?,
            _ => return Err("give task_id, or provider and session".into()),
        };
        match render(&msgs, fmt) {
            Value::String(s) => Ok(s),
            v => to_json(v),
        }
    }

    #[tool(description = "Side question about a task without disturbing it: answered from a forked session (or from the task's output when the provider can't fork).")]
    async fn btw(&self, Parameters(a): Parameters<BtwArgs>) -> Result<String, String> {
        let row = get_row(&self.app, &a.task_id)?;
        let cfg = self.app.config();
        let p = row.provider.as_ref().and_then(|n| cfg.providers.get(n).cloned());
        let cwd = PathBuf::from(&row.cwd);
        // It may do no more than the task; what the task's caller lets it reach is the task's.
        let limits = crate::brought::of(&self.app, &row.id).0.limits();
        if let (Some(p), Some(session)) = (p.clone(), row.session.clone()) {
            if let Some(b) = &p.btw {
                let mut choice = crate::perms::resolve(&p, Some(Mode::Readonly)).or_else(|_| crate::perms::resolve(&p, None))?;
                choice.args.extend(b.args.iter().cloned());
                let mut prep = Prepared::none();
                prep.own = limits.clone();
                prep.own.supports(&p, choice.mode)?;
                let t = Target { provider: p.clone(), model: row.model.clone() };
                let out = self.one_shot_vars(&t, &choice, a.question.clone(), cwd, vec![("session".into(), session)], &prep).await;
                return match out.failure {
                    None => to_json(json!({"answer": out.answer, "via": "forked session", "provider": p.name})),
                    Some(f) => Err(format!("{}: {}", f.kind.name(), f.message)),
                };
            }
        }
        let first = self.app.db.turns(&row.id).unwrap_or_default().first().map(|t| t.prompt.clone()).unwrap_or_default();
        let prompt = format!(
            "Another agent is working on this task:\n{first}\n\nIts latest output:\n{}\n\nAnswer this side question about it briefly:\n{}",
            log_tail(&self.app, &row.id, 6000),
            a.question
        );
        let ask = crate::tools::AskArgs {
            prompt,
            provider: p.as_ref().map(|p| p.name.clone()),
            model: if p.is_some() { row.model.clone() } else { None },
            route: None,
            cwd: Some(row.cwd.clone()),
            mode: Some("readonly".into()),
            attachments: None,
            schema: None,
            stream: None,
            session: None,
            agents: None,
            events: None,
            btw: None,
            team: None, conversation: None, questions: None, isolate: None, job: None, own: limits.clone(),
        };
        let (r, _) = match self.ask_inner(ask).await {
            Ok(x) => x,
            Err(_) => {
                let ask = crate::tools::AskArgs { prompt: a.question.clone(), provider: None, model: None, route: Some(cfg.relay.summary_route.clone()), cwd: None, mode: None, attachments: None, schema: None, stream: None, session: None, agents: None, events: None, btw: None, team: None, conversation: None, questions: None, isolate: None, job: None, own: Default::default() };
                self.ask_inner(ask).await?
            }
        };
        to_json(json!({"answer": r.outcome.answer, "via": "fresh ask with the task's output", "provider": r.provider}))
    }

    #[tool(description = "Send a message into a running task (delivered mid-turn when the provider supports it, otherwise queued for the next continue_task).")]
    async fn steer(&self, Parameters(a): Parameters<SteerArgs>, Extension(parts): Extension<Parts>) -> Result<String, String> {
        let row = get_row(&self.app, &a.task_id)?;
        let from = caller(&parts).ok_or("no key")?;
        // From an agent it is a message, with its sender on it: only a client's words may look like the user's.
        if from.task_id.is_some() {
            let d = crate::team::send(&self.app, &from, &row.id, &a.message, true)?;
            return to_json(json!({"task_id": row.id, "delivered": d.word()}));
        }
        let now = crate::team::typed(&self.app, &row.id, &from.name, &a.message)?;
        to_json(json!({"task_id": row.id, "delivered": if now { "now" } else { "queued for the next continue_task" }}))
    }

    #[tool(description = "Run a slash command (/compact, /clear ...) in a task's session, where the provider supports it.")]
    async fn slash(&self, Parameters(a): Parameters<SlashArgs>) -> Result<String, String> {
        let row = get_row(&self.app, &a.task_id)?;
        let p = self.app.config().provider(row.provider.as_deref().ok_or("task never ran")?)?;
        if p.slash.as_ref().map(|s| s.mode.as_str()) != Some("prompt") {
            return Err(format!("slash commands are not supported by {}", p.name));
        }
        if !a.command.starts_with('/') {
            return Err("a slash command starts with /".into());
        }
        let n = start_turn(&self.app, &row, a.command.clone(), "slash")?;
        to_json(json!({"task_id": row.id, "turn": n, "state": "queued", "note": "follow with task_result"}))
    }

    #[tool(description = "Continue a task on another provider/model/route: Relay summarizes the old transcript and changes, then starts a new task in the same folder.")]
    async fn handoff(&self, Parameters(a): Parameters<HandoffArgs>, Extension(parts): Extension<Parts>) -> Result<String, String> {
        let row = get_row(&self.app, &a.task_id)?;
        if ACTIVE.contains(&row.state.as_str()) {
            return Err(format!("task is {}; cancel it first", row.state));
        }
        let msgs = task_transcript(&self.app, &row).await;
        let mut text = render(&msgs, "text").as_str().unwrap_or("").to_string();
        if text.len() > 40_000 {
            let mut i = text.len() - 40_000;
            while !text.is_char_boundary(i) {
                i += 1;
            }
            text = format!("[...earlier part cut...]\n{}", &text[i..]);
        }
        let turns = self.app.db.turns(&row.id).unwrap_or_default();
        let changes = task_tools::changes_of(&row, &turns, true, false).ok();
        let files = changes
            .as_ref()
            .map(|c| format!("added: {:?}\nmodified: {:?}\ndeleted: {:?}", c.added, c.modified, c.deleted))
            .unwrap_or_else(|| "(unknown)".into());
        let cfg = self.app.config();
        let ask = crate::tools::AskArgs {
            prompt: format!(
                "Summarize this agent session for another agent who will continue it: the goal, what was done, the current state, open problems and next steps. Under 300 words.\n\n{text}"
            ),
            provider: None,
            model: None,
            route: Some(cfg.relay.summary_route.clone()),
            cwd: None,
            mode: None,
            attachments: None,
            schema: None,
            stream: None,
            session: None,
            agents: None,
            events: None,
            btw: None,
            team: None, conversation: None, questions: None, isolate: None, job: None, own: Default::default(),
        };
        let (summary, via) = match self.ask_inner(ask).await {
            Ok((r, _)) if r.outcome.ok() => (r.outcome.answer, format!("{} ({})", r.provider, r.model.unwrap_or_default())),
            _ => (text.chars().rev().take(6000).collect::<Vec<_>>().into_iter().rev().collect(), "raw transcript tail (summary failed)".into()),
        };
        let next = a.prompt.clone().unwrap_or_else(|| "Continue and finish the task.".into());
        let prompt = format!(
            "You are taking over a task another agent ({} {}) started in this folder.\n\nSummary of its session:\n{summary}\n\nFiles it changed so far:\n{files}\n\nNext: {next}",
            row.provider.clone().unwrap_or_default(),
            row.model.clone().unwrap_or_default()
        );
        let args = RunTaskArgs {
            prompt,
            cwd: row.cwd.clone(),
            provider: a.provider,
            model: a.model,
            route: a.route,
            mode: a.mode.or(row.mode_req.clone()),
            notify: Some(row.notify),
            // The same work goes on, with what its caller brought.
            own: match caller(&parts).and_then(|c| c.task_id) {
                Some(agent) => crate::brought::of(&self.app, &row.id).0.handed_on().within(&crate::brought::of(&self.app, &agent).0),
                None => crate::brought::of(&self.app, &row.id).0.handed_on(),
            },
            ..Default::default()
        };
        parse_mode(args.mode.as_deref())?;
        let own = Some(args.own.clone());
        let mut r = start_task(&self.app, NewTask { own, args, caller: caller(&parts), resume_session: None, adopted: false, parent_override: Some(row.id.clone()), ..Default::default() }).await?;
        r["handoff_from"] = json!(row.id);
        r["summary_by"] = json!(via);
        if row.worktree.is_some() {
            r["note"] = json!(format!("runs in {}'s worktree; merge or discard with task {}", row.id, row.id));
        }
        to_json(r)
    }

    #[tool(description = "Usage: each provider's own report (normalized {plan, bars, rows, note}) plus Relay's per-call log (calls, duration, tokens).")]
    async fn usage(&self, Parameters(a): Parameters<UsageArgs>) -> Result<String, String> {
        let cfg = self.app.config();
        let list: Vec<Arc<Provider>> = match &a.provider {
            Some(n) => vec![cfg.provider(n)?],
            None => cfg.providers.values().cloned().collect(),
        };
        let mut reports = vec![];
        for p in list {
            let Some(u) = &p.usage else { continue };
            let vars = crate::run::base_vars(&p, None, &std::env::temp_dir());
            let report = match vars.subst_all(&u.run) {
                Ok(argv) => {
                    let env = crate::run::provider_env(&p, &vars).unwrap_or_default();
                    match crate::spawn::run_capture(&argv, &std::env::temp_dir(), &env, Duration::from_secs(60)).await {
                        Ok((_, out, err)) => normalize_usage(u.parse.as_deref().unwrap_or("json"), if out.trim().is_empty() { &err } else { &out }),
                        Err(e) => json!({"error": format!("{e:#}")}),
                    }
                }
                Err(e) => json!({"error": e.to_string()}),
            };
            reports.push(json!({"provider": p.name, "report": report}));
        }
        to_json(json!({"providers": reports, "relay": relay_usage(&self.app, a.provider.as_deref(), a.days.unwrap_or(7))}))
    }
}

impl RelayServer {
    /// one_shot with extra placeholder values (btw's {session}).
    pub async fn one_shot_vars(
        &self,
        t: &Target,
        choice: &crate::perms::ModeChoice,
        prompt: String,
        cwd: PathBuf,
        vars: Vec<(String, String)>,
        prep: &Prepared,
    ) -> crate::run::Outcome {
        let p = prep.own.leave_out(&t.provider, choice.mode);
        let work = self.app.paths.tasks().join(format!("btw-{}", uuid::Uuid::new_v4().simple()));
        let (mut section, mut env) = (choice.args.clone(), Default::default());
        if let Err(e) = prep.own.apply(&p, choice.mode, &work, &mut section, &mut env) {
            return crate::run::Outcome::fail(crate::run::FailKind::Config, e);
        }
        let req = crate::run::RunRequest {
            provider: p.clone(),
            model: t.model.clone(),
            prompt,
            cwd,
            section_args: section,
            vars,
            extra_blocks: vec![],
            env,
            work_dir: work.clone(),
            timeout: Duration::from_secs(p.timeout_s.min(900)),
            structured_spec: prep.structured_spec(&p),
            host_dir: None,
            meta: serde_json::Value::Null,
        };
        let out = crate::run::run(req, crate::run::RunControl::default()).await;
        let _ = std::fs::remove_dir_all(&work);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_folder_follows_the_provider_profile() {
        let mut p = Provider { name: "claude-work".into(), ..Default::default() };
        p.env.insert("CLAUDE_CONFIG_DIR".into(), "{home}/.claude-work".into());
        assert_eq!(claude_projects(&p), home().join(".claude-work").join("projects"));
        p.env.insert("CLAUDE_CONFIG_DIR".into(), "~/.claude-ultra".into());
        assert_eq!(claude_dir_for(&p), home().join(".claude-ultra"));
        // No profile: Relay's own folder, as before.
        p.env.clear();
        assert_eq!(claude_dir_for(&p), crate::install::claude_dir());
    }
}
