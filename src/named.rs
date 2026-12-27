//! The named agents of an `ask` (its `team`): the asked model leads, and gives each a part of the work with the
//! `assign` tool. Each is a task of its own, on whatever provider and model it was given, so one ask can bring
//! different CLIs together. They end with the ask; the next one of the same
//! `conversation` finds them knowing what they did.

use crate::app::App;
use crate::provider::{Mode, Provider};
use crate::run::LogSink;
use crate::server::Caller;
use crate::task_tools::{NewTask, RunTaskArgs, get_row, start_task, start_turn};
use crate::tasks::{ACTIVE, TaskRow};
use crate::tools::{RelayServer, caller};
use axum::http::request::Parts;
use rmcp::{handler::server::tool::Extension, handler::server::wrapper::Parameters, schemars, tool, tool_router};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::watch;

/// An ask's id starts so; a task's never does.
const PREFIX: &str = "ask-";
/// A report as the leader reads it is cut to this many characters, and as an event to the second.
const REPORT: usize = 12_000;
const SHOWN: usize = 4_000;

/// An agent goes on in a later ask of its conversation unless it was last at work longer ago than this (its prompt cache
/// is gone: all it read would be paid for again), or holds more tokens than this.
const KEEP: Duration = Duration::from_secs(55 * 60);
const FULL: i64 = 100_000;

/// Whose conversation, its id, and the agent's name.
pub type Known = (Option<String>, String, String);

/// An agent's task from an earlier ask of its conversation.
pub struct Past {
    task: String,
    /// What it was then ([`Team::kind`]): with another model, role, mode or folder it starts over.
    kind: String,
    at: Instant,
}

/// What the leader may call, and what its agents may.
const LEAD_TOOLS: &[&str] = &["assign", "message", "team"];
const AGENT_TOOLS: &[&str] = &["message", "inbox", "team", "todo_add", "todo_claim", "todo_update", "whoami", "approve"];

#[derive(Debug, Clone, Default, Deserialize, schemars::JsonSchema)]
pub struct Member {
    /// What it is called, e.g. "Maya". Unique in the team.
    pub name: String,
    /// Its role in a word or two, e.g. "Reviewer".
    pub role: String,
    /// What the role does: goes into its prompt.
    pub about: Option<String>,
    /// Default: the ask's own provider and model.
    pub provider: Option<String>,
    pub model: Option<String>,
    /// readonly | ask | auto | allow; never more than the ask's own `mode`.
    pub mode: Option<String>,
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    Working,
    Done,
    Failed,
    Stopped,
}

impl State {
    fn word(self) -> &'static str {
        match self {
            State::Working => "running",
            State::Done => "done",
            State::Failed => "failed",
            State::Stopped => "stopped",
        }
    }
}

/// One part of the work, given to one agent.
struct Part {
    /// Its id in the ask's events, and for `stop_agent`.
    event: String,
    member: usize,
    title: String,
    task: Option<String>,
    kind: String,
    state: State,
    report: String,
    started: Instant,
    ended: Option<Instant>,
    /// The leader has read how it ended.
    told: bool,
}

pub struct Team {
    pub id: String,
    /// Who asked: only they stop its agents.
    by: Option<String>,
    /// The asker's id for the conversation this ask is part of: its agents remember the earlier ones.
    conversation: Option<String>,
    members: Vec<Member>,
    cwd: String,
    mode: Option<Mode>,
    /// What the ask itself runs on.
    own: Mutex<(String, Option<String>)>,
    log: Option<LogSink>,
    parts: Mutex<Vec<Part>>,
    /// Time spent waiting for the agents: the ask isn't stuck meanwhile.
    pub extend: watch::Sender<Duration>,
}

impl Team {
    pub fn new(members: Vec<Member>, by: Option<String>, conversation: Option<String>, cwd: String, mode: Option<Mode>, log: Option<LogSink>) -> Result<Arc<Team>, String> {
        for (i, m) in members.iter().enumerate() {
            if m.name.trim().is_empty() || m.name.chars().count() > 40 || m.name.contains(['\n', '\r', '"']) {
                return Err("an agent's name is 1 to 40 characters on one line".into());
            }
            if ["lead", "all"].iter().any(|r| m.name.eq_ignore_ascii_case(r)) || members[..i].iter().any(|o| o.name.eq_ignore_ascii_case(&m.name)) {
                return Err(format!("two agents can't have the name {}, and \"lead\" and \"all\" are taken", m.name));
            }
            crate::tools::parse_mode(m.mode.as_deref())?;
        }
        Ok(Arc::new(Team {
            id: format!("{PREFIX}{}", &uuid::Uuid::new_v4().simple().to_string()[..12]),
            by,
            conversation,
            members,
            cwd,
            mode,
            own: Mutex::new((String::new(), None)),
            log,
            parts: Mutex::new(vec![]),
            extend: watch::channel(Duration::ZERO).0,
        }))
    }

    pub fn runs_on(&self, provider: &str, model: Option<&str>) {
        *self.own.lock().unwrap() = (provider.into(), model.map(Into::into));
    }

    /// What a member runs on: its own provider and model, else the ask's.
    fn runs(&self, m: &Member) -> (String, Option<String>) {
        match &m.provider {
            Some(p) => (p.clone(), m.model.clone()),
            None => self.own.lock().unwrap().clone(),
        }
    }

    fn kind(&self, m: &Member) -> String {
        json!([self.runs(m), m.role, m.about, self.mode_for(m).map(|x| x.as_str()), self.cwd]).to_string()
    }

    fn known(&self, m: &Member) -> Option<Known> {
        Some((self.by.clone(), self.conversation.clone()?, m.name.to_lowercase()))
    }

    /// The task a member had in an earlier ask of this conversation, if it can go on in it. `take`: it is this ask's now,
    /// so another one that runs meanwhile doesn't get it too.
    fn past(&self, app: &App, m: &Member, take: bool) -> Option<TaskRow> {
        let task = {
            let mut all = app.team_past.lock().unwrap();
            let k = self.known(m)?;
            let p = all.get(&k)?;
            let task = (p.at.elapsed() < KEEP && p.kind == self.kind(m)).then(|| p.task.clone())?;
            if take {
                all.remove(&k);
            }
            task
        };
        let row = get_row(app, &task).ok().filter(|r| r.session.is_some() && !ACTIVE.contains(&r.state.as_str()))?;
        let window = row.provider.as_deref().and_then(|p| app.config().provider(p).ok()).and_then(|p| p.context_window(row.model.as_deref()));
        let most = window.map_or(FULL, |w| FULL.min(w as i64 * 6 / 10));
        let full = app.db.turns(&task).ok()?.iter().rev().find_map(|t| t.context).is_some_and(|c| c as i64 >= most);
        (!full).then_some(row)
    }

    /// The ask is over: what each agent did is there for the conversation's next one.
    fn remember(&self, app: &App) {
        let mut all = app.team_past.lock().unwrap();
        all.retain(|_, p| p.at.elapsed() < KEEP);
        for p in self.parts.lock().unwrap().iter() {
            if let (Some(k), Some(task)) = (self.known(&self.members[p.member]), &p.task) {
                // What made it fail may be its session (too long, gone): it would fail again.
                if p.state == State::Failed {
                    all.remove(&k);
                } else {
                    all.insert(k, Past { task: task.clone(), kind: p.kind.clone(), at: p.ended.unwrap_or_else(Instant::now) });
                }
            }
        }
    }

    fn find(&self, name: &str) -> Option<usize> {
        self.members.iter().position(|m| m.name.eq_ignore_ascii_case(name.trim()))
    }

    fn names(&self) -> String {
        self.members.iter().map(|m| m.name.as_str()).collect::<Vec<_>>().join(", ")
    }

    fn tell(&self, v: Value) {
        if let Some(log) = &self.log {
            log("agent", &v.to_string());
        }
    }

    /// The agent's newest task.
    fn task_of(&self, member: usize) -> Option<String> {
        self.parts.lock().unwrap().iter().rev().filter(|p| p.member == member).find_map(|p| p.task.clone())
    }

    pub fn task_named(&self, name: &str) -> Option<Result<String, String>> {
        let i = self.find(name)?;
        Some(self.task_of(i).ok_or_else(|| format!("{} has no part of the work yet", self.members[i].name)))
    }

    fn member_of(&self, task: &str) -> Option<&Member> {
        let parts = self.parts.lock().unwrap();
        parts.iter().find(|p| p.task.as_deref() == Some(task)).map(|p| &self.members[p.member])
    }

    /// "Maya (Researcher)", for a task of the team.
    pub fn label(&self, task: &str) -> Option<String> {
        self.member_of(task).map(|m| format!("{} ({})", m.name, m.role))
    }

    pub fn name_of(&self, task: &str) -> Option<String> {
        self.member_of(task).map(|m| m.name.clone())
    }

    /// A step one of its agents took.
    fn step(&self, task: &str, step: &str) {
        let event = self.parts.lock().unwrap().iter().rev().find(|p| p.task.as_deref() == Some(task) && p.state == State::Working).map(|p| p.event.clone());
        if let Some(e) = event {
            self.tell(json!({"agent": e, "step": step}));
        }
    }

    /// A part is over. Once: whoever says so first (the person who stopped it, or its end).
    fn end(&self, event: &str, state: State, report: &str, tokens: Option<u64>) -> bool {
        let ms = {
            let mut parts = self.parts.lock().unwrap();
            let Some(p) = parts.iter_mut().find(|p| p.event == event && p.state == State::Working) else { return false };
            (p.state, p.report, p.ended) = (state, report.into(), Some(Instant::now()));
            p.started.elapsed().as_millis() as u64
        };
        let shown = cut(report, SHOWN);
        self.tell(json!({"agent": event, "state": state.word(), "report": (!shown.is_empty()).then_some(shown), "ms": ms, "tokens": tokens}));
        true
    }

    /// What the leader is told about its agents, with the question's prompt.
    pub fn brief(&self, app: &App) -> String {
        let (own, model) = self.own.lock().unwrap().clone();
        let mut s = String::from(
            "[Relay: you lead a team. Give its agents parts of the work with the tool `mcp__relay__assign` (parts given together \
             are worked on at the same time; it waits, and returns their reports). They don't see this conversation. The agents:\n",
        );
        for m in &self.members {
            let on = match (&m.provider, &m.model) {
                (Some(p), Some(x)) => format!("{p} {x}"),
                (Some(p), None) => p.clone(),
                _ => model.clone().unwrap_or(own.clone()),
            };
            let about = m.about.as_deref().map(|a| format!(": {}", a.trim())).unwrap_or_default();
            let reads = if self.mode_for(m) == Some(Mode::Readonly) { " Only reads." } else { "" };
            let knows = if self.past(app, m, false).is_some() { " Still knows its earlier work for you." } else { "" };
            s += &format!("- {}, {}{about}{reads}{knows} ({on})\n", m.name, m.role);
        }
        s + "Give a part to the one whose role fits it; you needn't use them all.]\n\n"
    }

    fn mode_for(&self, m: &Member) -> Option<Mode> {
        let own = m.mode.as_deref().and_then(|x| Mode::parse(x).ok());
        match (own, self.mode) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// The first prompt of one of its agents: who it is, who else is there, and its part.
    fn intro(&self, me: &Member, prompt: &str, reach: crate::team::Reach, shell: &str) -> String {
        use crate::team::Reach;
        let others: Vec<String> = self.members.iter().filter(|m| m.name != me.name).map(|m| format!("{} ({})", m.name, m.role)).collect();
        let how = match reach {
            _ if others.is_empty() => String::new(),
            Reach::Tools => "To ask one something, use Relay's `message` tool (to its name, or \"lead\"), then `inbox` for the answer. ".into(),
            Reach::Shell => format!("To ask one something, run `{shell} message <name or lead> \"text\"`, then `{shell} inbox --wait 60`. "),
            Reach::Answer => String::new(),
        };
        let with = if others.is_empty() { String::new() } else { format!("Also on the team, if they were given a part: {}. ", others.join(", ")) };
        let about = me.about.as_deref().map(|a| format!("{} ", a.trim())).unwrap_or_default();
        let reads = if self.mode_for(me) == Some(Mode::Readonly) { "Only read: change nothing. " } else { "Change only files your part is about: others work in the same folder. " };
        format!(
            "[Relay: you are {}, the {} of a team working on one job. {about}{reads}{with}{how}Nobody can answer a permission \
             prompt: what you aren't allowed to do, say in your report. Your final answer goes to the lead as your report: short, what \
             you found or did, with files and lines, and what is left.]\n\n{prompt}",
            me.name, me.role
        )
    }
}

fn cut(s: &str, most: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= most { s.into() } else { s.chars().take(most).collect::<String>() + "\n[cut]" }
}

pub fn is_ask(id: &str) -> bool {
    id.starts_with(PREFIX)
}

/// The first prompt for a task that is one of an ask's agents; None for any other.
pub fn intro(app: &App, row: &crate::tasks::TaskRow, p: &Provider, prompt: &str, shell: &str) -> Option<String> {
    let team = team_of(app, &row.id)?;
    let me = team.member_of(&row.id)?.clone();
    let mode = row.mode.as_deref().and_then(|m| Mode::parse(m).ok());
    Some(team.intro(&me, prompt, crate::team::reach(p, mode), shell))
}

/// The team a running ask leads, or a task belongs to.
pub fn team_of(app: &App, id: &str) -> Option<Arc<Team>> {
    if app.teams.lock().unwrap().is_empty() {
        return None;
    }
    let ask = if is_ask(id) { id.to_string() } else { app.db.task_get(id).ok().flatten()?.parent? };
    app.teams.lock().unwrap().get(&ask).cloned()
}

/// Follows a task's steps when it is one of an ask's agents.
pub fn follow(app: &App, task: &str) -> Option<impl Fn(&str) + Send + Sync + use<>> {
    let (team, task) = (team_of(app, task)?, task.to_string());
    Some(move |step: &str| team.step(&task, step))
}

/// What this caller may use of Relay's tools; None: all but `assign`.
pub fn tools_for(app: &App, parts: Option<&Parts>) -> Option<&'static [&'static str]> {
    let task = parts.and_then(caller).and_then(|c| c.task_id)?;
    if is_ask(&task) {
        return Some(LEAD_TOOLS);
    }
    team_of(app, &task).map(|_| AGENT_TOOLS)
}

/// A team while its ask runs. Dropped with it: its agents stop, its key ends.
pub struct Running {
    app: Arc<App>,
    pub team: Arc<Team>,
    dir: PathBuf,
}

impl Running {
    pub fn start(app: Arc<App>, team: Arc<Team>) -> Running {
        app.teams.lock().unwrap().insert(team.id.clone(), team.clone());
        let dir = app.paths.tasks().join(&team.id);
        let _ = std::fs::create_dir_all(&dir);
        Running { app, team, dir }
    }

    /// Where its leader's CLI finds the tools: the placeholders of the provider's `[agents] team`.
    pub fn vars(&self, p: &Provider) -> anyhow::Result<Vec<(String, String)>> {
        let (f, url, key) = crate::tasks::write_mcp_config(&self.app, p, &self.team.id, &self.dir)?;
        Ok(vec![("relay_mcp_config".into(), f.to_string_lossy().into()), ("relay_mcp_url".into(), url), ("relay_key".into(), key)])
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let open: Vec<(String, Option<String>)> =
            self.team.parts.lock().unwrap().iter().filter(|p| p.state == State::Working).map(|p| (p.event.clone(), p.task.clone())).collect();
        for (event, task) in open {
            self.team.end(&event, State::Stopped, "", None);
            if let Some(t) = task {
                stop_task(&self.app, &t);
            }
        }
        // One a message woke after its part was done works for nobody now.
        for t in self.app.db.task_children(&self.team.id).unwrap_or_default().iter().filter(|t| ACTIVE.contains(&t.state.as_str())) {
            stop_task(&self.app, &t.id);
        }
        self.team.remember(&self.app);
        self.app.teams.lock().unwrap().remove(&self.team.id);
        let _ = self.app.db.revoke_task_keys(&self.team.id);
        let _ = self.app.db.team_delete(&self.team.id);
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn stop_task(app: &App, task: &str) {
    if let Some(l) = app.ext.get_live(task) {
        l.cancel.cancel();
    }
}

/// Stops one agent of a team the caller asked for. False: it isn't one of those.
pub fn stop(app: &App, event: &str, by: Option<&str>) -> bool {
    let teams: Vec<Arc<Team>> = app.teams.lock().unwrap().values().filter(|t| t.by.as_deref() == by).cloned().collect();
    for team in teams {
        let task = team.parts.lock().unwrap().iter().find(|p| p.event == event && p.state == State::Working).map(|p| p.task.clone());
        let Some(task) = task else { continue };
        team.end(event, State::Stopped, "", None);
        if let Some(t) = task {
            stop_task(app, &t);
        }
        app.ext.bump();
        return true;
    }
    false
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct Assignment {
    /// The agent's name.
    pub agent: String,
    /// The part in under 40 characters: the person sees it.
    pub title: String,
    /// All it needs: it doesn't see your conversation. What to do, where, and what to report.
    pub task: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct AssignArgs {
    /// At most one part an agent. Empty: go on waiting for those still working.
    pub parts: Vec<Assignment>,
}

#[tool_router(router = named_router, vis = "pub")]
impl RelayServer {
    #[tool(description = "Give the agents of your team parts of the work, all at the same time, and wait for their reports. An agent that had a part before still knows it. Returns early when one asks you something: answer with `message`, then call this with no parts to go on waiting.")]
    async fn assign(&self, Parameters(a): Parameters<AssignArgs>, Extension(parts): Extension<Parts>) -> Result<String, String> {
        let app = self.app.clone();
        let lead = caller(&parts).and_then(|c| c.task_id).filter(|t| is_ask(t)).ok_or("only for the model that leads an ask with a team")?;
        let team = team_of(&app, &lead).ok_or("your ask is over")?;
        // All or none: a wrong name shouldn't leave half of them started.
        let mut who: Vec<usize> = vec![];
        for x in &a.parts {
            let i = team.find(&x.agent).ok_or_else(|| format!("no agent is called {}. Yours: {}", x.agent, team.names()))?;
            let name = &team.members[i].name;
            if who.contains(&i) {
                return Err(format!("{name} is there twice: one part an agent, the next when it has reported"));
            }
            match team.parts.lock().unwrap().iter().rev().find(|p| p.member == i).map(|p| p.state) {
                Some(State::Working) => return Err(format!("{name} is still working; call assign with no parts to wait for it")),
                Some(State::Stopped) => return Err(format!("the person stopped {name}: leave it, and say what isn't done")),
                _ => {}
            }
            if x.task.trim().is_empty() {
                return Err(format!("{name}'s `task` is empty"));
            }
            who.push(i);
        }
        let mut changed = app.ext.changed.subscribe();
        for (i, x) in who.into_iter().zip(a.parts) {
            begin(&app, &team, i, x).await;
        }
        let _waiting = crate::team::Waiting::new(&app, &lead);
        let mut since = Instant::now();
        loop {
            let asked = crate::team::take_now(&app, &lead);
            let working = team.parts.lock().unwrap().iter().any(|p| p.state == State::Working);
            if asked.is_some() || !working {
                return Ok(told(&team, asked));
            }
            let _ = tokio::time::timeout(Duration::from_secs(5), changed.changed()).await;
            let waited = since.elapsed();
            since = Instant::now();
            team.extend.send_modify(|d| *d += waited);
        }
    }
}

/// What the leader reads: the reports it hasn't had, who still works, and what they ask.
fn told(team: &Team, asked: Option<String>) -> String {
    let mut out = vec![];
    let mut working = vec![];
    for p in team.parts.lock().unwrap().iter_mut() {
        let m = &team.members[p.member];
        match p.state {
            State::Working => working.push(m.name.clone()),
            _ if p.told => {}
            s => {
                p.told = true;
                let head = format!("## {} ({}): {}", m.name, m.role, p.title);
                out.push(match s {
                    State::Stopped => format!("{head}\nThe person stopped it. Its part isn't done: say so, don't give it to another."),
                    State::Failed => format!("{head}\nIt failed: {}", cut(&p.report, 2000)),
                    _ => format!("{head}\n{}", cut(&p.report, REPORT)),
                });
            }
        }
    }
    out.extend(asked);
    if !working.is_empty() {
        out.push(format!("Still working: {}.", working.join(", ")));
    }
    if out.is_empty() { "Nobody is working, and you have had every report.".into() } else { out.join("\n\n") }
}

/// Starts one part and follows it to its end.
async fn begin(app: &Arc<App>, team: &Arc<Team>, i: usize, x: Assignment) {
    let m = &team.members[i];
    let (provider, model) = team.runs(m);
    let event = format!("{}-{}", team.id, team.parts.lock().unwrap().len() + 1);
    let title = cut(x.title.lines().next().unwrap_or(""), 80);
    // Not on in a session that failed: that may be why.
    let failed = team.parts.lock().unwrap().iter().rev().find(|p| p.member == i).is_some_and(|p| p.state == State::Failed);
    let before = team.task_of(i).filter(|_| !failed);
    team.parts.lock().unwrap().push(Part { event: event.clone(), member: i, title: title.clone(), task: None, kind: team.kind(m), state: State::Working, report: String::new(), started: Instant::now(), ended: None, told: false });
    team.tell(json!({"agent": event, "state": "running", "title": title, "name": m.name, "role": m.role, "provider": provider, "model": model, "stop": event}));
    // In its session when it has one: it knows what it did.
    let again = before.and_then(|t| get_row(app, &t).ok()).filter(|r| r.session.is_some() && !ACTIVE.contains(&r.state.as_str()));
    // Else in the one from an earlier ask of the conversation, which now works for this one.
    let (again, note) = match again {
        Some(r) => (Some(r), ""),
        None if failed => (None, ""),
        None => (team.past(app, m, true), " Files may have changed since your last one: read one again before you edit or quote it."),
    };
    if let Some(r) = again.as_ref().filter(|r| r.parent.as_deref() != Some(&team.id)) {
        let _ = app.db.task_set(&r.id, "parent", Some(&team.id));
        team.know(&event, &r.id);
    }
    let went = match again.map(|r| (r.id.clone(), start_turn(app, &r, format!("[Relay: the lead has another part for you.{note}]\n\n{}", x.task), "turn"))) {
        Some((id, Ok(n))) => Ok((id, n)),
        _ => {
            let args = RunTaskArgs {
                prompt: x.task,
                cwd: team.cwd.clone(),
                provider: Some(provider),
                model,
                mode: team.mode_for(m).map(|m| m.as_str().to_string()),
                notify: Some(false),
                ..Default::default()
            };
            let by = Caller { name: format!("task:{}", team.id), kind: "task".into(), task_id: Some(team.id.clone()) };
            let (team2, event2) = (team.clone(), event.clone());
            // Known before it runs: its first prompt says who it is.
            let known = move |id: &str| team2.know(&event2, id);
            start_task(app, NewTask { args, caller: Some(by), resume_session: None, adopted: false, parent_override: None, known: Some(Box::new(known)) })
                .await
                .and_then(|v| v["task_id"].as_str().map(|t| (t.to_string(), 1)).ok_or_else(|| "no task".into()))
        }
    };
    let (task, turn) = match went {
        Ok(t) => t,
        Err(e) => {
            team.end(&event, State::Failed, &e, None);
            app.ext.bump();
            return;
        }
    };
    team.know(&event, &task);
    // Stopped while it was starting.
    if team.parts.lock().unwrap().iter().any(|p| p.event == event && p.state != State::Working) {
        stop_task(app, &task);
        return;
    }
    let (app, team) = (app.clone(), team.clone());
    tokio::spawn(async move {
        let mut changed = app.ext.changed.subscribe();
        let row = loop {
            match get_row(&app, &task) {
                Ok(r) if ACTIVE.contains(&r.state.as_str()) => {}
                Ok(r) => break r,
                Err(_) => return,
            }
            let _ = tokio::time::timeout(Duration::from_secs(5), changed.changed()).await;
        };
        // Its part's turn, and those a message started after it: what it answered there comes after the report, not in its place.
        let mut turns = app.db.turns(&task).unwrap_or_default();
        turns.retain(|t| t.n >= turn && t.kind != "compact");
        let tokens = Some(turns.iter().map(|t| (t.tokens_in + t.tokens_out).max(0) as u64).sum());
        let said: Vec<String> = turns.into_iter().filter_map(|t| t.answer).filter(|a| !a.trim().is_empty()).collect();
        let said = said.join("\n\nLater, after a message:\n\n");
        match row.state.as_str() {
            "done" => team.end(&event, State::Done, if said.is_empty() { "(it said nothing)" } else { &said }, tokens),
            "cancelled" => team.end(&event, State::Stopped, "", tokens),
            _ => team.end(&event, State::Failed, row.error.as_deref().unwrap_or("unknown error"), tokens),
        };
        app.ext.bump();
    });
}

impl Team {
    fn know(&self, event: &str, task: &str) {
        if let Some(p) = self.parts.lock().unwrap().iter_mut().find(|p| p.event == event) {
            p.task = Some(task.into());
        }
    }
}
