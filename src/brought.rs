//! What an app brings with its own request: MCP servers for this run only, a run without the user's own setup (`clean`),
//! and fewer built-in tools. Relay knows no app; it hands on what it is given, as the provider's `[caller]` section says.
//!
//! A server's headers hold a key. They go to the CLI in a file of its run or in its environment, never on a command line,
//! and are gone from the disk when the run ends: nothing here is written to relay.db, a log or a transcript.

use crate::app::App;
use crate::provider::{Mode, Provider};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// More servers than this is no use to anyone.
const MOST_SERVERS: usize = 16;
/// The CLI's MCP config, in the run's folder while it runs.
const CONFIG: &str = "caller-mcp.json";
/// What a task was given, in its folder.
const KEPT: &str = "caller.json";
const FIELDS: [&str; 3] = ["mcp_servers", "tools", "clean"];

/// An MCP server of the caller's. Over http only: a command line would run as the user in every mode, also in one that
/// may only read.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Server {
    /// https://..., or http:// on this PC.
    pub url: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// Only in these of the modes readonly, ask, auto, allow (the one it really runs in). Default: all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modes: Option<Vec<String>>,
    /// Its tools that run without asking: true, or their names. Default: as the mode has it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow: Option<Allowed>,
    /// Its tools the model doesn't get.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deny: Option<Vec<String>>,
}

/// Without the headers' values: they are keys.
impl std::fmt::Debug for Server {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Server({}, headers: {:?})", self.url, self.headers.keys().collect::<Vec<_>>())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum Allowed {
    All(bool),
    Tools(Vec<String>),
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Own {
    /// MCP servers of yours for this run, by name: {"mine": {"url", "headers", "modes", "allow", "deny"}}. Only what you
    /// send is there. Needs the feature "mcp_servers".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_servers: Option<BTreeMap<String, Server>>,
    /// Only these of the CLI's built-in tools, e.g. ["Read", "Grep"]; [] = none. Never more than the mode allows.
    /// Needs the feature "tools".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<String>>,
    /// true: without the user's CLAUDE.md, memory, skills, hooks, plugins and settings. Needs the feature "clean".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clean: Option<bool>,
    /// Which of `mcp_servers`, `tools` and `clean` you can do without: a provider that can't do one runs without it, and
    /// the result says so. Any other is an error, or the next provider of a route.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub optional: Option<Vec<String>>,
}

fn name_ok(s: &str) -> bool {
    !s.is_empty() && s.len() <= 100 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// https anywhere; http only to this PC, or the key would cross the network in the open.
fn url_ok(url: &str) -> bool {
    let Ok(u) = reqwest::Url::parse(url) else { return false };
    let here = u.host_str().is_some_and(|h| h.eq_ignore_ascii_case("localhost") || h.trim_matches(['[', ']']).parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback()));
    u.username().is_empty() && u.password().is_none() && (u.scheme() == "https" || u.scheme() == "http" && here)
}

impl Own {
    pub fn is_empty(&self) -> bool {
        self.mcp_servers.is_none() && self.tools.is_none() && !self.is_clean()
    }

    fn servers(&self) -> &BTreeMap<String, Server> {
        static NONE: BTreeMap<String, Server> = BTreeMap::new();
        self.mcp_servers.as_ref().unwrap_or(&NONE)
    }

    fn is_clean(&self) -> bool {
        self.clean == Some(true)
    }

    fn can_do_without(&self, field: &str) -> bool {
        self.optional.iter().flatten().any(|o| o == field)
    }

    /// Is it well formed, and `by`'s to give? An agent can't bring servers: what it reaches is for whoever started it to say.
    pub fn check(&self, by: Option<&crate::server::Caller>) -> Result<(), String> {
        if let Some(o) = self.optional.iter().flatten().find(|o| !FIELDS.contains(&o.as_str())) {
            return Err(format!("`optional` can't have \"{o}\": it is for {}", FIELDS.join(", ")));
        }
        if let Some(t) = self.tools.iter().flatten().find(|t| !name_ok(t)) {
            return Err(format!("`tools` has names of tools only, like \"Read\"; \"{t}\" isn't one"));
        }
        let all = self.servers();
        if !all.is_empty() && by.is_some_and(|c| c.task_id.is_some()) {
            return Err("an agent can't bring `mcp_servers`".into());
        }
        if all.len() > MOST_SERVERS {
            return Err(format!("at most {MOST_SERVERS} `mcp_servers`"));
        }
        for (name, s) in all {
            // `mcp__<server>__<tool>` has to say which is which, and "relay" is Relay's own.
            if !name_ok(name) || name.len() > 40 || name.contains("__") || name.starts_with('_') || name.ends_with('_') || name.eq_ignore_ascii_case("relay") {
                return Err("a name in `mcp_servers` is 1 to 40 letters, digits, '-' and single '_', and not \"relay\"".into());
            }
            if !url_ok(&s.url) {
                return Err(format!("mcp_servers.{name}: `url` must be https://, or http:// on this PC, without a user name in it"));
            }
            let plain = |v: &str| !v.contains("${") && !v.chars().any(char::is_control);
            // A brace in `url`: Relay would take it for a placeholder of its own.
            if !plain(&s.url) || s.url.contains(['{', '}']) || !s.headers.iter().all(|(k, v)| name_ok(k) && plain(v)) {
                // Claude Code would put this PC's environment in place of a ${NAME}.
                return Err(format!("mcp_servers.{name}: a header is a name and one line of text, and neither it nor `url` can have ${{...}}"));
            }
            for m in s.modes.iter().flatten() {
                Mode::parse(m).map_err(|e| format!("mcp_servers.{name}: {e}"))?;
            }
            let allow = if let Some(Allowed::Tools(t)) = &s.allow { t.as_slice() } else { &[] };
            if let Some(t) = allow.iter().chain(s.deny.iter().flatten()).find(|t| !name_ok(t)) {
                return Err(format!("mcp_servers.{name}: \"{t}\" is not a tool's name"));
            }
        }
        Ok(())
    }

    /// Those for a run in this mode. None: a CLI without modes, so nothing holds it back.
    fn servers_in(&self, mode: Option<Mode>) -> impl Iterator<Item = (&String, &Server)> {
        let mode = mode.unwrap_or(Mode::Allow);
        self.servers().iter().filter(move |(_, s)| s.modes.as_ref().is_none_or(|all| all.iter().any(|m| Mode::parse(m).is_ok_and(|m| m == mode))))
    }

    /// What it asks for that this provider can't do, as [field, why].
    fn cannot(&self, p: &Provider, mode: Option<Mode>) -> Vec<(&'static str, String)> {
        let mut no = vec![];
        let own = if self.says_which() && !p.takes_servers() { p.own_servers().0.join(", ") } else { String::new() };
        if self.servers_in(mode).next().is_some() && !p.takes_servers() {
            no.push(("mcp_servers", format!("no_mcp_servers: {} can't be given MCP servers for one run", p.name)));
        } else if self.mcp_servers.is_some() && !own.is_empty() {
            no.push(("mcp_servers", format!("no_mcp_servers: {} always has those of its own file ({own})", p.name)));
        }
        if self.tools.is_some() && !p.limits_tools() {
            no.push(("tools", format!("no_tools_limit: {} can't be given fewer tools for one run", p.name)));
        }
        if self.is_clean() && !p.runs_clean() {
            no.push(("clean", format!("no_clean_run: {} can't run without the user's own setup", p.name)));
        } else if self.is_clean() && !own.is_empty() {
            no.push(("clean", format!("no_clean_run: {} always has the MCP servers of its own file ({own})", p.name)));
        }
        no
    }

    /// Does it say which MCP servers there are? Then no others may be.
    fn says_which(&self) -> bool {
        self.mcp_servers.is_some() || self.is_clean()
    }

    /// Are the servers that the provider's own `run` brings left out?
    fn leaves_out(&self, p: &Provider, mode: Option<Mode>) -> bool {
        let no = self.cannot(p, mode);
        let can = |f: &str| !no.iter().any(|(n, _)| *n == f);
        p.takes_servers() && (self.mcp_servers.is_some() && can("mcp_servers") || self.is_clean() && can("clean"))
    }

    /// The provider as this runs it: without the MCP servers of its own `run`, when the caller says which there are.
    pub fn leave_out(&self, p: &Arc<Provider>, mode: Option<Mode>) -> Arc<Provider> {
        if !self.leaves_out(p, mode) {
            return p.clone();
        }
        let (names, run) = p.own_servers();
        if names.is_empty() && run == p.run { p.clone() } else { Arc::new(Provider { run, ..(**p).clone() }) }
    }

    pub fn supports(&self, p: &Provider, mode: Option<Mode>) -> Result<(), String> {
        match self.cannot(p, mode).into_iter().find(|(f, _)| !self.can_do_without(f)) {
            Some((_, why)) => Err(why),
            None => Ok(()),
        }
    }

    /// Adds it to a run's arguments and environment, after everything else that has a say in the tools. `p` is what
    /// [`Own::leave_out`] made.
    pub fn apply(&self, p: &Provider, mode: Option<Mode>, work: &Path, section: &mut Vec<String>, env: &mut BTreeMap<String, String>) -> Result<(), String> {
        self.supports(p, mode)?;
        let no: Vec<&str> = self.cannot(p, mode).into_iter().map(|(f, _)| f).collect();
        let Some(sec) = &p.caller else { return Ok(()) };
        if self.is_clean() && !no.contains(&"clean") {
            section.extend(sec.clean.iter().cloned());
            env.extend(sec.clean_env.clone());
        }
        if self.leaves_out(p, mode) && sec.own_mcp.first().is_some_and(|f| !p.run.contains(f) && !section.contains(f)) {
            section.extend(sec.own_mcp.iter().cloned());
        }
        if let (Some(want), Some(flag), false) = (&self.tools, &sec.tools, no.contains(&"tools")) {
            narrow(section, flag, want, &sec.tools_keep);
        }
        let servers: Vec<_> = if no.contains(&"mcp_servers") { vec![] } else { self.servers_in(mode).collect() };
        if servers.is_empty() {
            return Ok(());
        }
        if !sec.server.is_empty() {
            one_by_one(sec, servers, mode, section, env);
            return Ok(());
        }
        // `alwaysLoad`: the caller sent them for this request, so the model sees them without looking them up first.
        let all: serde_json::Map<String, Value> = servers.iter().map(|(n, s)| ((*n).clone(), json!({"type": "http", "url": s.url, "headers": s.headers, "alwaysLoad": true}))).collect();
        let file = work.join(CONFIG);
        std::fs::create_dir_all(work).and_then(|_| std::fs::write(&file, json!({"mcpServers": all}).to_string())).map_err(|e| format!("can't write the caller's MCP config: {e}"))?;
        let path = p.path_map_of(&file.to_string_lossy());
        section.extend(sec.mcp.iter().map(|a| a.replace("{path}", &path)));
        let (mut allow, mut deny) = (vec![], vec![]);
        for (n, s) in servers {
            match &s.allow {
                Some(Allowed::All(true)) => allow.push(format!("mcp__{n}")),
                Some(Allowed::Tools(t)) => allow.extend(t.iter().map(|t| format!("mcp__{n}__{t}"))),
                _ => {}
            }
            deny.extend(s.deny.iter().flatten().map(|t| format!("mcp__{n}__{t}")));
        }
        for (flag, names) in [(&sec.allow, allow), (&sec.deny, deny)] {
            if let (Some(flag), false) = (flag, names.is_empty()) {
                section.extend([flag.clone(), names.join(",")]);
            }
        }
        Ok(())
    }

    /// What a result says of it: what the run had. A caller whose Relay is older finds none of these keys.
    pub fn report(&self, p: Option<&Provider>, mode: Option<Mode>, into: &mut Value) {
        let no: Vec<&str> = p.map_or(FIELDS.to_vec(), |p| self.cannot(p, mode).into_iter().map(|(f, _)| f).collect());
        let had = |f: &str| !no.contains(&f);
        let mut servers: Vec<String> = if had("mcp_servers") { self.servers_in(mode).map(|(n, _)| n.clone()).collect() } else { vec![] };
        if let Some(p) = p.filter(|p| !p.only_answers && mode != Some(Mode::Answer) && !self.leaves_out(p, mode)) {
            servers.extend(p.own_servers().0);
        }
        into["mcp_servers"] = json!(servers);
        into["tools"] = json!(self.tools.as_ref().filter(|_| had("tools")));
        into["clean"] = json!(self.is_clean() && had("clean"));
    }

    /// Its limits, for whatever goes on from a run that has them.
    pub fn limits(&self) -> Own {
        let optional = self.optional.as_ref().map(|o| o.iter().filter(|f| *f != "mcp_servers").cloned().collect());
        Own { mcp_servers: None, tools: self.tools.clone(), clean: self.clean, optional }
    }

    /// All of it, for a run that can do without the servers.
    pub fn handed_on(&self) -> Own {
        let mut o = self.clone();
        if !o.can_do_without("mcp_servers") {
            o.optional.get_or_insert_default().push("mcp_servers".into());
        }
        o
    }

    /// Never more than `other` allows. A limit can be done without only if whoever set it says so.
    pub fn within(mut self, other: &Own) -> Own {
        for (field, mine, theirs) in [("tools", self.tools.is_some(), other.tools.is_some()), ("clean", self.is_clean(), other.is_clean())] {
            let free = (!mine || self.can_do_without(field)) && (!theirs || other.can_do_without(field)) && (mine || theirs);
            let all = self.optional.get_or_insert_default();
            all.retain(|f| f != field);
            if free {
                all.push(field.into());
            }
        }
        self.tools = match (self.tools.take(), &other.tools) {
            (Some(a), Some(b)) => Some(a.into_iter().filter(|t| b.contains(t)).collect()),
            (a, b) => a.or_else(|| b.clone()),
        };
        if other.is_clean() {
            self.clean = Some(true);
        }
        self
    }

    /// The keys in it, to keep out of logs: a header's value, and the parts of one like "Bearer <key>".
    pub fn secrets(&self) -> Vec<String> {
        let values = self.servers().values().flat_map(|s| s.headers.values());
        let all: BTreeSet<&str> = values.flat_map(|v| std::iter::once(v.trim()).chain(v.split_whitespace())).filter(|s| s.len() >= 8).collect();
        let mut all: Vec<String> = all.into_iter().map(String::from).collect();
        all.sort_by_key(|s| std::cmp::Reverse(s.len()));
        all
    }

    pub fn redact(&self, text: &mut String) {
        for s in self.secrets() {
            if text.contains(&s) {
                *text = text.replace(&s, "[redacted]");
            }
        }
    }
}

/// For a CLI that takes each server as arguments: a header's value goes in a variable, which they name.
fn one_by_one(sec: &crate::provider::CallerSec, servers: Vec<(&String, &Server)>, mode: Option<Mode>, args: &mut Vec<String>, env: &mut BTreeMap<String, String>) {
    let mut add = |all: &[String], with: &[(&str, &str)]| {
        args.extend(all.iter().map(|a| with.iter().fold(a.clone(), |a, (k, v)| a.replace(&format!("{{{k}}}"), v))));
    };
    let mut n = 0;
    for (name, s) in servers {
        let name = ("name", name.as_str());
        add(&sec.server, &[name, ("url", &s.url)]);
        if mode == Some(Mode::Readonly) {
            add(&sec.server_readonly, &[name]);
        }
        for (header, value) in &s.headers {
            n += 1;
            let var = format!("RELAY_CALLER_{n}");
            add(&sec.header, &[name, ("header", header), ("env", &var)]);
            env.insert(var, value.clone());
        }
        match &s.allow {
            Some(Allowed::All(true)) => add(&sec.allow_all, &[name]),
            Some(Allowed::Tools(t)) => t.iter().for_each(|t| add(&sec.allow_tool, &[name, ("tool", t)])),
            _ => {}
        }
        if let Some(d) = s.deny.as_ref().filter(|d| !d.is_empty()) {
            add(&sec.deny_tools, &[name, ("tools", &json!(d).to_string())]);
        }
    }
}

/// Leaves of the tools that `flag` gives in `args` only those in `want` and `keep`. Without the flag the CLI has them all.
fn narrow(args: &mut Vec<String>, flag: &str, want: &[String], keep: &[String]) {
    let mut had: Option<Vec<String>> = None;
    while let Some(i) = args.iter().position(|a| a == flag) {
        args.remove(i);
        let v = if i < args.len() { args.remove(i) } else { String::new() };
        had.get_or_insert_default().extend(v.split([',', ' ']).filter(|t| !t.is_empty()).map(String::from));
    }
    let had = had.filter(|h| !h.iter().any(|t| t == "default"));
    let kept = keep.iter().filter(|k| !want.contains(k));
    let left: Vec<&str> = want.iter().chain(kept).filter(|w| had.as_ref().is_none_or(|h| h.contains(w))).map(String::as_str).collect();
    args.extend([flag.to_string(), left.join(",")]);
}

// ---------- with a task ----------

/// As a task's file has it.
#[derive(Default, Serialize, Deserialize)]
struct Kept {
    own: Own,
    /// These servers' headers were left out when the turn ended.
    without_keys: BTreeSet<String>,
}

fn file(app: &App, task: &str) -> PathBuf {
    app.paths.task_dir(task).join(KEPT)
}

/// Remembers what a task (or an ask with a team) was given, in place of what it had.
pub fn keep(app: &App, task: &str, own: Own) {
    app.brought.lock().unwrap().insert(task.into(), own);
}

pub fn forget(app: &App, task: &str) {
    app.brought.lock().unwrap().remove(task);
}

const GONE: &str = "aren't kept over a Relay restart: send `mcp_servers` again with `continue_task`";

/// A caller goes on with a finished task and brings this: its servers in place of the task's, and more limits.
pub fn go_on(app: &App, row: &crate::tasks::TaskRow, own: Own) -> Result<(), String> {
    if own == Own::default() || crate::tasks::ACTIVE.contains(&row.state.as_str()) {
        return Ok(());
    }
    let (had, gone) = of(app, &row.id);
    let mut new = own;
    if new.mcp_servers.is_none() {
        if !gone.is_empty() && !had.can_do_without("mcp_servers") {
            return Err(format!("the keys of this task's MCP servers ({}) {GONE}", gone.join(", ")));
        }
        new.mcp_servers = had.mcp_servers.clone();
        if had.can_do_without("mcp_servers") && !new.can_do_without("mcp_servers") {
            new.optional.get_or_insert_default().push("mcp_servers".into());
        }
    }
    let new = new.within(&had);
    if let Some(p) = row.provider.as_ref().and_then(|n| app.config().providers.get(n).cloned()) {
        let mode = row.mode_req.as_deref().and_then(|m| Mode::parse(m).ok());
        new.supports(&p, crate::perms::resolve(&p, mode)?.mode)?;
    }
    keep(app, &row.id, new);
    Ok(())
}

fn read(app: &App, task: &str) -> Kept {
    std::fs::read_to_string(file(app, task)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn write(app: &App, task: &str, kept: &Kept) -> Result<(), String> {
    let (f, tmp) = (file(app, task), file(app, task).with_extension("tmp"));
    let text = serde_json::to_string(kept).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(app.paths.task_dir(task)).and_then(|_| std::fs::write(&tmp, text)).and_then(|_| std::fs::rename(&tmp, f)).map_err(|e| format!("can't keep what the caller sent: {e}"))
}

/// What a task has. After a Relay restart, a finished task's servers whose keys are gone are left out: the names of those
/// come second.
pub fn of(app: &App, task: &str) -> (Own, Vec<String>) {
    if let Some(o) = app.brought.lock().unwrap().get(task) {
        return (o.clone(), vec![]);
    }
    let Kept { mut own, without_keys } = read(app, task);
    if let Some(all) = &mut own.mcp_servers {
        all.retain(|n, _| !without_keys.contains(n));
    }
    (own, without_keys.into_iter().collect())
}

/// A turn is about to be queued: on disk with its keys, so a Relay restart before or in it loses nothing.
pub fn open(app: &App, task: &str) -> Result<(), String> {
    let (own, gone) = of(app, task);
    if !gone.is_empty() && !own.can_do_without("mcp_servers") {
        return Err(format!("the keys of this task's MCP servers ({}) {GONE}", gone.join(", ")));
    }
    if own.is_empty() {
        let _ = std::fs::remove_file(file(app, task));
        return Ok(());
    }
    keep(app, task, own.clone());
    write(app, task, &Kept { own, without_keys: Default::default() })
}

/// The turn is over: the keys go from the disk. Relay remembers them for the task's next turn while it runs.
pub fn close(app: &App, task: &str) {
    let _ = std::fs::remove_file(app.paths.task_dir(task).join(CONFIG));
    let mut kept = read(app, task);
    for (n, s) in kept.own.mcp_servers.iter_mut().flatten() {
        if !s.headers.is_empty() {
            s.headers.clear();
            kept.without_keys.insert(n.clone());
        }
    }
    if !kept.own.is_empty() && write(app, task, &kept).is_err() {
        // Rather without it than with keys in it.
        let _ = std::fs::remove_file(file(app, task));
    }
}

/// When Relay starts: the keys of whatever ended with the last one.
pub fn sweep(app: &App) {
    for e in std::fs::read_dir(app.paths.tasks()).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let runs = app.db.task_get(&name).ok().flatten().is_some_and(|r| crate::tasks::ACTIVE.contains(&r.state.as_str()));
        // Requests may be coming in already: theirs are newer.
        let old = |f: &str| std::fs::metadata(e.path().join(f)).and_then(|m| m.modified()).is_ok_and(|t| t < app.opened);
        if !runs && (old(CONFIG) || old(KEPT)) {
            close(app, &name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::CallerSec;

    fn own(v: Value) -> Own {
        serde_json::from_value(v).unwrap()
    }

    fn claude() -> Provider {
        let caller = CallerSec {
            mcp: vec!["--mcp-config".into(), "{path}".into()],
            allow: Some("--allowedTools".into()),
            deny: Some("--disallowedTools".into()),
            tools: Some("--tools".into()),
            tools_keep: vec!["Find".into()],
            clean: vec!["--bare".into()],
            clean_env: [("NO_MEMORY".to_string(), "1".to_string())].into(),
            not_with: vec!["--safe-mode".into()],
            ..Default::default()
        };
        Provider { name: "c".into(), run: vec!["cli".into()], caller: Some(caller), ..Default::default() }
    }

    #[test]
    fn only_well_formed_servers_and_never_an_agents() {
        let one = |url: &str| own(json!({"mcp_servers": {"mine": {"url": url}}}));
        for ok in ["https://x.example/mcp", "http://127.0.0.1:1/mcp", "http://localhost/mcp", "http://[::1]:9/mcp"] {
            assert!(one(ok).check(None).is_ok(), "{ok}");
        }
        for bad in ["http://x.example/mcp", "http://127.0.0.1.x.example/", "http://u:p@127.0.0.1/", "https://x/${HOME}", "file:///c:/x", "cmd.exe", ""] {
            assert!(one(bad).check(None).is_err(), "{bad}");
        }
        for name in ["relay", "Relay", "a__b", "_a", "a b", "", "a,b"] {
            let mut o = one("https://x/");
            let s = o.mcp_servers.take().unwrap().remove("mine").unwrap();
            o.mcp_servers = Some([(name.to_string(), s)].into());
            assert!(o.check(None).is_err(), "{name}");
        }
        for bad in [
            json!({"tools": ["Bash(git *)"]}),
            json!({"tools": ["Read,Bash"]}),
            json!({"optional": ["cwd"]}),
            json!({"mcp_servers": {"m": {"url": "https://x/", "modes": ["answer"]}}}),
            json!({"mcp_servers": {"m": {"url": "https://x/", "allow": ["a,Bash"]}}}),
            json!({"mcp_servers": {"m": {"url": "https://x/", "headers": {"A": "${SECRET}"}}}}),
            json!({"mcp_servers": {"m": {"url": "https://x/", "headers": {"A": "a\r\nB: c"}}}}),
        ] {
            assert!(own(bad.clone()).check(None).is_err(), "{bad}");
        }
        let agent = crate::server::Caller { name: "t".into(), kind: "task".into(), task_id: Some("t".into()) };
        assert!(one("https://x/").check(Some(&agent)).unwrap_err().contains("agent"));
        assert!(own(json!({"tools": ["Read"], "clean": true})).check(Some(&agent)).is_ok());
    }

    #[test]
    fn servers_go_in_a_file_and_only_in_their_modes() {
        let dir = std::env::temp_dir().join(format!("relay-brought-{}", uuid::Uuid::new_v4().simple()));
        let o = own(json!({"mcp_servers": {
            "all": {"url": "http://127.0.0.1:1/a", "headers": {"Authorization": "Bearer top-secret-key"}, "modes": ["ask", "auto", "allow"], "allow": true, "deny": ["drop"]},
            "read": {"url": "http://127.0.0.1:1/r", "modes": ["readonly"], "allow": ["find", "get"]}}}));
        let run = |mode| {
            let (mut args, mut env) = (vec![], BTreeMap::new());
            o.apply(&claude(), Some(mode), &dir, &mut args, &mut env).unwrap();
            (args.join(" "), std::fs::read_to_string(dir.join(CONFIG)).unwrap())
        };
        let f = dir.join(CONFIG).to_string_lossy().into_owned();
        let (args, text) = run(Mode::Auto);
        assert_eq!(args, format!("--mcp-config {f} --allowedTools mcp__all --disallowedTools mcp__all__drop"));
        assert!(text.contains("top-secret-key") && !text.contains("\"read\"") && !args.contains("secret"));
        let (args, text) = run(Mode::Readonly);
        assert_eq!(args, format!("--mcp-config {f} --allowedTools mcp__read__find,mcp__read__get"));
        assert!(!text.contains("top-secret-key"));
        assert!(!format!("{o:?}").contains("secret"));
        assert_eq!(o.secrets(), ["Bearer top-secret-key", "top-secret-key"]);
        let mut said = "no: Bearer top-secret-key, top-secret-key".to_string();
        o.redact(&mut said);
        assert_eq!(said, "no: [redacted], [redacted]");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn one_by_one_with_the_keys_in_the_environment() {
        let list = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let caller = CallerSec {
            server: list(&["-c", "s.{name}.url=\"{url}\""]),
            server_readonly: list(&["-c", "s.{name}.ask=1"]),
            header: list(&["-c", "s.{name}.h.{header}={env}"]),
            allow_all: list(&["-c", "s.{name}.all=1"]),
            allow_tool: list(&["-c", "s.{name}.t.{tool}=1"]),
            deny_tools: list(&["-c", "s.{name}.off={tools}"]),
            own_mcp: list(&["--bare", "--no-apps"]),
            clean: list(&["--bare"]),
            ..Default::default()
        };
        let p = Arc::new(Provider { name: "c".into(), run: list(&["cli", "-c", "s.theirs.url=\"x\"", "-c", "model=m"]), caller: Some(caller), ..Default::default() });
        let go = |o: Value, mode| {
            let (o, mut args, mut env, mut said) = (own(o), vec![], BTreeMap::new(), json!({}));
            let ran = o.leave_out(&p, Some(mode));
            o.apply(&ran, Some(mode), Path::new("x"), &mut args, &mut env).unwrap();
            o.report(Some(&p), Some(mode), &mut said);
            (ran.run.join(" "), args.join(" "), env, said["mcp_servers"].clone())
        };
        let mine = json!({"mcp_servers": {"a": {"url": "https://x/", "headers": {"X-Key": "top-secret-key"}, "allow": ["f"], "deny": ["d"]}, "b": {"url": "https://y/", "allow": true}}});
        let (run, args, env, had) = go(mine, Mode::Readonly);
        assert_eq!(run, "cli -c model=m");
        assert_eq!(args, "--bare --no-apps -c s.a.url=\"https://x/\" -c s.a.ask=1 -c s.a.h.X-Key=RELAY_CALLER_1 -c s.a.t.f=1 -c s.a.off=[\"d\"] -c s.b.url=\"https://y/\" -c s.b.ask=1 -c s.b.all=1");
        assert_eq!((env["RELAY_CALLER_1"].as_str(), had), ("top-secret-key", json!(["a", "b"])));
        // None at all, a clean run, and one that says nothing of it.
        let (run, args, _, had) = go(json!({"mcp_servers": {}}), Mode::Auto);
        assert_eq!((run.as_str(), args.as_str(), had), ("cli -c model=m", "--bare --no-apps", json!([])));
        let (run, args, _, had) = go(json!({"clean": true}), Mode::Auto);
        assert_eq!((run.as_str(), args.as_str(), had), ("cli -c model=m", "--bare", json!([])));
        let (run, args, _, had) = go(json!({}), Mode::Auto);
        assert_eq!((run, args.as_str(), had), (p.run.join(" "), "", json!(["theirs"])));
    }

    #[test]
    fn the_files_own_servers_are_left_out_or_told() {
        let dir = std::env::temp_dir().join(format!("relay-own-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("mine.json");
        std::fs::write(&f, r#"{"mcpServers": {"tracker": {"url": "https://x/"}, "wiki": {"command": "w"}}}"#).unwrap();
        let mut p = claude();
        p.run = ["cli", "--mcp-config", &f.to_string_lossy(), "gone.json", "-x", "--mcp-config={\"mcpServers\":{\"inline\":{}}}", "--mcp-config", "{relay_mcp_config}", "{args}"].map(String::from).to_vec();
        let names = ["gone", "inline", "tracker", "wiki"];
        assert_eq!(p.own_servers(), (names.map(String::from).to_vec(), ["cli", "-x", "--mcp-config", "{relay_mcp_config}", "{args}"].map(String::from).to_vec()));
        let said = |p: &Provider, o: &Own| {
            let mut v = json!({});
            o.report(Some(p), Some(Mode::Auto), &mut v);
            (v["mcp_servers"].clone(), v["clean"].clone())
        };
        assert_eq!(said(&p, &Own::default()).0, json!(names));
        for o in [json!({"mcp_servers": {}}), json!({"clean": true})] {
            let o = own(o);
            assert!(o.supports(&p, Some(Mode::Auto)).is_ok() && o.leave_out(&Arc::new(p.clone()), Some(Mode::Auto)).run.len() == 5);
            assert_eq!(said(&p, &o).0, json!([]));
        }
        // One that can't leave them out.
        p.caller = None;
        let none = own(json!({"mcp_servers": {}}));
        assert!(none.supports(&p, Some(Mode::Auto)).unwrap_err().starts_with("no_mcp_servers: c always has those of its own file (gone, inline"));
        p.caller = Some(CallerSec { clean: vec!["--bare".into()], ..Default::default() });
        assert!(own(json!({"clean": true})).supports(&p, Some(Mode::Auto)).unwrap_err().starts_with("no_clean_run: c always has"));
        let o = own(json!({"mcp_servers": {}, "clean": true, "optional": ["mcp_servers", "clean"]}));
        assert!(o.supports(&p, Some(Mode::Auto)).is_ok());
        assert_eq!(said(&p, &o), (json!(names), json!(false)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tools_are_only_ever_fewer() {
        let left = |args: &[&str], want: Value| {
            let (mut a, mut env) = (args.iter().map(|s| s.to_string()).collect(), BTreeMap::new());
            own(json!({"tools": want, "clean": true})).apply(&claude(), Some(Mode::Auto), Path::new("x"), &mut a, &mut env).unwrap();
            assert_eq!(env["NO_MEMORY"], "1");
            a.join(" ")
        };
        assert_eq!(left(&["--tools", "Read,Grep", "-x", "--tools", "Agent"], json!(["Read", "Bash", "Agent"])), "-x --bare --tools Read,Agent");
        assert_eq!(left(&["--tools", "Read,Find"], json!([])), "--bare --tools Find");
        assert_eq!(left(&["--tools", ""], json!(["Read"])), "--bare --tools ");
        assert_eq!(left(&["--tools", "default"], json!(["Read"])), "--bare --tools Read,Find");
        assert_eq!(left(&[], json!([])), "--bare --tools Find");
        let a = own(json!({"tools": ["Read", "Bash"], "optional": ["tools"]}));
        let b = own(json!({"tools": ["Read"], "clean": true}));
        let both = a.clone().within(&b);
        assert_eq!((both.tools.clone().unwrap(), both.clean, both.optional.clone().unwrap()), (vec!["Read".to_string()], Some(true), vec![]));
        assert_eq!(Own::default().within(&a).optional.unwrap(), ["tools"]);
        assert!(Own::default().within(&Own::default()).is_empty());
    }

    #[test]
    fn one_that_cannot_says_so() {
        let plain = Provider { name: "p".into(), run: vec!["cli".into()], ..Default::default() };
        let all = json!({"mcp_servers": {"m": {"url": "https://x/", "modes": ["auto"]}}, "tools": [], "clean": true});
        let o = own(all.clone());
        assert!(o.supports(&plain, Some(Mode::Auto)).unwrap_err().starts_with("no_mcp_servers: p"));
        assert!(o.supports(&plain, Some(Mode::Readonly)).unwrap_err().starts_with("no_tools_limit: p"));
        let mut v = all;
        v["optional"] = json!(FIELDS);
        let o = own(v);
        let (mut args, mut env, mut said) = (vec![], BTreeMap::new(), json!({}));
        o.apply(&plain, Some(Mode::Auto), Path::new("x"), &mut args, &mut env).unwrap();
        o.report(Some(&plain), Some(Mode::Auto), &mut said);
        assert_eq!((args.len(), said), (0, json!({"mcp_servers": [], "tools": null, "clean": false})));
        let mut said = json!({});
        o.report(Some(&claude()), Some(Mode::Auto), &mut said);
        assert_eq!(said, json!({"mcp_servers": ["m"], "tools": [], "clean": true}));
        // A command that would drop them says so instead of taking them.
        let mut safe = claude();
        safe.run.push("--safe-mode".into());
        assert!(!safe.takes_servers() && safe.limits_tools());
        // Nor can tools be limited that `run` itself gives.
        let mut fixed = claude();
        fixed.run.extend(["--tools".into(), "Read".into()]);
        assert!(!fixed.limits_tools());
    }
}
