//! Shared service state: config loading, reachability checks, auth status,
//! bench, route expansion and the fallback executor.

use crate::db::{BenchRow, CallRow, Db};
use crate::matcher::AuthOk;
use crate::paths::Paths;
use crate::perms::{self, ModeChoice};
use crate::provider::{self, Loaded, Mode, Provider, RelayToml, RoutesToml};
use crate::run::{FailKind, Outcome};
use chrono::{Duration as CDuration, Utc};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

pub struct Config {
    pub relay: RelayToml,
    pub providers: BTreeMap<String, Arc<Provider>>,
    pub templates: Vec<Loaded>,
    pub errors: Vec<(String, String)>,
    pub routes: RoutesToml,
    pub route_error: Option<String>,
}

/// What a template is waiting for: an `endpoint`, or its CLI.
pub fn template_note(t: &Loaded) -> String {
    if t.needs_endpoint {
        return "set `endpoint` in its file (or copy it under a new name with one) to use it".into();
    }
    let cli = t.provider.run.first().cloned().unwrap_or_default();
    if crate::spawn::resolve(&cli).is_ok() {
        format!("`{cli}` is installed now: run `relay install` (or restart Relay) to turn it on")
    } else {
        format!("`{cli}` is not installed: {}", crate::install::install_hint(&cli))
    }
}

impl Config {
    pub fn provider(&self, name: &str) -> Result<Arc<Provider>, String> {
        if let Some(p) = self.providers.get(name) {
            return Ok(p.clone());
        }
        if let Some(t) = self.templates.iter().find(|t| t.provider.name == name) {
            return Err(format!("{name} is a template: {}", template_note(t)));
        }
        if let Some((_, e)) = self.errors.iter().find(|(n, _)| n == name) {
            return Err(format!("{name}.toml has an error: {e}"));
        }
        Err(format!("unknown provider '{name}'"))
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct AuthStatus {
    pub state: String, // signed_in | signed_out | not_applicable | unknown
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub login_hint: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Skip {
    pub target: String,
    pub reason: String,
}

#[derive(Debug, Clone)]
pub struct Target {
    pub provider: Arc<Provider>,
    pub model: Option<String>,
}

impl Target {
    pub fn label(&self) -> String {
        match &self.model {
            Some(m) => format!("{}:{}", self.provider.name, m),
            None => self.provider.name.clone(),
        }
    }
    pub fn bench_model(&self) -> String {
        self.model.clone().or_else(|| self.provider.default_model()).unwrap_or_default()
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ExecResult {
    pub outcome: Outcome,
    pub provider: String,
    pub model: Option<String>,
    pub mode: Option<Mode>,
    pub skipped: Vec<Skip>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

pub struct App {
    pub paths: Paths,
    pub db: Db,
    check_cache: Mutex<HashMap<String, (Instant, Result<(), String>)>>,
    pub last_unreachable: Mutex<HashMap<String, (String, String)>>,
    /// The agents of running asks that `stop_agent` can stop, by their id.
    pub agent_stops: Mutex<HashMap<String, crate::tools::AgentStop>>,
    /// The teams of running asks, by the ask's id.
    pub teams: Mutex<HashMap<String, Arc<crate::named::Team>>>,
    /// What the agents of ended asks last worked on, for the next ask of their conversation.
    pub team_past: Mutex<HashMap<crate::named::Known, crate::named::Past>>,
    /// What the callers of tasks brought, with its keys ([`crate::brought`]).
    pub brought: Mutex<HashMap<String, crate::brought::Own>>,
    pub opened: std::time::SystemTime,
    /// The questions being answered, as a restart names them.
    pub asks: Mutex<HashMap<uuid::Uuid, String>>,
    auth_cache: Mutex<HashMap<String, (Instant, AuthStatus)>>,
    pub answer_checks: crate::answer_check::Checks,
    pub shutdown: CancellationToken,
    pub port: Mutex<u16>,
    pub ext: crate::tasks::TaskState,
    /// Set by POST /admin/restart: `relay serve` exits with code 75 so relayw restarts it.
    pub restart_requested: std::sync::atomic::AtomicBool,
}

pub fn bench_duration(strikes: i64) -> CDuration {
    let mins = 10i64.saturating_mul(1i64 << (strikes.clamp(1, 20) - 1));
    CDuration::minutes(mins.min(6 * 60))
}

impl App {
    /// The provider as it runs in a mode.
    pub fn ran(&self, provider: &str, mode: Option<Mode>) -> Option<Provider> {
        let p = self.config().providers.get(provider).cloned()?;
        if mode == Some(Mode::Answer) { p.answering() } else { Some((*p).clone()) }
    }

    pub fn open(paths: Paths) -> anyhow::Result<Arc<App>> {
        paths.ensure()?;
        let db = Db::open(&paths.db())?;
        crate::tasks::migrate(&db)?;
        crate::team::migrate(&db)?;
        Ok(Arc::new(App {
            paths,
            db,
            check_cache: Mutex::new(HashMap::new()),
            last_unreachable: Mutex::new(HashMap::new()),
            agent_stops: Mutex::new(HashMap::new()),
            teams: Mutex::new(HashMap::new()),
            team_past: Mutex::new(HashMap::new()),
            brought: Mutex::new(HashMap::new()),
            opened: std::time::SystemTime::now(),
            asks: Mutex::new(HashMap::new()),
            auth_cache: Mutex::new(HashMap::new()),
            answer_checks: Default::default(),
            shutdown: CancellationToken::new(),
            port: Mutex::new(0),
            ext: crate::tasks::TaskState::default(),
            restart_requested: std::sync::atomic::AtomicBool::new(false),
        }))
    }

    /// Config is read fresh on every call (files are small), so hand edits apply at once.
    /// Looks for CLIs installed since the last look ([`crate::install::scan`]).
    pub async fn scan(&self) {
        let paths = self.paths.clone();
        if let Ok(on) = tokio::task::spawn_blocking(move || crate::install::scan(&paths)).await {
            for name in on {
                tracing::info!("{name}: its CLI is installed now, provider turned on");
            }
        }
    }

    pub fn config(&self) -> Config {
        let relay = std::fs::read_to_string(self.paths.relay_toml())
            .ok()
            .and_then(|t| toml::from_str::<RelayToml>(&t).ok())
            .unwrap_or_default();
        let (pdir, tdir) = (self.paths.providers(), self.paths.templates());
        let (loaded, mut errors) = provider::load_dir(&pdir, &[&tdir]);
        let (tmpl, terr) = provider::load_dir(&tdir, &[&pdir]);
        errors.extend(terr);
        let mut providers = BTreeMap::new();
        let mut templates = Vec::new();
        for l in loaded {
            if l.template {
                templates.push(l);
            } else {
                providers.insert(l.provider.name.clone(), Arc::new(l.provider));
            }
        }
        templates.extend(tmpl.into_iter().map(|mut l| {
            l.template = true;
            l
        }));
        let (routes, route_error) = match std::fs::read_to_string(self.paths.routes_toml()) {
            Ok(t) => match toml::from_str::<RoutesToml>(&t) {
                Ok(r) => (r, None),
                Err(e) => (RoutesToml::default(), Some(format!("routes.toml: {e}"))),
            },
            Err(_) => (RoutesToml::default(), None),
        };
        Config { relay, providers, templates, errors, routes, route_error }
    }

    // ---------- reachability ----------

    pub async fn check(&self, p: &Provider) -> Result<(), String> {
        if let Some((at, r)) = self.check_cache.lock().unwrap().get(&p.name) {
            if at.elapsed() < Duration::from_secs(5) {
                return r.clone();
            }
        }
        let r = self.check_fresh(p).await;
        self.check_cache.lock().unwrap().insert(p.name.clone(), (Instant::now(), r.clone()));
        if let Err(reason) = &r {
            self.last_unreachable
                .lock()
                .unwrap()
                .insert(p.name.clone(), (reason.clone(), crate::db::now()));
        }
        r
    }

    async fn check_fresh(&self, p: &Provider) -> Result<(), String> {
        let mut vars = crate::run::base_vars(p, None, &std::env::temp_dir());
        vars.set("pid", std::process::id().to_string());
        if !p.is_builtin_runner() {
            if let Some(first) = p.run.first() {
                if !first.contains('{') {
                    crate::spawn::resolve(first).map_err(|e| format!("{e}"))?;
                }
            }
        }
        let timeout = Duration::from_secs_f64(p.check.as_ref().and_then(|c| c.timeout_s).unwrap_or(5.0));
        let url = match &p.check {
            Some(c) => c.url.clone(),
            None if p.is_builtin_runner() => Some("{endpoint}/api/version".into()),
            None => None,
        };
        if let Some(u) = url {
            let u = vars.subst(&u).map_err(|e| format!("{e}"))?;
            reqwest::Client::new()
                .get(&u)
                .timeout(timeout)
                .send()
                .await
                .map_err(|e| crate::ollama::describe_conn_error(&u, &e))?;
        }
        if let Some(c) = &p.check {
            if !c.run.is_empty() {
                let argv = vars.subst_all(&c.run).map_err(|e| format!("{e}"))?;
                let env = crate::run::provider_env(p, &vars).map_err(|e| format!("{e:#}"))?;
                let (ok, out, err) = crate::spawn::run_capture(&argv, &std::env::temp_dir(), &env, timeout)
                    .await
                    .map_err(|e| format!("check command: {e:#}"))?;
                if !ok {
                    let last = err.lines().chain(out.lines()).filter(|l| !l.trim().is_empty()).last().unwrap_or("").trim().to_string();
                    return Err(format!("check command failed: {last}"));
                }
            }
        }
        Ok(())
    }

    // ---------- auth ----------

    pub async fn auth_status(&self, p: &Provider, fresh: bool) -> AuthStatus {
        if !fresh {
            if let Some((at, s)) = self.auth_cache.lock().unwrap().get(&p.name) {
                if at.elapsed() < Duration::from_secs(60) {
                    return s.clone();
                }
            }
        }
        let s = self.auth_fresh(p).await;
        self.auth_cache.lock().unwrap().insert(p.name.clone(), (Instant::now(), s.clone()));
        s
    }

    async fn auth_fresh(&self, p: &Provider) -> AuthStatus {
        let Some(a) = &p.auth else {
            return AuthStatus { state: "not_applicable".into(), detail: None, login_hint: None };
        };
        let hint = p.login_command();
        let st = |ok: bool, detail: Option<String>| AuthStatus {
            state: if ok { "signed_in" } else { "signed_out" }.into(),
            detail,
            login_hint: if ok { None } else { hint.clone() },
        };
        let matcher = match AuthOk::parse(a.ok.as_deref().unwrap_or("")) {
            Ok(m) => m,
            Err(e) => return AuthStatus { state: "unknown".into(), detail: Some(e.to_string()), login_hint: hint },
        };
        if let AuthOk::Env(name) = &matcher {
            let vars = crate::run::base_vars(p, None, &std::env::temp_dir());
            let val = p.env.get(name).map(|v| vars.subst(v).map_err(anyhow::Error::from).and_then(|v| crate::secrets::resolve(&v)));
            return match val {
                Some(Ok(v)) if !v.is_empty() => st(true, None),
                Some(Err(e)) => st(false, Some(format!("{e:#}"))),
                _ => st(false, Some(format!("env {name} is not set"))),
            };
        }
        let vars = crate::run::base_vars(p, None, &std::env::temp_dir());
        let argv = match vars.subst_all(&a.run) {
            Ok(v) => v,
            Err(e) => return AuthStatus { state: "unknown".into(), detail: Some(e.to_string()), login_hint: hint },
        };
        let env = crate::run::provider_env(p, &vars).unwrap_or_default();
        match crate::spawn::run_capture(&argv, &std::env::temp_dir(), &env, Duration::from_secs(30)).await {
            Ok((ok, out, err)) => {
                let good = matcher.judge(ok, &out, &err);
                let detail = if good { None } else { err.lines().chain(out.lines()).filter(|l| !l.trim().is_empty()).last().map(|s| s.trim().chars().take(300).collect()) };
                st(good, detail)
            }
            Err(e) => AuthStatus { state: "unknown".into(), detail: Some(format!("{e:#}")), login_hint: hint },
        }
    }

    // ---------- bench ----------

    pub fn bench_active(&self, provider: &str, model: &str) -> Option<BenchRow> {
        let row = self.db.bench_get(provider, model).ok().flatten()?;
        let until = crate::db::parse_time(&row.until)?;
        (until > Utc::now()).then_some(row)
    }

    pub fn bench_fail(&self, provider: &str, model: &str, kind: &FailKind, msg: &str) {
        let prev = self.db.bench_get(provider, model).ok().flatten();
        let strikes = prev.map(|r| r.strikes).unwrap_or(0) + 1;
        let until = match kind {
            FailKind::Limit { reset: Some(t) } if *t > Utc::now() => *t,
            _ => Utc::now() + bench_duration(strikes),
        };
        let reason: String = format!("{}: {}", kind.name(), msg).chars().take(300).collect();
        let _ = self.db.bench_set(&BenchRow {
            provider: provider.into(),
            model: model.into(),
            until: until.to_rfc3339(),
            strikes,
            reason,
        });
    }

    pub fn bench_ok(&self, provider: &str, model: &str) {
        let _ = self.db.bench_clear(provider, Some(model));
    }

    // ---------- routes ----------

    /// Expand a chain into targets; entries that can't be used are reported.
    pub async fn expand(&self, cfg: &Config, chain: &[String]) -> (Vec<Target>, Vec<Skip>) {
        let mut out = Vec::new();
        let mut skips = Vec::new();
        for entry in chain {
            let (pname, pat) = match entry.split_once(':') {
                Some((a, b)) => (a, Some(b.to_string())),
                None => (entry.as_str(), None),
            };
            let p = match cfg.provider(pname) {
                Ok(p) => p,
                Err(e) => {
                    skips.push(Skip { target: entry.clone(), reason: e });
                    continue;
                }
            };
            match pat {
                None => out.push(Target { provider: p, model: None }),
                Some(pat) if pat.contains(['*', '?', '[']) => {
                    let Ok(g) = glob::Pattern::new(&pat) else {
                        skips.push(Skip { target: entry.clone(), reason: format!("bad model glob '{pat}'") });
                        continue;
                    };
                    let listed = crate::models::list(&self.db, &p, false).await;
                    let matched: Vec<_> = listed.models.iter().filter(|m| g.matches(&m.model)).collect();
                    if matched.is_empty() {
                        let why = listed.error.map(|e| format!(" (model list failed: {e})")).unwrap_or_default();
                        skips.push(Skip { target: entry.clone(), reason: format!("no model matches '{pat}'{why}") });
                    }
                    for m in matched {
                        out.push(Target { provider: p.clone(), model: Some(m.model.clone()) });
                    }
                }
                Some(m) => out.push(Target { provider: p, model: Some(m) }),
            }
        }
        (out, skips)
    }

    /// Targets for a call that names `provider`(+`model`) or a `route`
    /// (or neither: relay.toml `default_route`). Returns (targets, skips, direct).
    pub async fn targets(
        &self,
        cfg: &Config,
        provider: Option<&str>,
        model: Option<&str>,
        route: Option<&str>,
    ) -> Result<(Vec<Target>, Vec<Skip>, bool), String> {
        if let Some(pn) = provider {
            if route.is_some() {
                return Err("give either provider/model or route, not both".into());
            }
            let p = cfg.provider(pn)?;
            return Ok((vec![Target { provider: p, model: model.map(String::from) }], vec![], true));
        }
        if model.is_some() {
            return Err("`model` needs `provider`".into());
        }
        let rname = route.map(String::from).or(cfg.relay.default_route.clone()).ok_or("give provider or route")?;
        if let Some(e) = &cfg.route_error {
            return Err(e.clone());
        }
        let Some(r) = cfg.routes.route.get(&rname) else {
            return Err(format!("unknown route '{rname}' (routes: {})", cfg.routes.route.keys().cloned().collect::<Vec<_>>().join(", ")));
        };
        let (t, s) = self.expand(cfg, &r.chain).await;
        Ok((t, s, false))
    }

    /// Run targets in order with fallback (design section 4).
    pub async fn execute<F>(
        &self,
        targets: Vec<Target>,
        mut skipped: Vec<Skip>,
        direct: bool,
        mode: Option<Mode>,
        call_kind: &str,
        task_id: Option<&str>,
        mut run_one: F,
    ) -> Result<ExecResult, String>
    where
        F: FnMut(Target, ModeChoice) -> futures::future::BoxFuture<'static, Outcome>,
    {
        let mut note = None;
        for t in &targets {
            let p = &t.provider;
            let bm = t.bench_model();
            // First of all: a provider without the asked mode isn't started for anything.
            let choice = match perms::resolve(p, mode) {
                Ok(c) => c,
                Err(e) => {
                    if direct {
                        return Err(e);
                    }
                    skipped.push(Skip { target: t.label(), reason: e });
                    continue;
                }
            };
            if let Some(b) = self.bench_active(&p.name, &bm) {
                if direct {
                    note = Some(format!("{} was benched until {} ({}); ran anyway because it was named", t.label(), b.until, b.reason));
                } else {
                    skipped.push(Skip { target: t.label(), reason: format!("benched until {} ({})", b.until, b.reason) });
                    continue;
                }
            }
            if let Err(reason) = self.check(p).await {
                if direct {
                    return Err(format!("provider_unreachable: {}: {reason}", p.name));
                }
                skipped.push(Skip { target: t.label(), reason: format!("unreachable: {reason}") });
                continue;
            }
            let mut target = t.clone();
            if choice.mode == Some(Mode::Answer) {
                let mut a = p.answering().ok_or("no_answer_mode")?;
                match self.answer_checks.checked(self, &a, bm.as_str()).await {
                    Ok(version) => a.checked_version = version,
                    Err(e) => {
                        if direct {
                            return Err(e);
                        }
                        skipped.push(Skip { target: t.label(), reason: e });
                        continue;
                    }
                }
                target.provider = Arc::new(a);
            }
            // The prompt may be a stranger's: what a failure says can hold it or the answer, so only its kind is kept.
            let private = choice.mode == Some(Mode::Answer);
            let mut out = run_one(target, choice.clone()).await;
            if out.unchecked {
                self.answer_checks.forget(&p.name);
            }
            let model_used = out.model.clone().or_else(|| t.model.clone()).or_else(|| p.default_model());
            let mut row = CallRow {
                provider: p.name.clone(),
                model: model_used.clone().unwrap_or_default(),
                kind: call_kind.into(),
                task_id: task_id.map(String::from),
                duration_ms: out.duration_ms as i64,
                tokens_in: out.tokens_in as i64,
                tokens_out: out.tokens_out as i64,
                ok: out.ok(),
                error: out.failure.as_ref().map(|f| format!("{}: {}", f.kind.name(), f.message)),
            };
            let Some(f) = out.failure.clone() else {
                let _ = self.db.log_call(&row);
                self.bench_ok(&p.name, &bm);
                return Ok(ExecResult { outcome: out, provider: p.name.clone(), model: model_used, mode: choice.mode, skipped, note });
            };
            let mut kind = f.kind.clone();
            if private && kind != FailKind::Cancelled {
                // What was remembered of its sign-in may be why.
                self.auth_cache.lock().unwrap().remove(&p.name);
            }
            if kind == FailKind::Error && p.auth.is_some() {
                let a = self.auth_status(p, true).await;
                if a.state == "signed_out" {
                    kind = FailKind::Auth;
                    let hint = a.login_hint.map(|h| format!(" (sign in with: {h})")).unwrap_or_default();
                    out.failure = Some(crate::run::Failure { kind: FailKind::Auth, message: format!("not signed in{hint}: {}", f.message) });
                }
            }
            if private && kind == FailKind::Auth {
                let hint = p.login_command();
                let how = hint.as_ref().map(|h| format!(" (sign in with: {h})")).unwrap_or_default();
                out.failure = Some(crate::run::Failure { kind: FailKind::Auth, message: format!("not signed in{how}") });
                // Also when its own command still says it is: a sign-in that has expired or was taken back.
                let s = AuthStatus { state: "signed_out".into(), detail: None, login_hint: hint };
                self.auth_cache.lock().unwrap().insert(p.name.clone(), (Instant::now(), s));
            }
            if private {
                row.error = Some(kind.name().into());
            }
            let _ = self.db.log_call(&row);
            // Nor may a stranger's prompt that makes the model fail keep the provider from other work: only a limit does.
            let benched = match &kind {
                FailKind::Limit { .. } => true,
                FailKind::Timeout | FailKind::Error => !private,
                _ => false,
            };
            if benched {
                self.bench_fail(&p.name, &bm, &kind, if private { "in mode \"answer\"" } else { &f.message });
            }
            let safe_kind = matches!(kind, FailKind::Unreachable | FailKind::Auth | FailKind::Limit { .. } | FailKind::Config);
            let before_tools = !out.tool_seen && (!p.output.tool.is_empty() || !out.any_output || safe_kind);
            let can_fallback = !direct && kind != FailKind::Cancelled && before_tools;
            if direct && kind == FailKind::Unreachable {
                return Err(format!("provider_unreachable: {}: {}", p.name, f.message));
            }
            if can_fallback {
                let msg = out.failure.as_ref().map(|f| f.message.clone()).unwrap_or_default();
                skipped.push(Skip { target: t.label(), reason: format!("{}: {}", kind.name(), msg) });
                continue;
            }
            return Ok(ExecResult { outcome: out, provider: p.name.clone(), model: model_used, mode: choice.mode, skipped, note });
        }
        if skipped.is_empty() {
            return Err("no provider to run (the route is empty)".into());
        }
        let list = skipped.iter().map(|s| format!("{}: {}", s.target, s.reason)).collect::<Vec<_>>().join("; ");
        Err(format!("all_failed: {list}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bench_doubles_to_six_hours() {
        assert_eq!(bench_duration(1).num_minutes(), 10);
        assert_eq!(bench_duration(2).num_minutes(), 20);
        assert_eq!(bench_duration(10).num_minutes(), 360);
    }
}
