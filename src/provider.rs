//! Provider files (`providers\*.toml`), relay.toml and routes.toml.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

/// A config value that may be one string or a list of strings.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct OneOrMany(pub Vec<String>);

impl<'de> Deserialize<'de> for OneOrMany {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum V {
            One(String),
            Many(Vec<String>),
        }
        Ok(match V::deserialize(d)? {
            V::One(s) => OneOrMany(vec![s]),
            V::Many(v) => OneOrMany(v),
        })
    }
}

impl OneOrMany {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum PromptMode {
    #[default]
    Arg,
    Stdin,
    File,
    StdinJsonl,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Hash)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Text in, text out: the CLI runs as the provider's `[answer]` says, with nothing to act with. Only for `ask`.
    Answer,
    Readonly,
    Ask,
    Auto,
    Allow,
}

impl Mode {
    /// The modes of `[permissions]`. `Answer` isn't one: no other mode falls to it, and it falls to none.
    pub const ALL: [Mode; 4] = [Mode::Readonly, Mode::Ask, Mode::Auto, Mode::Allow];
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Answer => "answer",
            Mode::Readonly => "readonly",
            Mode::Ask => "ask",
            Mode::Auto => "auto",
            Mode::Allow => "allow",
        }
    }
    pub fn parse(s: &str) -> Result<Mode> {
        Ok(match s.trim().to_ascii_lowercase().as_str() {
            "readonly" => Mode::Readonly,
            "ask" => Mode::Ask,
            "auto" => Mode::Auto,
            "allow" => Mode::Allow,
            "answer" => bail!("mode 'answer' is only for a plain `ask`"),
            other => bail!("unknown mode '{other}' (readonly | ask | auto | allow)"),
        })
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct ArgsSec {
    pub args: Vec<String>,
}

/// How a CLI's own agents (helpers it starts for parts of the work) are turned on, capped and turned off, for a call
/// that says how many may run at once (`ask`'s `agents`). A call that says nothing runs as the rest of the file has it.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct AgentsSec {
    /// Added when agents are on; `{agents}` is the most at once.
    pub args: Vec<String>,
    /// Added too when agents are on in readonly mode.
    pub readonly: Vec<String>,
    /// Set when agents are on; `{agents}` is the most at once.
    pub env: BTreeMap<String, String>,
    /// Added for `agents = 0`: the CLI starts none.
    pub off: Vec<String>,
    /// Added, with `off`, for an ask that brings a named `team`: lets the CLI use Relay's `assign` and `message`.
    /// `{relay_mcp_config}` is a file, `{relay_mcp_url}` and `{relay_key}` the same in parts.
    pub team: Vec<String>,
}

impl AgentsSec {
    /// The arguments and the environment of a call that may have `most` agents at once.
    pub fn apply(&self, most: u32, readonly: bool) -> (Vec<String>, BTreeMap<String, String>) {
        if most == 0 {
            return (self.off.clone(), BTreeMap::new());
        }
        let fill = |s: &String| s.replace("{agents}", &most.to_string());
        let extra: &[String] = if readonly { &self.readonly } else { &[] };
        (self.args.iter().chain(extra).map(fill).collect(), self.env.iter().map(|(k, v)| (k.clone(), fill(v))).collect())
    }
}

/// `[caller]`: how the CLI is given what a caller brings with its request ([`crate::brought`]). A provider without it, or
/// without one of its parts, says that it can't.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct CallerSec {
    /// Added for the caller's MCP servers; `{path}` is the file that has them. The first is also the flag with which `run`
    /// may bring servers of its own.
    pub mcp: Vec<String>,
    /// For a CLI that takes them one by one, in place of `mcp`: added for each server (`{name}`, `{url}`), and beside that
    /// in mode readonly.
    pub server: Vec<String>,
    pub server_readonly: Vec<String>,
    /// Then, for each header: `{header}`, and `{env}`, a variable that Relay sets to its value.
    pub header: Vec<String>,
    /// All its tools run without asking, one of them does (`{tool}`), these are taken away (`{tools}`, `["a","b"]`).
    pub allow_all: Vec<String>,
    pub allow_tool: Vec<String>,
    pub deny_tools: Vec<String>,
    /// Added when the caller says which servers there are, also none: the user's own stay out. Not when its first is
    /// there already (in `run` or `clean`).
    pub own_mcp: Vec<String>,
    /// The flag that lets tools run without asking, and the one that takes them away: `mcp__<server>__<tool>`, with commas.
    pub allow: Option<String>,
    pub deny: Option<String>,
    /// The flag that lists the built-in tools, with commas. It isn't in `run`: Relay couldn't make that list shorter.
    pub tools: Option<String>,
    /// Tools that stay when the mode has them: they do nothing by themselves (looking up the tools of MCP servers).
    pub tools_keep: Vec<String>,
    /// Added, and set, for a run without the user's instructions, memory, skills, hooks, plugins and settings.
    pub clean: Vec<String>,
    pub clean_env: BTreeMap<String, String>,
    /// Files of the user's that the CLI reads all the same, as in `[answer] adds`: with one there it can't run clean.
    pub clean_unless: Vec<String>,
    /// With one of these in `run` the CLI drops the MCP servers it is given.
    pub not_with: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct ModelSec {
    pub args: Vec<String>,
    pub default: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct ModelsSec {
    pub run: Vec<String>,
    pub url: Option<String>,
    #[serde(rename = "static")]
    pub static_: Vec<String>,
    pub parse: String,
    #[serde(rename = "where")]
    pub where_: Option<String>,
    pub exclude: Option<String>,
    pub free: Option<String>,
    pub refresh_h: f64,
}

impl Default for ModelsSec {
    fn default() -> Self {
        ModelsSec {
            run: vec![],
            url: None,
            static_: vec![],
            parse: "lines".into(),
            where_: None,
            exclude: None,
            free: None,
            refresh_h: 6.0,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct OutputSec {
    pub format: String,
    pub done: OneOrMany,
    pub text: OneOrMany,
    pub stream: OneOrMany,
    pub session: OneOrMany,
    pub tokens_in: OneOrMany,
    pub tokens_out: OneOrMany,
    pub context: OneOrMany,
    pub error: OneOrMany,
    pub error_text: OneOrMany,
    pub tool: OneOrMany,
    pub model: OneOrMany,
    /// Use only the last `text` value (e.g. OpenCode's final step) instead of joining all.
    pub text_last: bool,
    /// Regex (first group) that finds the session id in stdout or stderr, for
    /// CLIs that only print it as text.
    pub session_regex: Option<String>,
    /// Glob of the CLI's session files: after a run, the newest one written
    /// during it names the session (its file stem). Placeholders allowed.
    pub session_file: Option<String>,
}

impl Default for OutputSec {
    fn default() -> Self {
        OutputSec {
            format: "text".into(),
            done: OneOrMany::default(),
            text: OneOrMany::default(),
            stream: OneOrMany::default(),
            session: OneOrMany::default(),
            tokens_in: OneOrMany::default(),
            tokens_out: OneOrMany::default(),
            context: OneOrMany::default(),
            error: OneOrMany::default(),
            error_text: OneOrMany::default(),
            tool: OneOrMany::default(),
            model: OneOrMany::default(),
            text_last: false,
            session_regex: None,
            session_file: None,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct PermSec {
    pub max: Option<Mode>,
    pub readonly: Option<Vec<String>>,
    pub ask: Option<Vec<String>>,
    pub auto: Option<Vec<String>>,
    pub allow: Option<Vec<String>>,
}

impl PermSec {
    pub fn flag(&self, m: Mode) -> Option<&Vec<String>> {
        match m {
            Mode::Answer => None, // [answer], a command of its own
            Mode::Readonly => self.readonly.as_ref(),
            Mode::Ask => self.ask.as_ref(),
            Mode::Auto => self.auto.as_ref(),
            Mode::Allow => self.allow.as_ref(),
        }
    }
}

/// `[answer]`: how the CLI runs for `ask`'s mode "answer", where the prompt may hold a stranger's text. A whole command
/// instead of more arguments, so nothing that `run` turns on (an MCP server, say) comes along.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct AnswerSec {
    /// In place of the provider's `run`; it must leave the model no tools, MCP servers, files or user instructions.
    pub run: Vec<String>,
    /// Beside `[env]`.
    pub env: BTreeMap<String, String>,
    /// Environment that sends the CLI to `{check_url}` instead of its model: an Anthropic API of Relay's own on this PC,
    /// which shows what the CLI adds to a prompt ([`crate::answer_check`]). Empty: not checked.
    pub check: BTreeMap<String, String>,
    /// The same as arguments, in place of `{args}`, for a CLI that is pointed to an API with them.
    pub check_args: Vec<String>,
    /// For a CLI that doesn't say when it starts which tools it has: all it may write ([`crate::fieldpath`]). Anything
    /// else stops it. Only with a check, which then is what vouches for it.
    pub events: Vec<String>,
    /// The CLI's own list of models, changed so that it has no tools for them: `{catalog}` is that file.
    pub catalog: Option<CatalogSec>,
    /// Files that the CLI gives the model by itself, whatever its options: with one there the mode is refused. Globs,
    /// with `~` and `${NAME:-default}`; `*` doesn't match a leading dot.
    pub adds: Vec<String>,
    /// `[attach] images = "args"` works here too: the CLI itself sends the picture, and gives the model no tool for it.
    pub images: bool,
    /// How long an answer may take in all, a second try for a schema included. Whoever asks doesn't wait for long.
    pub timeout_s: u64,
    /// What the CLI says (regexes) when it isn't signed in, whatever its `[auth]` command says.
    pub signed_out: Vec<String>,
}

/// `[answer] catalog`.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct CatalogSec {
    /// Prints the list, as JSON.
    pub run: Vec<String>,
    /// Where it has the names, like `models[].slug`.
    pub models: String,
    /// A JSON object: these values replace the model's own.
    pub set: String,
}

impl AnswerSec {
    pub fn is_checked(&self) -> bool {
        !self.check.is_empty() || !self.check_args.is_empty()
    }
}

pub const ANSWER_TIMEOUT_S: u64 = 120;

impl Default for AnswerSec {
    fn default() -> Self {
        AnswerSec {
            run: vec![],
            env: Default::default(),
            check: Default::default(),
            check_args: vec![],
            events: vec![],
            catalog: None,
            adds: vec![],
            images: false,
            timeout_s: ANSWER_TIMEOUT_S,
            signed_out: vec![],
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct NeedsInputSec {
    pub mode: String,
    pub args: Vec<String>,
}

/// `[team]`: how a task's CLI reaches Relay, to message the other agents of its job and start its own.
/// A provider whose `[needs_input]` args hold `{relay_mcp_config}` reaches it already.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct TeamSec {
    /// Added to a task's run: `{relay_mcp_config}` (a file), `{relay_mcp_url}` and `{relay_key}`.
    pub args: Vec<String>,
    /// Set for a task's run; same placeholders. Replaces a value of `[env]`.
    pub env: BTreeMap<String, String>,
    /// The CLI can't be given an MCP server for one run: it uses the `relay team` command in its shell.
    pub shell: bool,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct SteerSec {
    pub mode: String,
    pub args: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct AuthSec {
    pub run: Vec<String>,
    pub ok: Option<String>,
    pub login_hint: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct LimitsSec {
    pub patterns: Vec<String>,
    pub reset: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct CheckSec {
    pub url: Option<String>,
    pub run: Vec<String>,
    pub timeout_s: Option<f64>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct RunSec {
    pub run: Vec<String>,
    pub parse: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct SlashSec {
    pub mode: String,
    pub args: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct AttachSec {
    pub images: Option<String>,
    pub image_args: Vec<String>,
    pub files: Option<String>,
    pub file_args: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct SchemaSec {
    pub args: Vec<String>,
    pub result: Option<String>,
    /// The CLI only takes OpenAI's strict schemas (no other properties, every property required): it is given the
    /// schema that way, and what it left null is dropped from the answer.
    pub strict: bool,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct SessionsSec {
    pub source: String,
    pub glob: Option<String>,
    pub id: Option<String>,
    pub cwd: Option<String>,
    pub prompt: Option<String>,
    pub run: Vec<String>,
    pub parse: Option<String>,
    pub parser: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct TranscriptSec {
    pub source: String,
    pub parser: Option<String>,
    pub run: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct ContextSec {
    pub window: Option<u64>,
    pub compact: Option<String>,
    #[serde(flatten)]
    pub per_model: BTreeMap<String, toml::Value>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct Provider {
    pub name: String,
    pub description: Option<String>,
    /// Another provider whose file this one builds on (see `resolve_extends`).
    pub extends: Option<String>,
    pub run: Vec<String>,
    pub runner: Option<String>,
    pub prompt: PromptMode,
    pub cwd: Option<String>,
    pub timeout_s: u64,
    pub concurrency: usize,
    /// false when two processes of this CLI can't run at once (child tasks get would_deadlock)
    pub parallel: bool,
    pub path_map: BTreeMap<String, String>,
    pub relay_url: Option<String>,
    pub endpoint: Option<String>,
    pub env: BTreeMap<String, String>,
    pub version: Vec<String>,
    pub model: Option<ModelSec>,
    pub models: Option<ModelsSec>,
    pub output: OutputSec,
    pub permissions: Option<PermSec>,
    pub answer: Option<AnswerSec>,
    /// This is what [`Provider::answering`] made: a CLI that reports a tool or an MCP server is stopped.
    #[serde(skip)]
    pub only_answers: bool,
    /// The version of the CLI that was checked for that; another one is stopped too.
    #[serde(skip)]
    pub checked_version: Option<String>,
    pub needs_input: Option<NeedsInputSec>,
    pub resume: Option<ArgsSec>,
    #[serde(rename = "continue")]
    pub continue_: Option<ArgsSec>,
    pub btw: Option<ArgsSec>,
    pub steer: Option<SteerSec>,
    pub slash: Option<SlashSec>,
    pub attach: Option<AttachSec>,
    pub schema: Option<SchemaSec>,
    pub usage: Option<RunSec>,
    pub auth: Option<AuthSec>,
    pub limits: Option<LimitsSec>,
    pub sessions: Option<SessionsSec>,
    pub transcript: Option<TranscriptSec>,
    pub extras: Option<RunSec>,
    pub context: Option<ContextSec>,
    pub check: Option<CheckSec>,
    pub cancel: Option<RunSec>,
    pub agents: Option<AgentsSec>,
    pub team: Option<TeamSec>,
    pub caller: Option<CallerSec>,
}

impl Default for Provider {
    fn default() -> Self {
        Provider {
            name: String::new(),
            description: None,
            extends: None,
            run: vec![],
            runner: None,
            prompt: PromptMode::Arg,
            cwd: None,
            timeout_s: 1800,
            concurrency: 1,
            parallel: true,
            path_map: BTreeMap::new(),
            relay_url: None,
            endpoint: None,
            env: BTreeMap::new(),
            version: vec![],
            model: None,
            models: None,
            output: OutputSec::default(),
            permissions: None,
            answer: None,
            only_answers: false,
            checked_version: None,
            needs_input: None,
            resume: None,
            continue_: None,
            btw: None,
            steer: None,
            slash: None,
            attach: None,
            schema: None,
            usage: None,
            auth: None,
            limits: None,
            sessions: None,
            transcript: None,
            extras: None,
            context: None,
            check: None,
            cancel: None,
            agents: None,
            team: None,
            caller: None,
        }
    }
}

pub const PLACEHOLDERS: &[&str] = &[
    "prompt", "prompt_file", "model", "cwd", "session", "path", "schema_file", "relay_mcp_config",
    "task", "endpoint", "pid", "args", "command", "schema_json", "cwd_name", "home", "agents",
    "relay_mcp_url", "relay_key", "check_url", "catalog", "name", "url", "header", "env", "tool", "tools",
];

impl Provider {
    pub fn is_builtin_runner(&self) -> bool {
        self.runner.as_deref() == Some("ollama-api")
    }

    /// The command that signs this provider in, to paste into any shell. A profile's own folder ([env]'s *_CONFIG_DIR or
    /// *_HOME) goes with it, or it would sign in the main account; nothing else of [env], which can hold secrets.
    pub fn login_command(&self) -> Option<String> {
        let hint = self.auth.as_ref()?.login_hint.clone()?;
        let vars = crate::template::Vars::new(&BTreeMap::new());
        let folders: Vec<(&String, String)> = self
            .env
            .iter()
            .filter(|(k, v)| (k.ends_with("_CONFIG_DIR") || k.ends_with("_HOME")) && !v.starts_with("cred:") && !hint.contains(k.as_str()))
            .filter_map(|(k, v)| Some((k, vars.subst(v).ok()?)))
            .collect();
        if folders.is_empty() {
            return Some(hint);
        }
        if !cfg!(windows) {
            return Some(folders.iter().map(|(k, v)| format!("{k}='{v}' ")).collect::<String>() + &hint);
        }
        // Through cmd, so the setting ends with the command: left in a PowerShell window, it would switch later commands too.
        let set: Vec<String> = folders.iter().map(|(k, v)| format!("set {k}={}", v.replace('/', "\\"))).collect();
        if set.iter().any(|s| s.contains(['"', '&', '|', '<', '>', '^', '%', '$', '`'])) {
            return Some(format!("{hint} (after: {})", set.join(", ")));
        }
        Some(format!("cmd /c \"{}&& {hint}\"", set.join("&& ")))
    }

    /// Can it run in mode "answer"?
    pub fn can_answer(&self) -> bool {
        self.is_builtin_runner() || self.answer.is_some()
    }

    /// The provider as it runs in mode "answer": its `[answer]` command, and only what can't give the model anything to
    /// act with. None: it has no such mode.
    pub fn answering(&self) -> Option<Provider> {
        if self.is_builtin_runner() {
            // Plain chat, no tools.
            return Some(Provider { only_answers: true, timeout_s: self.timeout_s.min(ANSWER_TIMEOUT_S), ..self.clone() });
        }
        let sec = self.answer.as_ref()?;
        let mut p = self.clone();
        p.run = sec.run.clone();
        p.timeout_s = sec.timeout_s;
        p.env.extend(sec.env.clone());
        p.only_answers = true;
        (p.permissions, p.needs_input, p.resume, p.continue_, p.btw, p.steer, p.agents, p.team, p.caller) = Default::default();
        // Relay reads attachments itself; a CLI that would have to open them gets none.
        if let Some(a) = &mut p.attach {
            a.files = Some("inline".into());
            a.images = a.images.take().filter(|i| i != "args" || sec.images);
        }
        Some(p)
    }

    /// Can a caller give it MCP servers for one run?
    pub fn takes_servers(&self) -> bool {
        self.caller.as_ref().is_some_and(|c| (!c.mcp.is_empty() || !c.server.is_empty()) && !c.not_with.iter().any(|f| self.run.contains(f)))
    }

    /// The MCP servers that `run` itself brings, by name, and `run` without them.
    pub fn own_servers(&self) -> (Vec<String>, Vec<String>) {
        let sec = self.caller.clone().unwrap_or_default();
        let flag = sec.mcp.first().map_or("--mcp-config", String::as_str);
        // `-c mcp_servers.<name>...`
        let one = match sec.server.as_slice() {
            [f, setting, ..] => setting.split_once("{name}").map(|(before, _)| (f.as_str(), before)),
            _ => None,
        };
        let vars = crate::template::Vars::new(&BTreeMap::new());
        let (mut names, mut rest) = (vec![], vec![]);
        let mut all = self.run.iter().peekable();
        while let Some(a) = all.next() {
            if let Some((_, before)) = one.filter(|(f, before)| a == f && !before.is_empty() && all.peek().is_some_and(|v| v.starts_with(before))) {
                let name = all.next().unwrap()[before.len()..].split(['.', '=']).next().unwrap_or_default().trim().to_string();
                names.push(name);
                continue;
            }
            let joined = a.strip_prefix(flag).and_then(|v| v.strip_prefix('=')).map(String::from);
            if a != flag && joined.is_none() {
                rest.push(a.clone());
                continue;
            }
            let mut values: Vec<String> = joined.into_iter().collect();
            if values.is_empty() {
                while let Some(v) = all.next_if(|v| !v.starts_with('-') && *v != "{args}" && !v.contains("{prompt")) {
                    values.push(v.clone());
                }
            }
            // Relay's own, for its agents.
            let (relays, theirs): (Vec<String>, Vec<String>) = values.into_iter().partition(|v| v.contains("{relay_mcp_config}"));
            if !relays.is_empty() {
                rest.push(flag.into());
                rest.extend(relays);
            }
            for v in theirs {
                let v = vars.subst(&v).unwrap_or(v);
                let text = if v.trim_start().starts_with('{') { Some(v.clone()) } else { std::fs::read_to_string(&v).ok() };
                match text.and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok()) {
                    Some(j) => names.extend(j["mcpServers"].as_object().into_iter().flatten().map(|(k, _)| k.clone())),
                    None => names.push(Path::new(&v).file_stem().map_or(v.clone(), |s| s.to_string_lossy().into_owned())),
                }
            }
        }
        names.sort();
        names.dedup();
        (names, rest)
    }

    /// Which of these files (as `[answer] adds` has them) is there. One that can't be looked at counts.
    pub fn found<'a>(&self, patterns: &'a [String]) -> Option<&'a str> {
        static VAR: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new(r"\$\{(\w+):-([^}]*)\}").unwrap());
        let vars = crate::template::Vars::new(&BTreeMap::new());
        let value = |name: &str| self.env.get(name).map(|v| vars.subst(v).unwrap_or_else(|_| v.clone())).or_else(|| std::env::var(name).ok()).filter(|v| !v.is_empty());
        let home = dirs::home_dir().map(|h| h.to_string_lossy().replace('\\', "/")).unwrap_or_default();
        let options = glob::MatchOptions { require_literal_leading_dot: true, case_sensitive: cfg!(not(windows)), ..Default::default() };
        let plain = |s: &str| glob::Pattern::escape(&s.replace('\\', "/"));
        patterns.iter().map(String::as_str).find(|p| {
            let p = VAR.replace_all(p, |c: &regex::Captures| value(&c[1]).map_or_else(|| c[2].to_string(), |v| plain(&v)));
            let p = if let Some(rest) = p.strip_prefix("~/") { format!("{}/{rest}", plain(&home)) } else { p.into_owned() };
            glob::glob_with(&p, options).map_or(true, |mut all| all.next().is_some())
        })
    }

    /// Can a caller leave it fewer of its built-in tools? One that has none anyway always can.
    pub fn limits_tools(&self) -> bool {
        self.is_builtin_runner() || self.only_answers || self.caller.as_ref().and_then(|c| c.tools.as_ref()).is_some_and(|f| !self.run.contains(f))
    }

    /// Can it run without the user's own setup?
    pub fn runs_clean(&self) -> bool {
        self.is_builtin_runner() || self.only_answers || self.caller.as_ref().is_some_and(|c| !c.clean.is_empty() && self.found(&c.clean_unless).is_none())
    }

    /// A path of this PC as the CLI sees it.
    pub fn path_map_of(&self, path: &str) -> String {
        let mut v = crate::template::Vars::new(&self.path_map);
        v.set("path", path);
        v.subst("{path}").unwrap_or_else(|_| path.into())
    }

    pub fn default_model(&self) -> Option<String> {
        self.model.as_ref().and_then(|m| m.default.clone())
    }

    /// Feature names this provider supports (for `providers`).
    pub fn features(&self) -> Vec<&'static str> {
        let mut f = vec![];
        let has = |b: bool, n: &'static str, f: &mut Vec<&'static str>| {
            if b {
                f.push(n)
            }
        };
        has(self.model.is_some() || self.is_builtin_runner(), "model", &mut f);
        has(self.models.is_some() || self.is_builtin_runner(), "models", &mut f);
        has(self.permissions.is_some(), "permissions", &mut f);
        has(self.can_answer(), "answer", &mut f);
        has(self.needs_input.is_some(), "needs_input", &mut f);
        has(self.resume.is_some(), "resume", &mut f);
        has(self.continue_.is_some(), "continue", &mut f);
        has(self.btw.is_some(), "btw", &mut f);
        has(self.steer.is_some(), "steer", &mut f);
        has(self.slash.is_some(), "slash", &mut f);
        has(self.attach.is_some(), "attach", &mut f);
        has(self.schema.is_some(), "schema", &mut f);
        has(self.usage.is_some(), "usage", &mut f);
        has(self.auth.is_some(), "auth", &mut f);
        has(self.sessions.is_some(), "sessions", &mut f);
        has(self.transcript.is_some(), "transcript", &mut f);
        has(self.extras.is_some(), "extras", &mut f);
        has(self.cancel.is_some(), "cancel", &mut f);
        has(self.agents.is_some(), "agents", &mut f);
        has(self.agents.as_ref().is_some_and(|a| !a.team.is_empty()), "named_agents", &mut f);
        has(crate::team::reach(self, None) != crate::team::Reach::Answer, "team", &mut f);
        has(self.takes_servers(), "mcp_servers", &mut f);
        has(self.limits_tools(), "tools", &mut f);
        has(self.runs_clean(), "clean", &mut f);
        f
    }

    pub fn context_window(&self, model: Option<&str>) -> Option<u64> {
        let c = self.context.as_ref()?;
        if let Some(m) = model {
            if let Some(v) = c.per_model.get(&format!("window_{m}")) {
                return v.as_integer().map(|i| i as u64);
            }
        }
        c.window
    }
}

/// A loaded provider file, or a template waiting for an endpoint.
#[derive(Debug, Clone)]
pub struct Loaded {
    pub provider: Provider,
    pub template: bool,
    /// Uses `{endpoint}` but sets none (as opposed to waiting for its CLI).
    pub needs_endpoint: bool,
    pub file: std::path::PathBuf,
}

/// Parse and validate one provider file's text. Returns the provider and
/// whether it is a template (uses `{endpoint}` but sets none).
pub fn parse_provider(text: &str, file_stem: Option<&str>) -> Result<(Provider, bool)> {
    parse_provider_in(text, file_stem, &[])
}

/// Like `parse_provider`, looking for `extends` bases in `dirs` (in order).
pub fn parse_provider_in(text: &str, file_stem: Option<&str>, dirs: &[&Path]) -> Result<(Provider, bool)> {
    let text = resolve_extends(text, file_stem, dirs)?;
    let p: Provider = toml::from_str(&text).context("not a valid provider file")?;
    validate(&p, &text, file_stem)?;
    let template = p.endpoint.is_none() && text.contains("{endpoint}");
    Ok((p, template))
}

/// A provider file with its `extends` chain merged in. The base file's tables
/// are merged key by key; any other value set here replaces the base's.
/// Text without `extends` comes back unchanged.
pub fn resolve_extends(text: &str, file_stem: Option<&str>, dirs: &[&Path]) -> Result<String> {
    let table: toml::Table = toml::from_str(text).context("not a valid provider file")?;
    if !table.contains_key("extends") {
        return Ok(text.to_string());
    }
    let mut seen: Vec<String> = file_stem.map(|s| vec![s.to_string()]).unwrap_or_default();
    let merged = resolve_table(table, dirs, &mut seen)?;
    Ok(toml::to_string(&merged)?)
}

fn resolve_table(table: toml::Table, dirs: &[&Path], seen: &mut Vec<String>) -> Result<toml::Table> {
    let Some(base) = table.get("extends") else {
        return Ok(table);
    };
    let base = base.as_str().context("`extends` must be a provider name")?.to_string();
    if seen.contains(&base) || seen.len() > 8 {
        bail!("`extends` loops back to '{base}'");
    }
    seen.push(base.clone());
    let file = dirs
        .iter()
        .map(|d| d.join(format!("{base}.toml")))
        .find(|f| f.is_file())
        .with_context(|| format!("extends = \"{base}\", but there is no {base}.toml"))?;
    let base_text = std::fs::read_to_string(&file).with_context(|| format!("reading {}", file.display()))?;
    let base_table: toml::Table = toml::from_str(&base_text).with_context(|| format!("{base}.toml is not a valid provider file"))?;
    let mut merged = resolve_table(base_table, dirs, seen).with_context(|| format!("in {base}.toml"))?;
    merge_tables(&mut merged, table);
    Ok(merged)
}

fn merge_tables(base: &mut toml::Table, over: toml::Table) {
    for (k, v) in over {
        match (base.get_mut(&k), v) {
            (Some(toml::Value::Table(b)), toml::Value::Table(o)) => merge_tables(b, o),
            (_, v) => {
                base.insert(k, v);
            }
        }
    }
}

fn validate(p: &Provider, text: &str, file_stem: Option<&str>) -> Result<()> {
    if p.name.trim().is_empty() {
        bail!("`name` is required");
    }
    if !p.name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.') {
        bail!("`name` may only use letters, digits, '-', '_' and '.'");
    }
    if let Some(stem) = file_stem {
        if stem != p.name {
            bail!("file name '{stem}.toml' must match name = \"{}\"", p.name);
        }
    }
    match p.runner.as_deref() {
        None => {
            if p.run.is_empty() {
                bail!("`run` is required (or runner = \"ollama-api\")");
            }
        }
        Some("ollama-api") => {}
        Some(other) => bail!("unknown runner '{other}' (built-in runners: ollama-api)"),
    }
    if p.answer.as_ref().is_some_and(|a| a.run.is_empty()) {
        bail!("[answer] needs `run`: the whole command that leaves the model without tools");
    }
    if let Some(a) = &p.answer {
        if !a.events.is_empty() && !a.is_checked() {
            bail!("[answer] `events` needs `check` or `check_args`: such a CLI doesn't say itself that it has no tools");
        }
        if let Some(c) = &a.catalog {
            if !a.is_checked() {
                bail!("[answer] `catalog` needs `check` or `check_args`: Relay makes the list when it checks the CLI");
            }
            if c.run.is_empty() || !c.models.contains("[].") || !serde_json::from_str::<serde_json::Value>(&c.set).is_ok_and(|v| v.is_object()) {
                bail!("[answer] `catalog` needs `run`, `models` (like \"models[].id\") and `set`, a JSON object");
            }
        }
    }
    if p.permissions.as_ref().and_then(|p| p.max) == Some(Mode::Answer) {
        bail!("[permissions] max can't be \"answer\"");
    }
    if !matches!(p.output.format.as_str(), "text" | "json" | "jsonl") {
        bail!("[output] format must be text, json or jsonl");
    }
    // Every {placeholder} must be one Relay knows.
    let re = regex::Regex::new(r"\{([a-z_]+)(?::sh)?\}").unwrap();
    for cap in re.captures_iter(text) {
        let name = &cap[1];
        if !PLACEHOLDERS.contains(&name) {
            bail!("unknown placeholder {{{name}}} (known: {})", PLACEHOLDERS.join(", "));
        }
    }
    let regexes = p
        .limits
        .iter()
        .flat_map(|l| l.patterns.iter().chain(l.reset.iter()))
        .chain(p.models.iter().flat_map(|m| m.free.iter().chain(m.exclude.iter())))
        .chain(p.output.session_regex.iter())
        .chain(p.answer.iter().flat_map(|a| a.signed_out.iter()));
    for r in regexes {
        regex::RegexBuilder::new(r)
            .case_insensitive(true)
            .build()
            .with_context(|| format!("bad regex '{r}'"))?;
    }
    if let Some(ok) = p.auth.as_ref().and_then(|a| a.ok.as_ref()) {
        crate::matcher::AuthOk::parse(ok)?;
        let a = p.auth.as_ref().unwrap();
        if a.run.is_empty() && !ok.starts_with("env:") {
            bail!("[auth] needs `run` unless ok = \"env:NAME\"");
        }
    }
    if let Some(m) = &p.models {
        crate::models::check_parse_spec(&m.parse)?;
    }
    if let Some(s) = &p.steer {
        if s.mode == "stdin-jsonl" && p.prompt != PromptMode::StdinJsonl {
            bail!("[steer] mode = \"stdin-jsonl\" needs prompt = \"stdin-jsonl\"");
        }
    }
    Ok(())
}

/// Load every provider file in `dir`. `extends` bases are looked up in `dir`
/// first, then in `also`.
pub fn load_dir(dir: &Path, also: &[&Path]) -> (Vec<Loaded>, Vec<(String, String)>) {
    let search: Vec<&Path> = std::iter::once(dir).chain(also.iter().copied()).collect();
    let mut out = Vec::new();
    let mut errors = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return (out, errors);
    };
    let mut files: Vec<_> = rd.flatten().map(|e| e.path()).collect();
    files.sort();
    for f in files {
        if f.extension().and_then(|e| e.to_str()) != Some("toml") {
            continue;
        }
        let stem = f.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string();
        let res = std::fs::read_to_string(&f)
            .map_err(anyhow::Error::from)
            .and_then(|t| parse_provider_in(&t, Some(&stem), &search));
        match res {
            Ok((provider, template)) => out.push(Loaded { provider, template, needs_endpoint: template, file: f }),
            Err(e) => errors.push((stem, format!("{e:#}"))),
        }
    }
    (out, errors)
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct RelayToml {
    pub port: u16,
    pub default_route: Option<String>,
    pub needs_input_timeout_s: u64,
    pub auto_compact_pct: u8,
    pub notify: bool,
    pub summary_route: String,
    /// How often messages between agents may start a turn in one job, per hour (two agents could go on forever).
    pub wakes_per_hour: u32,
    /// Finished tasks are deleted after this many days without use; 0 keeps them for good.
    pub keep_days: u32,
}

impl Default for RelayToml {
    fn default() -> Self {
        RelayToml {
            port: 4791,
            default_route: Some("quick".into()),
            needs_input_timeout_s: 600,
            auto_compact_pct: 80,
            notify: true,
            summary_route: "quick".into(),
            wakes_per_hour: 30,
            keep_days: 30,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct RouteDef {
    pub chain: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct RoutesToml {
    pub route: BTreeMap<String, RouteDef>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_detection_and_placeholders() {
        let t = r#"name = "ollama"
runner = "ollama-api"
[models]
url = "{endpoint}/api/tags"
parse = "json:models[].name"
"#;
        let (p, template) = parse_provider(t, Some("ollama")).unwrap();
        assert!(template);
        assert!(p.is_builtin_runner());
        let bad = "name = \"x\"\nrun = [\"x\", \"{nope}\"]\n";
        assert!(parse_provider(bad, None).unwrap_err().to_string().contains("unknown placeholder"));
        let mismatch = "name = \"x\"\nrun = [\"x\"]\n";
        assert!(parse_provider(mismatch, Some("y")).is_err());
    }

    #[test]
    fn extends_merges_the_base_file() {
        let dir = std::env::temp_dir().join(format!("relay-extends-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("base.toml"),
            "name = \"base\"\nrun = [\"cli\", \"-p\"]\ntimeout_s = 60\n[env]\nA = \"1\"\n[model]\nargs = [\"--model\", \"{model}\"]\ndefault = \"m1\"\n",
        )
        .unwrap();
        let child = "name = \"work\"\nextends = \"base\"\ndescription = \"work account\"\n[env]\nB = \"{home}/.cli-work\"\n[model]\ndefault = \"m2\"\n";
        let (p, template) = parse_provider_in(child, Some("work"), &[&dir]).unwrap();
        assert!(!template);
        assert_eq!(p.name, "work");
        assert_eq!(p.extends.as_deref(), Some("base"));
        assert_eq!(p.run, vec!["cli", "-p"]);
        assert_eq!(p.timeout_s, 60);
        // Tables merge key by key: both env vars, base model args, child default.
        assert_eq!(p.env.get("A").map(String::as_str), Some("1"));
        assert_eq!(p.env.get("B").map(String::as_str), Some("{home}/.cli-work"));
        assert_eq!(p.model.as_ref().unwrap().args, vec!["--model", "{model}"]);
        assert_eq!(p.default_model().as_deref(), Some("m2"));

        // A chain of two works; a missing base and a loop are errors.
        std::fs::write(dir.join("work.toml"), child).unwrap();
        let (p2, _) = parse_provider_in("name = \"w2\"\nextends = \"work\"\n", Some("w2"), &[&dir]).unwrap();
        assert_eq!((p2.run.len(), p2.default_model().as_deref()), (2, Some("m2")));
        let missing = parse_provider_in("name = \"x\"\nextends = \"nope\"\n", Some("x"), &[&dir]).unwrap_err();
        assert!(format!("{missing:#}").contains("no nope.toml"), "{missing:#}");
        std::fs::write(dir.join("a.toml"), "name = \"a\"\nextends = \"b\"\n").unwrap();
        std::fs::write(dir.join("b.toml"), "name = \"b\"\nextends = \"a\"\n").unwrap();
        let looped = parse_provider_in("name = \"a\"\nextends = \"b\"\n", Some("a"), &[&dir]).unwrap_err();
        assert!(format!("{looped:#}").contains("loops"), "{looped:#}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn answering_leaves_nothing_of_the_agent() {
        let t = "name = \"x\"\nrun = [\"cli\", \"--mcp-config\", \"mine.json\"]\n[env]\nA = \"1\"\n[resume]\nargs = [\"-r\"]\n[agents]\nargs = [\"-a\"]\n\
                 [attach]\nimages = \"args\"\nfiles = \"args\"\n";
        let (p, _) = parse_provider(t, None).unwrap();
        assert!(p.answering().is_none() && !p.features().contains(&"answer"));
        let (p, _) = parse_provider(&format!("{t}[answer]\nrun = [\"cli\", \"--no-tools\"]\nenv = {{ B = \"2\" }}\n"), None).unwrap();
        assert!(p.features().contains(&"answer") && !p.only_answers);
        let a = p.answering().unwrap();
        assert_eq!((a.run.join(" ").as_str(), a.env.len(), a.only_answers), ("cli --no-tools", 2, true));
        assert!(a.resume.is_none() && a.agents.is_none() && a.permissions.is_none());
        assert_eq!((a.attach.as_ref().unwrap().images.as_deref(), a.attach.as_ref().unwrap().files.as_deref()), (None, Some("inline")));

        for bad in ["[answer]\nenv = { B = \"2\" }\n", "[permissions]\nmax = \"answer\"\n"] {
            assert!(parse_provider(&format!("{t}{bad}"), None).is_err(), "{bad}");
        }
        assert!(Mode::parse("answer").unwrap_err().to_string().contains("only for"));
    }

    #[test]
    #[cfg(windows)]
    fn a_profile_signs_in_to_its_own_folder() {
        let p = |env: &str, hint: &str| parse_provider(&format!("name = \"x\"\nrun = [\"claude\"]\n[env]\n{env}\n[auth]\nok = \"exit0\"\nrun = [\"claude\"]\nlogin_hint = \"{hint}\"\n"), None).unwrap().0.login_command().unwrap();
        assert_eq!(p("OTHER = \"1\"\nX_HOME = \"cred:x/y\"", "claude auth login"), "claude auth login", "no secrets");
        assert_eq!(p("CLAUDE_CONFIG_DIR = \"C:/Users/a b/.claude-work\"", "claude auth login"), "cmd /c \"set CLAUDE_CONFIG_DIR=C:\\Users\\a b\\.claude-work&& claude auth login\"");
        assert!(!p("CLAUDE_CONFIG_DIR = \"{home}/.claude-work\"", "claude auth login").contains('{'));
        assert_eq!(p("CODEX_HOME = \"C:/a&b\"", "codex login"), "codex login (after: set CODEX_HOME=C:\\a&b)");
        assert_eq!(p("CODEX_HOME = \"C:/a\"", "see CODEX_HOME"), "see CODEX_HOME");
    }

    #[test]
    fn mode_order() {
        assert!(Mode::Readonly < Mode::Ask && Mode::Ask < Mode::Auto && Mode::Auto < Mode::Allow);
    }
}
