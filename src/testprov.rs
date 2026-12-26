//! `provider_test` / `relay test`: step-by-step check of one provider.

use crate::app::Target;
use crate::features::Prepared;
use crate::tools::RelayServer;
use serde_json::{Value, json};
use std::time::Duration;

fn step(name: &str, status: &str, detail: impl Into<String>) -> Value {
    json!({"step": name, "status": status, "detail": detail.into()})
}

pub async fn run(srv: &RelayServer, name: &str) -> Value {
    let app = &srv.app;
    let cfg = app.config();
    let mut steps = Vec::new();
    let p = match cfg.provider(name) {
        Ok(p) => p,
        Err(e) => {
            steps.push(step("config", "fail", e));
            return json!({"provider": name, "pass": false, "steps": steps});
        }
    };
    steps.push(step("config", "ok", format!("{}.toml loaded", p.name)));
    let done = |steps: Vec<Value>| {
        let pass = !steps.iter().any(|s| s["status"] == "fail");
        json!({"provider": name, "pass": pass, "steps": steps})
    };

    if p.is_builtin_runner() {
        steps.push(step("binary", "skip", "built-in ollama-api runner (no CLI)"));
    } else {
        match p.run.first().map(|c| crate::spawn::resolve(c)) {
            Some(Ok(r)) => {
                let shown = if r.prefix.is_empty() { r.program.display().to_string() } else { format!("{} {}", r.program.display(), r.prefix.join(" ")) };
                steps.push(step("binary", "ok", shown));
            }
            Some(Err(e)) => {
                steps.push(step("binary", "fail", e.to_string()));
                return done(steps);
            }
            None => {
                steps.push(step("binary", "fail", "`run` is empty"));
                return done(steps);
            }
        }
    }

    match app.check(&p).await {
        Ok(()) => steps.push(step("reachable", "ok", if p.check.is_some() || p.is_builtin_runner() { "[check] passed" } else { "no [check] declared; binary found" })),
        Err(e) => {
            steps.push(step("reachable", "fail", format!("provider_unreachable: {}: {e}", p.name)));
            return done(steps);
        }
    }

    let auth = app.auth_status(&p, true).await;
    match auth.state.as_str() {
        "signed_in" => steps.push(step("auth", "ok", "signed in")),
        "not_applicable" => steps.push(step("auth", "skip", "no [auth] section")),
        "signed_out" => {
            let hint = auth.login_hint.clone().map(|h| format!("; sign in with: {h}")).unwrap_or_default();
            steps.push(step("auth", "fail", format!("not signed in{hint} ({})", auth.detail.clone().unwrap_or_default())));
            return done(steps);
        }
        _ => steps.push(step("auth", "warn", format!("could not tell: {}", auth.detail.clone().unwrap_or_default()))),
    }

    if p.models.is_some() || p.is_builtin_runner() {
        let l = crate::models::list(&app.db, &p, true).await;
        match l.error {
            None => steps.push(step("models", "ok", format!("{} models ({} free)", l.models.len(), l.models.iter().filter(|m| m.free).count()))),
            Some(e) => steps.push(step("models", "warn", format!("model list failed: {e}"))),
        }
    }

    let model = if p.is_builtin_runner() && p.default_model().is_none() {
        crate::models::list(&app.db, &p, false).await.models.first().map(|m| m.model.clone())
    } else {
        None
    };
    let choice = match crate::perms::resolve(&p, None) {
        Ok(c) => c,
        Err(e) => {
            steps.push(step("prompt", "fail", e));
            return done(steps);
        }
    };
    let t = Target { provider: p.clone(), model };
    let timeout = Duration::from_secs(p.timeout_s.min(300));
    let out = srv
        .one_shot(&t, &choice, "Reply with exactly the word: pong".into(), app.paths.scratch(), Some(timeout), &Prepared::none(), Default::default())
        .await;
    let _ = app.db.log_call(&crate::db::CallRow {
        provider: p.name.clone(),
        model: out.model.clone().unwrap_or_default(),
        kind: "provider_test".into(),
        duration_ms: out.duration_ms as i64,
        tokens_in: out.tokens_in as i64,
        tokens_out: out.tokens_out as i64,
        ok: out.ok(),
        error: out.failure.as_ref().map(|f| f.message.clone()),
        ..Default::default()
    });
    if let Some(f) = &out.failure {
        steps.push(step("prompt", "fail", format!("{}: {}", f.kind.name(), f.message)));
        return done(steps);
    }
    steps.push(step("prompt", "ok", format!("answered in {} ms (model {})", out.duration_ms, out.model.clone().unwrap_or("default".into()))));
    let short: String = out.answer.chars().take(200).collect();
    if out.answer.to_lowercase().contains("pong") {
        steps.push(step("text", "ok", format!("parsed answer: {short:?}")));
    } else if out.answer.is_empty() {
        steps.push(step("text", "fail", "no answer text parsed (check [output] text / format)"));
    } else {
        steps.push(step("text", "warn", format!("answer parsed but didn't say pong: {short:?}")));
    }
    if !p.output.session.is_empty() || p.output.session_regex.is_some() {
        match &out.session {
            Some(s) => steps.push(step("session", "ok", s.clone())),
            None => steps.push(step("session", "fail", "no session id parsed (check [output] session)")),
        }
    } else if p.resume.is_some() {
        steps.push(step("session", "warn", "[resume] declared but [output] session is not, so tasks can't resume"));
    }
    if !p.output.tokens_in.is_empty() || !p.output.tokens_out.is_empty() || p.is_builtin_runner() {
        if out.tokens_in + out.tokens_out > 0 {
            steps.push(step("tokens", "ok", format!("in {} / out {}", out.tokens_in, out.tokens_out)));
        } else {
            steps.push(step("tokens", "warn", "no token counts parsed"));
        }
    }
    if !p.output.context.is_empty() {
        match out.context {
            Some(c) => steps.push(step("context", "ok", format!("{c} tokens in context"))),
            None => steps.push(step("context", "warn", "no context size parsed")),
        }
    }
    done(steps)
}
