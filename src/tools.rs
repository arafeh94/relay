//! MCP tools: providers and models, `ask` (R1).

use crate::app::{App, ExecResult, Target};
use crate::perms::ModeChoice;
use crate::provider::{self, Mode};
use crate::run::{self, RunControl, RunRequest};
use crate::server::Caller;
use axum::http::request::Parts;
use rmcp::{
    ServerHandler,
    handler::server::{router::tool::ToolRouter, tool::Extension, wrapper::Parameters},
    model::{ProgressNotificationParam, ServerCapabilities, ServerConfig},
    service::{RequestContext, RoleServer},
    schemars, tool, tool_handler, tool_router,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone)]
pub struct RelayServer {
    pub app: Arc<App>,
    tool_router: ToolRouter<Self>,
}

pub fn to_json(v: impl Serialize) -> Result<String, String> {
    serde_json::to_string_pretty(&v).map_err(|e| e.to_string())
}

/// First line of a version command, or a `version` field when it prints JSON.
pub fn version_line(s: &str) -> String {
    if let Ok(v) = serde_json::from_str::<Value>(s.trim()) {
        for path in ["/version", "/data/version"] {
            if let Some(x) = v.pointer(path).and_then(|x| x.as_str()) {
                return x.to_string();
            }
        }
    }
    s.lines().next().unwrap_or("").trim().to_string()
}

pub fn caller(parts: &Parts) -> Option<Caller> {
    parts.extensions.get::<Caller>().cloned()
}

pub fn parse_mode(m: Option<&str>) -> Result<Option<Mode>, String> {
    m.map(Mode::parse).transpose().map_err(|e| e.to_string())
}

#[derive(Debug, Deserialize, schemars::JsonSchema, Default)]
pub struct ProviderOpt {
    /// Provider name; omit for all providers.
    pub provider: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ModelsArgs {
    /// Provider name; omit for all providers.
    pub provider: Option<String>,
    /// Re-discover now instead of using the cached list.
    pub refresh: Option<bool>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ProviderArg {
    /// Provider name.
    pub provider: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct UnbenchArgs {
    /// Provider name.
    pub provider: String,
    /// Only this model (default: every bench entry of the provider).
    pub model: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct SaveArgs {
    /// Provider name (the file is saved as providers\<name>.toml).
    pub name: String,
    /// The provider file's TOML text.
    pub toml: String,
}

/// An image or file on this PC by its `path`, or a picture itself: `data` and `media_type`.
#[derive(Debug, Deserialize, schemars::JsonSchema, Clone, Default)]
#[serde(default)]
pub struct Attachment {
    /// Path of an image or file on this PC.
    pub path: Option<String>,
    /// Instead of `path`: a picture's bytes in base64. At most 5 of them, 5 MB
    /// each and 10 MB together. Only for a plain `ask`.
    pub data: Option<String>,
    /// With `data`: image/png, image/jpeg, image/gif or image/webp.
    pub media_type: Option<String>,
}

impl Attachment {
    /// The paths of what a task is given: it is kept with the task, so it has to be a file.
    pub fn paths(all: &[Attachment]) -> Result<Vec<String>, String> {
        all.iter().map(|a| a.path.clone().filter(|_| a.data.is_none()).ok_or_else(|| "an attachment's `data` is only for a plain `ask`; give a `path`".to_string())).collect()
    }
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct AskArgs {
    /// The question or instruction.
    pub prompt: String,
    /// Provider to use (with optional model). Give this or `route`.
    pub provider: Option<String>,
    /// Model for `provider`.
    pub model: Option<String>,
    /// Named fallback chain from routes.toml (default: relay.toml default_route).
    pub route: Option<String>,
    /// Working directory (default: an empty scratch folder).
    pub cwd: Option<String>,
    /// answer | readonly | ask | auto | allow. Default: the provider's auto,
    /// else allow. "answer" is for text you don't trust: the model has no
    /// tools, files, MCP servers or user instructions and can only write text
    /// back. Needs a provider with the feature "answer"; without `cwd`,
    /// `session`, `btw`, `agents`, `team`, `questions`, `isolate` and `job`.
    pub mode: Option<String>,
    /// Images or files to include.
    pub attachments: Option<Vec<Attachment>>,
    /// JSON Schema the answer must match; the result is validated JSON.
    pub schema: Option<Value>,
    /// Send the answer's text while it is written, as MCP progress
    /// notifications on this call's progress token. Default false.
    pub stream: Option<bool>,
    /// Carry on this session (the `session` of an earlier ask's result)
    /// instead of starting a new one. Needs its `provider`, and the same `cwd`.
    pub session: Option<String>,
    /// How many agents the model may have at once for parts of the work: its
    /// CLI starts them, on its own judgment. 0 = none. Default: as the
    /// provider's file has it. Needs a provider with an `[agents]` section
    /// (feature "agents"); the result's `agents` is null when it has none.
    pub agents: Option<u32>,
    /// With `stream`: also what happens around the text, as messages marked
    /// with a leading U+001D and one JSON object each: {"session"} as soon as
    /// it is known, {"said"} while it works, {"agent"} for each agent's
    /// start, steps and report. Default false.
    pub events: Option<bool>,
    /// A side question about this session (its id, instead of `session`):
    /// answered from a copy of it as it is now, even while it works, and the
    /// session itself stays as it was. Needs its `provider`, the same `cwd`,
    /// and a `[btw]` section in the provider's file (feature "btw").
    pub btw: Option<String>,
    /// Named agents this ask may use, each with a role and a provider and
    /// model of its own: the model leads them, giving out parts of the work.
    /// Takes the place of `agents`. Needs a provider with the feature
    /// "named_agents"; another one runs as `agents` says. With `events` their
    /// start also has `name`, `role`, `provider` and `model`.
    pub team: Option<Vec<crate::named::Member>>,
    /// With `team`: your own id for the conversation this ask belongs to. An
    /// agent that worked in an earlier ask with the same id goes on knowing
    /// what it did, for 55 minutes and while there is room in its session.
    pub conversation: Option<String>,
    /// You answer permission questions while it runs: with `stream` and
    /// `events` each comes as {"question": {tool, input}, "task"} (and
    /// "agent", when a named agent asks), answered with `respond` and that
    /// task's id. Default false: what isn't allowed is refused.
    pub questions: Option<bool>,
    /// With `team`, in a git repo: agents that edit each work in their own
    /// copy of the folder, uncommitted work included, and what they change is
    /// merged back as each finishes. Default false: all in the same folder.
    pub isolate: Option<bool>,
    /// Run it as a job: a Relay restart, or losing this call, doesn't end it.
    /// An id of your own for it (8 to 40 letters, digits and dashes, new each
    /// time): "ask-<id>" is its task, the first event says so ({"job"}), and
    /// `cancel` with that ends it. Asked again with the same id, it isn't
    /// started twice: the call goes on with it, from its start, as `follow`
    /// does. Not with `btw`.
    pub job: Option<String>,
    #[serde(flatten)]
    pub own: crate::brought::Own,
}

impl AskArgs {
    /// Its mode; for "answer", also that nothing else in it would give the model more than its prompt.
    fn checked_mode(&self) -> Result<Option<Mode>, String> {
        if !self.mode.as_deref().is_some_and(|m| m.trim().eq_ignore_ascii_case(Mode::Answer.as_str())) {
            return parse_mode(self.mode.as_deref());
        }
        let yes = |b: Option<bool>| b == Some(true);
        let more = [
            ("cwd", self.cwd.is_some()),
            ("session", self.session.is_some()),
            ("btw", self.btw.is_some()),
            ("agents", self.agents.is_some_and(|n| n > 0)),
            ("team", self.team.as_ref().is_some_and(|t| !t.is_empty())),
            ("questions", yes(self.questions)),
            ("isolate", yes(self.isolate)),
            ("job", self.job.is_some()),
            ("mcp_servers", self.own.mcp_servers.as_ref().is_some_and(|s| !s.is_empty())),
        ];
        match more.iter().find(|(_, given)| *given) {
            Some((name, _)) => Err(format!("mode \"answer\" can't be used with `{name}`")),
            None => Ok(Some(Mode::Answer)),
        }
    }

    /// What a key that may only ask in mode "answer" can ask: that mode is its default and its only one, and it
    /// attaches pictures by their data: the files of this PC aren't its to read.
    fn answer_only(mut self) -> Result<AskArgs, String> {
        self.mode.get_or_insert_with(|| Mode::Answer.as_str().into());
        if self.checked_mode()? != Some(Mode::Answer) {
            return Err("this key may only ask in mode \"answer\"".into());
        }
        if self.attachments.iter().flatten().any(|a| a.path.is_some()) {
            return Err("this key can't attach files of this PC; give a picture's `data` and `media_type`".into());
        }
        Ok(self)
    }
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct FollowArgs {
    /// The `job` id an ask gave.
    pub job: String,
    /// As in `ask`.
    pub stream: Option<bool>,
    pub events: Option<bool>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct StopAgentArgs {
    /// The agent's (or the command's) id, as the ask's events have it.
    pub agent: String,
}

/// How one running agent is stopped: whose ask it helps, that ask's line to its CLI, and what the CLI calls it.
pub struct AgentStop {
    by: Option<String>,
    lines: tokio::sync::broadcast::Sender<String>,
    task: String,
}

/// The agents and commands of one ask that can be stopped, known to `stop_agent` while they run; gone with the ask.
pub struct Stops {
    app: Arc<App>,
    by: Option<String>,
    lines: tokio::sync::broadcast::Sender<String>,
    ids: std::sync::Mutex<Vec<String>>,
}

impl Stops {
    pub fn new(app: &Arc<App>, by: Option<String>) -> Stops {
        Stops { app: app.clone(), by, lines: tokio::sync::broadcast::channel(16).0, ids: Default::default() }
    }

    /// What its CLI is told, to subscribe to.
    pub fn lines(&self) -> tokio::sync::broadcast::Sender<String> {
        self.lines.clone()
    }

    pub fn on_agent(&self, event: &str) {
        let Ok(ev) = serde_json::from_str::<Value>(event) else { return };
        // One of the ask's team is a task of its own, stopped as that.
        let Some(id) = ev["agent"].as_str().or(ev["command"].as_str()).filter(|id| !crate::named::is_ask(id)) else { return };
        if let Some(task) = ev["stop"].as_str() {
            self.ids.lock().unwrap().push(id.into());
            self.app.agent_stops.lock().unwrap().insert(id.into(), AgentStop { by: self.by.clone(), lines: self.lines.clone(), task: task.into() });
        } else if ev["state"].is_string() {
            self.app.agent_stops.lock().unwrap().remove(id);
        }
    }
}

impl Drop for Stops {
    fn drop(&mut self) {
        let mut all = self.app.agent_stops.lock().unwrap();
        for id in self.ids.lock().unwrap().iter() {
            all.remove(id);
        }
    }
}

/// Is the provider's CLI on this PC? Uninstalled, it's left out of the lists; its file stays for when it's back.
fn here(p: &provider::Provider) -> bool {
    p.is_builtin_runner() || p.run.first().is_none_or(|c| crate::spawn::installed(c))
}

/// More at once than this is no use to anyone.
pub const MOST_AGENTS: u32 = 32;

/// A question while it is being answered.
struct Asking(Arc<App>, uuid::Uuid);

impl Asking {
    fn new(app: &Arc<App>, on: Option<&str>, by: Option<&str>) -> Asking {
        let id = uuid::Uuid::new_v4();
        app.asks.lock().unwrap().insert(id, format!("a question to {} from {}", on.unwrap_or("the default route"), by.unwrap_or("Relay itself")));
        Asking(app.clone(), id)
    }
}

impl Drop for Asking {
    fn drop(&mut self) {
        self.0.asks.lock().unwrap().remove(&self.1);
    }
}

/// A session id goes into a command line: only what the CLIs' ids are made of.
pub fn session_ok(s: &str) -> bool {
    !s.is_empty() && s.len() <= 200 && !s.starts_with('-') && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_.:".contains(c))
}

/// What an ask sends while it runs. stream=true: the answer's text as it arrives, as progress notifications (message =
/// new text, progress = bytes so far). Asked for explicitly: some clients (rmcp) put a progress token on every call.
/// What the agent does meanwhile comes the same way, one notification a step, its message marked with a leading U+001E
/// ("\u{1e}Reading src/app.rs") at the text's position so far; with `events`, U+001D and JSON for the rest.
struct Progress {
    tell: run::LogSink,
    /// Everything was sent, once `tell` is dropped.
    done: tokio::task::JoinHandle<()>,
}

impl Progress {
    fn new(stream: bool, events: bool, ctx: &RequestContext<RoleServer>) -> Option<Progress> {
        let token = if stream { ctx.meta.get_progress_token() } else { None }?;
        let peer = ctx.peer.clone();
        let (step_peer, step_token) = (peer.clone(), token.clone());
        let (b, done) = crate::stream::batcher(move |c: crate::stream::Chunk| {
            let (peer, token) = (peer.clone(), token.clone());
            async move {
                let _ = peer.notify_progress(ProgressNotificationParam::new(token, c.next as f64).with_message(c.text)).await;
            }
        });
        let count = crate::stream::Counter::new(b);
        // The rest in the order it happened.
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(u64, String)>();
        let marked = tokio::spawn(async move {
            while let Some((at, msg)) = rx.recv().await {
                let _ = step_peer.notify_progress(ProgressNotificationParam::new(step_token.clone(), at as f64).with_message(msg)).await;
            }
        });
        let tell = Arc::new(move |stream: &str, text: &str| {
            let msg = match stream {
                "text" => return count.push(text),
                "step" if events => format!("\u{1e}{text}"),
                "step" | "agent-step" if !events => format!("\u{1e}{}", run::plain_step(text)),
                "agent" | "command" if events => format!("\u{1d}{text}"),
                "said" | "session" | "job" if events => format!("\u{1d}{}", json!({stream: text})),
                _ => return,
            };
            let _ = tx.send((count.pos(), msg));
        });
        Some(Progress {
            tell,
            done: tokio::spawn(async move {
                let _ = done.await;
                let _ = marked.await;
            }),
        })
    }
}

impl RelayServer {
    /// The only tools this caller has; None: all of them.
    fn only(&self, ctx: &RequestContext<RoleServer>) -> Option<&'static [&'static str]> {
        if self.key_only_answers(ctx) { Some(&["ask"]) } else { crate::named::tools_for(&self.app, ctx.extensions.get::<Parts>()) }
    }

    fn key_only_answers(&self, ctx: &RequestContext<RoleServer>) -> bool {
        ctx.extensions.get::<Parts>().and_then(caller).is_some_and(|c| c.only_answers())
    }

    fn has_agents(&self, provider: &str) -> bool {
        self.app.config().providers.get(provider).is_some_and(|p| p.agents.is_some())
    }

    async fn follow_job(&self, id: &str, progress: Option<Progress>, gone: tokio_util::sync::CancellationToken, wanted: Option<u32>) -> Result<String, String> {
        let mut v = match progress {
            None => crate::jobs::follow(&self.app, id, gone, |_, _| {}).await?,
            Some(p) => {
                (p.tell)("job", id);
                let tell = p.tell;
                let r = crate::jobs::follow(&self.app, id, gone, move |k, t| tell(k, t)).await;
                let _ = tokio::time::timeout(Duration::from_secs(2), p.done).await;
                r?
            }
        };
        v["agents"] = json!(wanted.filter(|_| v["provider"].as_str().is_some_and(|p| self.has_agents(p))));
        if v["error"].is_null() { to_json(v) } else { Err(to_json(v)?) }
    }

    pub fn new(app: Arc<App>) -> Self {
        RelayServer { app, tool_router: Self::core_router() + Self::task_router() + Self::session_router() + Self::extra_router() + Self::team_router() + Self::named_router() }
    }

    /// One plain provider call (used by `ask`, `btw` fallbacks, summaries, provider_test).
    pub async fn one_shot(
        &self,
        t: &Target,
        choice: &ModeChoice,
        prompt: String,
        cwd: std::path::PathBuf,
        timeout: Option<Duration>,
        prep: &crate::features::Prepared,
        live: run::Live,
    ) -> run::Outcome {
        let p = prep.own.leave_out(&t.provider, choice.mode);
        let work = self.app.paths.tasks().join(format!("ask-{}", uuid::Uuid::new_v4().simple()));
        let mut section = choice.args.clone();
        let (mut vars, mut env) = (live.vars, live.env);
        if let Err(e) = prep.own.apply(&p, choice.mode, &work, &mut section, &mut env) {
            return run::Outcome::fail(run::FailKind::Config, e);
        }
        let (prompt, blocks) = match prep.apply(&p, &prompt, &work, &mut section, &mut vars) {
            Ok(x) => x,
            Err(e) => return run::Outcome::fail(run::FailKind::Config, e),
        };
        let cwd = if prep.in_work(&p) { work.clone() } else { cwd };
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
            timeout: timeout.unwrap_or(Duration::from_secs(p.timeout_s)),
            structured_spec: prep.structured_spec(&p),
            host_dir: None,
            meta: serde_json::Value::Null,
        };
        let mut out = run::run(req, RunControl { log: live.log, cancel: live.cancel, on_session: live.on_session, lines: live.lines, extend: live.extend, ..Default::default() }).await;
        let _ = std::fs::remove_dir_all(&work);
        if let Some(f) = &mut out.failure {
            prep.own.redact(&mut f.message);
        }
        out
    }

    pub async fn ask_inner(&self, a: AskArgs) -> Result<(ExecResult, Option<Value>), String> {
        self.ask_with(a, Default::default()).await
    }

    /// `ask`, with the answer's live text sent to `live.log` as it arrives, and stopped by `live.cancel`.
    pub async fn ask_with(&self, a: AskArgs, live: run::Live) -> Result<(ExecResult, Option<Value>), String> {
        let _asking = Asking::new(&self.app, a.provider.as_deref().or(a.route.as_deref()), live.by.as_deref());
        let cfg = self.app.config();
        let mode = a.checked_mode()?;
        let cwd = match &a.cwd {
            Some(c) => {
                let p = std::path::PathBuf::from(c);
                if !p.is_dir() {
                    return Err(format!("cwd does not exist: {c}"));
                }
                p
            }
            None => self.app.paths.scratch(),
        };
        let fork = a.btw.is_some();
        if fork && a.session.is_some() {
            return Err("give `session` or `btw`, not both".into());
        }
        let session = a.btw.clone().or_else(|| a.session.clone());
        if let Some(s) = &session {
            if a.provider.is_none() {
                return Err("session needs `provider`: the one that session was made with".into());
            }
            if !session_ok(s) {
                return Err("session is not a session id".into());
            }
        }
        let mut prep = crate::features::Prepared::new(a.attachments.clone().unwrap_or_default(), a.schema.clone())?;
        prep.own = a.own.clone();
        let (targets, skips, direct) = self.app.targets(&cfg, a.provider.as_deref(), a.model.as_deref(), a.route.as_deref()).await?;
        let mut prompt = a.prompt.clone();
        // Not a command to the CLI, whatever the text begins with.
        if mode == Some(Mode::Answer) && prompt.starts_with('/') {
            prompt.insert(0, '\n');
        }
        let this = self.clone();
        let prep = Arc::new(prep);
        let prep2 = prep.clone();
        let agents = a.agents.map(|n| n.min(MOST_AGENTS));
        // Ends with this call, however it ends.
        let team = match a.team.clone().filter(|t| !t.is_empty() && !fork) {
            Some(t) => {
                let t = crate::named::Setup { members: t, by: live.by.clone(), conversation: a.conversation.clone(), cwd: cwd.to_string_lossy().into(), mode, questions: a.questions == Some(true), copies: a.isolate == Some(true) }
                    .team(&crate::named::new_id(), live.log.clone(), None)?;
                // Its agents get them too.
                crate::brought::keep(&self.app, &t.id, a.own.clone());
                Some(Arc::new(crate::named::Running::start(self.app.clone(), t)))
            }
            None => None,
        };
        let res = self
            .app
            .execute(targets, skips, direct, mode, "ask", None, move |t: Target, mut choice: ModeChoice| {
                let (this, prep, prompt, cwd, mut live) = (this.clone(), prep2.clone(), prompt.clone(), cwd.clone(), live.clone());
                let (session, team) = (session.clone(), team.clone());
                let mut prompt = prompt;
                Box::pin(async move {
                    if let Err(e) = prep.supports(&t.provider).and_then(|_| prep.own.supports(&t.provider, choice.mode)) {
                        return run::Outcome::fail(run::FailKind::Config, e);
                    }
                    if let Some(s) = &session {
                        match if fork { &t.provider.btw } else { &t.provider.resume } {
                            Some(r) => choice.args.extend(r.args.iter().map(|x| x.replace("{session}", s))),
                            None => return run::Outcome::fail(run::FailKind::Config, format!("{} has no [{}] section", t.provider.name, if fork { "btw" } else { "resume" })),
                        }
                    }
                    if let (Some(run), Some(sec)) = (&team, t.provider.agents.as_ref().filter(|s| !s.team.is_empty())) {
                        run.team.runs_on(&t.provider.name, t.model.clone().or_else(|| t.provider.default_model()).as_deref());
                        match run.vars(&t.provider) {
                            Ok(v) => live.vars = v,
                            Err(e) => return run::Outcome::fail(run::FailKind::Config, format!("can't write the agents' MCP config: {e:#}")),
                        }
                        live.env = sec.apply(1, false).1;
                        live.extend = Some(run.team.extend.subscribe());
                        choice.args.extend(sec.off.iter().chain(&sec.team).cloned());
                        prompt = run.team.brief(&this.app) + &prompt;
                    } else if let (Some(n), Some(sec)) = (agents, &t.provider.agents) {
                        let (args, env) = sec.apply(n, choice.mode == Some(crate::provider::Mode::Readonly));
                        choice.args.extend(args);
                        live.env = env;
                    }
                    this.schema_loop(&t, &choice, &prompt, cwd, &prep, live).await
                })
            })
            .await?;
        let structured = if prep.schema.is_some() && res.outcome.ok() {
            serde_json::from_str::<Value>(&crate::features::strip_fences(&res.outcome.answer)).ok()
        } else {
            None
        };
        Ok((res, structured))
    }
}

#[tool_router(router = core_router)]
impl RelayServer {
    #[tool(description = "List providers: reachable, auth status, version, bench state, queue, supported features. Those whose CLI is not installed (any more), templates (no endpoint yet) and broken files are listed apart.")]
    async fn providers(&self) -> Result<String, String> {
        let cfg = self.app.config();
        let futs = cfg.providers.values().filter(|p| here(p)).map(|p| {
            let app = self.app.clone();
            let p = p.clone();
            async move {
                let reach = app.check(&p).await;
                let auth = app.auth_status(&p, false).await;
                let version = if p.version.is_empty() {
                    None
                } else {
                    let vars = run::base_vars(&p, None, &std::env::temp_dir());
                    match vars.subst_all(&p.version) {
                        Ok(argv) => crate::spawn::run_capture(&argv, &std::env::temp_dir(), &Default::default(), Duration::from_secs(15))
                            .await
                            .ok()
                            .map(|(_, o, e)| if o.trim().is_empty() { e } else { o })
                            .map(|s| version_line(&s)),
                        Err(_) => None,
                    }
                };
                let bench: Vec<_> = app
                    .db
                    .bench_list(&p.name)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|b| crate::db::parse_time(&b.until).is_some_and(|t| t > chrono::Utc::now()))
                    .collect();
                let last = app.last_unreachable.lock().unwrap().get(&p.name).cloned();
                let q = app.queue_info(&p.name);
                json!({
                    "name": p.name,
                    "description": p.description,
                    "reachable": reach.is_ok(),
                    "unreachable_reason": reach.err(),
                    "last_unreachable": last.map(|(r, at)| json!({"reason": r, "at": at})),
                    "auth": auth,
                    "version": version,
                    "endpoint": p.endpoint,
                    "default_model": p.default_model(),
                    "bench": bench,
                    "queue": q,
                    "concurrency": p.concurrency,
                    "features": p.features(),
                })
            }
        });
        let list = futures::future::join_all(futs).await;
        let templates: Vec<_> = cfg
            .templates
            .iter()
            .map(|t| json!({"name": t.provider.name, "description": t.provider.description, "file": t.file, "note": crate::app::template_note(t)}))
            .collect();
        let errors: Vec<_> = cfg.errors.iter().map(|(n, e)| json!({"file": format!("{n}.toml"), "error": e})).collect();
        let gone: Vec<_> = cfg.providers.values().filter(|p| !here(p)).map(|p| json!({"name": p.name, "command": p.run[0]})).collect();
        to_json(json!({"providers": list, "not_installed": gone, "templates": templates, "file_errors": errors, "routes": cfg.routes.route}))
    }

    #[tool(description = "Discovered models per provider, with a `free` flag and where each came from (static, command, url). Cached; refresh=true re-discovers, and first looks for CLIs installed meanwhile. Providers whose CLI isn't installed are left out.")]
    async fn models(&self, Parameters(a): Parameters<ModelsArgs>) -> Result<String, String> {
        let refresh = a.refresh.unwrap_or(false);
        if refresh {
            self.app.scan().await;
        }
        let cfg = self.app.config();
        let list: Vec<_> = match &a.provider {
            Some(n) => vec![cfg.provider(n)?],
            None => cfg.providers.values().filter(|p| here(p)).cloned().collect(),
        };
        let futs = list.into_iter().map(|p| {
            let app = self.app.clone();
            async move {
                let l = crate::models::list(&app.db, &p, refresh).await;
                json!({"provider": p.name, "default": p.default_model(), "models": l.models, "fetched": l.fetched, "error": l.error})
            }
        });
        to_json(futures::future::join_all(futs).await)
    }

    #[tool(description = "Whether each provider's CLI is signed in, and the login command to run if not.")]
    async fn auth_status(&self, Parameters(a): Parameters<ProviderOpt>) -> Result<String, String> {
        let cfg = self.app.config();
        let list: Vec<_> = match &a.provider {
            Some(n) => vec![cfg.provider(n)?],
            None => cfg.providers.values().cloned().collect(),
        };
        let futs = list.into_iter().map(|p| {
            let app = self.app.clone();
            async move { json!({"provider": p.name, "auth": app.auth_status(&p, true).await}) }
        });
        to_json(futures::future::join_all(futs).await)
    }

    #[tool(description = "One-shot question to a provider or route, with fallback. Runs in the default mode (provider's auto, else allow) unless `mode` is given; mode \"answer\" for text you don't trust. Returns the answer, the model used, and which providers were skipped and why.")]
    async fn ask(&self, Parameters(a): Parameters<AskArgs>, Extension(parts): Extension<Parts>, ctx: RequestContext<RoleServer>) -> Result<String, String> {
        let a = if caller(&parts).is_some_and(|c| c.only_answers()) { a.answer_only()? } else { a };
        let answer_only = a.checked_mode()? == Some(Mode::Answer);
        a.own.check(caller(&parts).as_ref())?;
        let mut a = a;
        // An agent's question has the agent's own limits.
        if let Some(agent) = caller(&parts).and_then(|c| c.task_id) {
            a.own = a.own.within(&crate::brought::of(&self.app, &agent).0);
        }
        let own = a.own.clone();
        let wanted = a.agents.map(|n| n.min(MOST_AGENTS));
        let events = a.events == Some(true);
        let progress = Progress::new(a.stream == Some(true), events, &ctx);
        if let Some(job) = a.job.clone() {
            let id = crate::jobs::start(&self.app, &job, a, caller(&parts)).await?;
            return self.follow_job(&id, progress, ctx.ct.clone(), wanted).await;
        }
        // The caller cancelled its call: the CLI and all it started stop too. In mode "answer" also when its connection is
        // gone; in the other modes the work goes on.
        let cancel = ctx.ct.child_token();
        let _ended = cancel.clone().drop_guard();
        if let Some(gone) = parts.extensions.get::<crate::server::CallerGone>().filter(|_| answer_only).cloned() {
            let cancel = cancel.clone();
            tokio::spawn(async move {
                tokio::select! {
                    _ = gone.0.cancelled() => cancel.cancel(),
                    _ = cancel.cancelled() => {}
                }
            });
        }
        let live = run::Live { cancel, by: caller(&parts).map(|c| c.name), ..Default::default() };
        let (res, structured) = match progress {
            None => self.ask_with(a, live).await?,
            Some(p) => {
                let stops = Stops::new(&self.app, caller(&parts).map(|c| c.name));
                let live = run::Live { lines: events.then(|| stops.lines()), ..live };
                let (tell, done) = (p.tell, p.done);
                let log: run::LogSink = Arc::new(move |stream: &str, text: &str| {
                    if matches!(stream, "agent" | "command") && events {
                        stops.on_agent(text);
                    }
                    tell(stream, text)
                });
                let tell = log.clone();
                let on_session: Option<Arc<dyn Fn(&str) + Send + Sync>> = events.then(|| Arc::new(move |s: &str| tell("session", s)) as _);
                let r = self.ask_with(a, run::Live { log: Some(log), on_session, ..live }).await;
                // Every sink clone is gone with the run: send the rest before the result.
                let _ = tokio::time::timeout(Duration::from_secs(2), done).await;
                r?
            }
        };
        let agents = wanted.filter(|_| self.has_agents(&res.provider));
        let mut body = crate::jobs::body(&res, structured, agents);
        own.report(self.app.ran(&res.provider, res.mode).as_ref(), res.mode, &mut body);
        if res.outcome.ok() { to_json(body) } else { Err(to_json(body)?) }
    }

    #[tool(description = "Follow an ask that runs as a `job`, from its start, and get its answer: after this call or Relay was cut off. Losing this call doesn't end the job; `cancel` does.")]
    async fn follow(&self, Parameters(a): Parameters<FollowArgs>, Extension(parts): Extension<Parts>, ctx: RequestContext<RoleServer>) -> Result<String, String> {
        if caller(&parts).is_none_or(|c| c.task_id.is_some()) || !crate::named::is_ask(&a.job) {
            return Err("only for who asked, with the ask's `job`".into());
        }
        let progress = Progress::new(a.stream == Some(true), a.events == Some(true), &ctx);
        let wanted = crate::jobs::Led::load(&self.app, &a.job).agents;
        self.follow_job(&a.job, progress, ctx.ct.clone(), wanted).await
    }

    #[tool(description = "Stop one agent, or one shell command, of an `ask` that is running, by the `agent` or `command` id its events gave (`events: true`). Only those whose start came with `stop`; the rest and the answer go on.")]
    async fn stop_agent(&self, Parameters(a): Parameters<StopAgentArgs>, Extension(parts): Extension<Parts>) -> Result<String, String> {
        let by = caller(&parts).map(|c| c.name);
        if crate::named::is_ask(&a.agent) {
            return if crate::named::stop(&self.app, &a.agent, by.as_deref()) { to_json(json!({"stopping": a.agent})) } else { Err("no such agent is running".into()) };
        }
        let line = self.app.agent_stops.lock().unwrap().get(&a.agent).filter(|s| s.by == by).map(|s| (s.lines.clone(), s.task.clone()));
        let (lines, task) = line.ok_or("no such agent or command is running, or it can't be stopped on its own")?;
        lines.send(crate::agents::stop_line(&task)).map_err(|_| "its answer is already ending".to_string())?;
        to_json(json!({"stopping": a.agent}))
    }

    #[tool(description = "Check a provider step by step: binary found, reachable, auth, one tiny prompt, output parsed (text, session, tokens).")]
    async fn provider_test(&self, Parameters(a): Parameters<ProviderArg>) -> Result<String, String> {
        let r = crate::testprov::run(self, &a.provider).await;
        let pass = r.get("pass").and_then(|v| v.as_bool()).unwrap_or(false);
        if pass { to_json(r) } else { Err(to_json(r)?) }
    }

    #[tool(description = "Validate a provider file and save it as providers\\<name>.toml (nothing is run; use provider_test next).")]
    async fn provider_save(&self, Parameters(a): Parameters<SaveArgs>) -> Result<String, String> {
        let (pdir, tdir) = (self.app.paths.providers(), self.app.paths.templates());
        let (p, template) = provider::parse_provider_in(&a.toml, Some(&a.name), &[&pdir, &tdir]).map_err(|e| format!("{e:#}"))?;
        let file = self.app.paths.providers().join(format!("{}.toml", p.name));
        let existed = file.exists();
        std::fs::write(&file, &a.toml).map_err(|e| e.to_string())?;
        to_json(json!({
            "saved": file,
            "replaced": existed,
            "template": template,
            "note": if template { "saved as a template: it uses {endpoint} but sets none, so it won't load until `endpoint` is set" } else { "next: provider_test" },
        }))
    }

    #[tool(description = "Clear the bench for a provider (or one of its models) so routes use it again.")]
    async fn unbench(&self, Parameters(a): Parameters<UnbenchArgs>) -> Result<String, String> {
        let n = self.app.db.bench_clear(&a.provider, a.model.as_deref()).map_err(|e| e.to_string())?;
        to_json(json!({"cleared": n}))
    }

    #[tool(description = "Who you are to Relay: key name and kind (client or per-task key).")]
    async fn whoami(&self, Extension(parts): Extension<Parts>) -> Result<String, String> {
        let c = caller(&parts);
        to_json(json!({"name": c.as_ref().map(|c| &c.name), "kind": c.as_ref().map(|c| &c.kind), "task_id": c.and_then(|c| c.task_id)}))
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for RelayServer {
    /// The agents of an ask, and the model that leads them, get only what is for them: every tool costs them context.
    async fn list_tools(&self, _: Option<rmcp::model::PaginatedRequestParams>, ctx: RequestContext<RoleServer>) -> Result<rmcp::model::ListToolsResult, rmcp::ErrorData> {
        let only = self.only(&ctx);
        let mut tools = self.tool_router.list_all();
        tools.retain(|t| only.map_or(t.name != "assign", |o| o.contains(&t.name.as_ref())));
        Ok(rmcp::model::ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(&self, req: rmcp::model::CallToolRequestParams, ctx: RequestContext<RoleServer>) -> Result<rmcp::model::CallToolResponse, rmcp::ErrorData> {
        if self.only(&ctx).is_some_and(|o| !o.contains(&req.name.as_ref())) {
            let whom = if self.key_only_answers(&ctx) { "this key: it may only ask" } else { "an agent of an ask" };
            return Err(rmcp::ErrorData::invalid_params(format!("{} is not for {whom}", req.name), None));
        }
        self.tool_router.call(rmcp::handler::server::tool::ToolCallContext::new(self, req, ctx)).await
    }

    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(rmcp::model::Implementation::new("relay", env!("CARGO_PKG_VERSION")))
            .with_instructions(
            "Relay runs LLM agent CLIs on this PC (Claude Code, OpenCode, Ollama models ...) through one interface. \
             Use `providers`/`models` to see what's available, `ask` for one-shot questions, `run_task` for agent work \
             (then task_status / task_result / task_log), and routes for fallback chains. \
             Agents of one job work together with `team`, `message`, `inbox` and the shared `todo_*` list.",
        )
    }
}
