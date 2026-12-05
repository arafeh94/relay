//! Scheduling and cli_extras (R4).
//! A schedule is a stored run_task. One-shot (`at`) or `cron` (local time,
//! 5 fields). A run missed while the PC was off runs once at startup.

use crate::app::App;
use crate::task_tools::{NewTask, RunTaskArgs, start_task};
use crate::tools::{RelayServer, caller, to_json};
use axum::http::request::Parts;
use chrono::{DateTime, Local, NaiveDateTime, TimeZone, Utc};
use croner::Cron;
use rmcp::{handler::server::tool::Extension, handler::server::wrapper::Parameters, schemars, tool, tool_router};
use rusqlite::params;
use serde::Deserialize;
use serde_json::{Value, json};
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS schedules(
  id TEXT PRIMARY KEY, created TEXT NOT NULL, args TEXT NOT NULL, at TEXT, cron TEXT,
  next_run TEXT, last_run TEXT, last_task TEXT, last_error TEXT, enabled INTEGER NOT NULL DEFAULT 1, caller TEXT);
"#;

pub fn migrate(app: &App) {
    let _ = app.db.exec_batch(SCHEMA);
}

/// "2026-12-01T09:00:00Z", "2026-12-01 09:00" (local), "9am", "in 2h", "45m".
pub fn parse_at(s: &str) -> Result<DateTime<Utc>, String> {
    let t = s.trim().trim_start_matches("in ").trim();
    for fmt in ["%Y-%m-%d %H:%M", "%Y-%m-%dT%H:%M", "%Y-%m-%d %H:%M:%S", "%Y-%m-%dT%H:%M:%S"] {
        if let Ok(n) = NaiveDateTime::parse_from_str(t, fmt) {
            return Local.from_local_datetime(&n).single().map(|d| d.with_timezone(&Utc)).ok_or("ambiguous local time".into());
        }
    }
    crate::matcher::parse_time_text(t, Utc::now()).ok_or_else(|| format!("can't read the time '{s}' (try 2026-12-01 09:00, 9am, or in 30m)"))
}

pub fn next_cron(expr: &str, after: DateTime<Utc>) -> Result<DateTime<Utc>, String> {
    let c = Cron::from_str(expr).map_err(|e| format!("bad cron '{expr}': {e}"))?;
    let local = after.with_timezone(&Local);
    c.find_next_occurrence(&local, false).map(|d| d.with_timezone(&Utc)).map_err(|e| format!("cron '{expr}': {e}"))
}

#[derive(Debug, Clone)]
struct Sched {
    id: String,
    args: String,
    at: Option<String>,
    cron: Option<String>,
    next_run: Option<String>,
    caller: Option<String>,
}

fn due(app: &App, now: DateTime<Utc>) -> Vec<Sched> {
    app.db
        .with(|c| {
            let mut s = c.prepare("SELECT id, args, at, cron, next_run, caller FROM schedules WHERE enabled = 1 AND next_run IS NOT NULL AND next_run <= ?1")?;
            let r = s.query_map(params![now.to_rfc3339()], |r| {
                Ok(Sched { id: r.get(0)?, args: r.get(1)?, at: r.get(2)?, cron: r.get(3)?, next_run: r.get(4)?, caller: r.get(5)? })
            })?;
            r.collect::<rusqlite::Result<Vec<_>>>()
        })
        .unwrap_or_default()
}

/// Run every due schedule once; cron schedules move to their next time after now
/// (so a PC that was off runs a missed schedule once, not once per missed slot).
pub async fn tick(app: &Arc<App>) {
    let now = Utc::now();
    for s in due(app, now) {
        let args: RunTaskArgs = match serde_json::from_str(&s.args) {
            Ok(a) => a,
            Err(e) => {
                let _ = app.db.with(|c| c.execute("UPDATE schedules SET enabled = 0, last_error = ?1 WHERE id = ?2", params![e.to_string(), s.id]));
                continue;
            }
        };
        let caller = s.caller.clone().map(|n| crate::server::Caller { name: format!("schedule:{} ({n})", s.id), kind: "client".into(), task_id: None });
        let res = start_task(app, NewTask { args, caller, resume_session: None, adopted: false, parent_override: None }).await;
        let (task, err) = match res {
            Ok(v) => (v["task_id"].as_str().map(String::from), None),
            Err(e) => (None, Some(e)),
        };
        let next = match &s.cron {
            Some(c) => next_cron(c, Utc::now()).ok().map(|t| t.to_rfc3339()),
            None => None,
        };
        let _ = s.at;
        let _ = s.next_run;
        let _ = app.db.with(|c| {
            c.execute(
                "UPDATE schedules SET last_run = ?1, last_task = COALESCE(?2, last_task), last_error = ?3, next_run = ?4, enabled = ?5 WHERE id = ?6",
                params![crate::db::now(), task, err, next, next.is_some() as i64, s.id],
            )
        });
        tracing::info!("schedule {} ran: task {:?} error {:?}", s.id, task, err);
    }
}

pub fn start_scheduler(app: Arc<App>) {
    migrate(&app);
    tokio::spawn(async move {
        loop {
            tick(&app).await;
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(15)) => {}
                _ = app.shutdown.cancelled() => break,
            }
        }
    });
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ScheduleArgs {
    #[serde(flatten)]
    pub task: RunTaskArgs,
    /// One-shot time: "2026-12-01 09:00" (local), RFC 3339, "9am", "in 30m".
    pub at: Option<String>,
    /// 5-field cron in local time, e.g. "0 9 * * MON-FRI".
    pub cron: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ScheduleId {
    pub schedule_id: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ExtrasArgs {
    pub provider: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct DescribeArgs {
    /// Provider name.
    pub provider: String,
    /// The model (for a decision provider: the function) to describe; default: the provider's default model.
    pub model: Option<String>,
}

#[tool_router(router = extra_router, vis = "pub")]
impl RelayServer {
    #[tool(description = "Schedule a run_task: `at` (one time) or `cron` (5 fields, local time). Takes everything run_task takes. Returns schedule_id.")]
    async fn schedule(&self, Parameters(a): Parameters<ScheduleArgs>, Extension(parts): Extension<Parts>) -> Result<String, String> {
        migrate(&self.app);
        let next = match (&a.at, &a.cron) {
            (Some(t), None) => parse_at(t)?,
            (None, Some(c)) => next_cron(c, Utc::now())?,
            _ => return Err("give exactly one of `at` or `cron`".into()),
        };
        // Validate what we can now, so a schedule doesn't fail silently later.
        if !std::path::Path::new(&a.task.cwd).is_dir() {
            return Err(format!("cwd does not exist: {}", a.task.cwd));
        }
        let cfg = self.app.config();
        if let Some(p) = &a.task.provider {
            crate::app::generative_only(&*cfg.provider(p)?, "a scheduled task")?;
        }
        if let Some(r) = &a.task.route {
            if !cfg.routes.route.contains_key(r) {
                return Err(format!("unknown route '{r}'"));
            }
        }
        crate::tools::parse_mode(a.task.mode.as_deref())?;
        let id = format!("s{}", &uuid::Uuid::new_v4().simple().to_string()[..10]);
        let args = serde_json::to_string(&serde_json::to_value(TaskArgsSer::from(&a.task)).unwrap()).unwrap();
        let who = caller(&parts).map(|c| c.name);
        self.app
            .db
            .with(|c| {
                c.execute(
                    "INSERT INTO schedules(id, created, args, at, cron, next_run, caller) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![id, crate::db::now(), args, a.at, a.cron, next.to_rfc3339(), who],
                )
            })
            .map_err(|e| e.to_string())?;
        to_json(json!({"schedule_id": id, "next_run": next.with_timezone(&Local).to_rfc3339()}))
    }

    #[tool(description = "Schedules with their next and last run and last task id.")]
    async fn schedules(&self) -> Result<String, String> {
        migrate(&self.app);
        let rows = self
            .app
            .db
            .with(|c| {
                let mut s = c.prepare("SELECT id, args, at, cron, next_run, last_run, last_task, last_error, enabled FROM schedules ORDER BY created")?;
                let r = s.query_map([], |r| {
                    let args: Value = serde_json::from_str(&r.get::<_, String>(1)?).unwrap_or(Value::Null);
                    let local = |s: Option<String>| s.and_then(|x| crate::db::parse_time(&x)).map(|t| t.with_timezone(&Local).to_rfc3339());
                    Ok(json!({"schedule_id": r.get::<_, String>(0)?, "prompt": args["prompt"], "cwd": args["cwd"],
                              "provider": args["provider"], "route": args["route"], "at": r.get::<_, Option<String>>(2)?,
                              "cron": r.get::<_, Option<String>>(3)?, "next_run": local(r.get(4)?), "last_run": local(r.get(5)?),
                              "last_task": r.get::<_, Option<String>>(6)?, "last_error": r.get::<_, Option<String>>(7)?,
                              "enabled": r.get::<_, i64>(8)? != 0}))
                })?;
                r.collect::<rusqlite::Result<Vec<_>>>()
            })
            .map_err(|e| e.to_string())?;
        to_json(rows)
    }

    #[tool(description = "Delete a schedule.")]
    async fn unschedule(&self, Parameters(a): Parameters<ScheduleId>) -> Result<String, String> {
        migrate(&self.app);
        let n = self.app.db.with(|c| c.execute("DELETE FROM schedules WHERE id = ?1", params![a.schedule_id])).map_err(|e| e.to_string())?;
        if n == 0 {
            return Err(format!("unknown schedule '{}'", a.schedule_id));
        }
        to_json(json!({"deleted": a.schedule_id}))
    }

    #[tool(description = "The CLI's own skills / MCP servers / agents (the provider's [extras] command output).")]
    async fn cli_extras(&self, Parameters(a): Parameters<ExtrasArgs>) -> Result<String, String> {
        let p = self.app.config().provider(&a.provider)?;
        let x = p.extras.as_ref().ok_or_else(|| format!("not supported by {}", p.name))?;
        let vars = crate::run::base_vars(&p, None, &std::env::temp_dir());
        let argv = vars.subst_all(&x.run).map_err(|e| e.to_string())?;
        let env = crate::run::provider_env(&p, &vars).map_err(|e| format!("{e:#}"))?;
        let (ok, out, err) = crate::spawn::run_capture(&argv, &dirs::home_dir().unwrap_or_default(), &env, Duration::from_secs(90))
            .await
            .map_err(|e| format!("{e:#}"))?;
        let text = if out.trim().is_empty() { err } else { out };
        let parsed = serde_json::from_str::<Value>(text.trim()).ok();
        to_json(json!({"provider": p.name, "ok": ok, "command": argv.join(" "), "output": parsed.unwrap_or(Value::String(text.trim().to_string()))}))
    }

    #[tool(description = "What one model of a provider expects (the provider's [describe] command). For a decision provider such as Jeff: the function's input, its context fields (required or not, with descriptions) and labels, i.e. what to put in the `ask` prompt JSON.")]
    async fn describe(&self, Parameters(a): Parameters<DescribeArgs>) -> Result<String, String> {
        let p = self.app.config().provider(&a.provider)?;
        let d = p.describe.as_ref().ok_or_else(|| format!("not supported by {}", p.name))?;
        let model = a.model.clone().or_else(|| p.default_model());
        let vars = crate::run::base_vars(&p, model.as_deref(), &std::env::temp_dir());
        let argv = vars.subst_all(&d.run).map_err(|e| e.to_string())?;
        let env = crate::run::provider_env(&p, &vars).map_err(|e| format!("{e:#}"))?;
        let (ok, out, err) = crate::spawn::run_capture(&argv, &dirs::home_dir().unwrap_or_default(), &env, Duration::from_secs(90))
            .await
            .map_err(|e| format!("{e:#}"))?;
        let text = if out.trim().is_empty() { err } else { out };
        let parsed = serde_json::from_str::<Value>(text.trim()).ok();
        let body = json!({"provider": p.name, "model": model, "ok": ok, "description": parsed.unwrap_or(Value::String(text.trim().to_string()))});
        if ok { to_json(body) } else { Err(to_json(body)?) }
    }
}

/// RunTaskArgs isn't Serialize (it's an input type); mirror it for storage.
#[derive(serde::Serialize)]
struct TaskArgsSer {
    prompt: String,
    cwd: String,
    provider: Option<String>,
    model: Option<String>,
    route: Option<String>,
    mode: Option<String>,
    isolate: Option<bool>,
    attachments: Option<Vec<Value>>,
    schema: Option<Value>,
    auto_compact: Option<bool>,
    notify: Option<bool>,
}

impl From<&RunTaskArgs> for TaskArgsSer {
    fn from(a: &RunTaskArgs) -> Self {
        TaskArgsSer {
            prompt: a.prompt.clone(),
            cwd: a.cwd.clone(),
            provider: a.provider.clone(),
            model: a.model.clone(),
            route: a.route.clone(),
            mode: a.mode.clone(),
            isolate: a.isolate,
            attachments: a.attachments.as_ref().map(|v| v.iter().map(|x| json!({"path": x.path})).collect()),
            schema: a.schema.clone(),
            auto_compact: a.auto_compact,
            notify: a.notify,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_and_cron() {
        let now = Utc::now();
        let t = parse_at("in 30m").unwrap();
        assert!((t - now).num_minutes() >= 29);
        assert!(parse_at("2030-01-02 09:30").is_ok());
        assert!(parse_at("whenever").is_err());
        let n = next_cron("*/5 * * * *", now).unwrap();
        assert!(n > now && (n - now).num_minutes() <= 5);
        assert!(next_cron("not cron", now).is_err());
    }
}
