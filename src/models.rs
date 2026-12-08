//! Model discovery: `[models] static`, `run` (a command), or `url` (HTTP),
//! parsed with `lines`, `json:<path>` or `regex:<re>`; cached in relay.db.

use crate::db::{Db, ModelRow};
use crate::fieldpath::{self, FieldSpec};
use crate::provider::{ModelsSec, Provider};
use anyhow::{Result, bail};
use regex::RegexBuilder;
use serde_json::Value;
use std::time::Duration;

pub fn check_parse_spec(s: &str) -> Result<()> {
    if s == "lines" || s.starts_with("json:") {
        return Ok(());
    }
    if let Some(r) = s.strip_prefix("regex:") {
        RegexBuilder::new(r).build()?;
        return Ok(());
    }
    bail!("[models] parse must be lines, json:<path> or regex:<re>")
}

fn effective(p: &Provider) -> Option<ModelsSec> {
    if let Some(m) = &p.models {
        return Some(m.clone());
    }
    if p.is_builtin_runner() {
        return Some(ModelsSec {
            url: Some("{endpoint}/api/tags".into()),
            parse: "json:models[].name".into(),
            ..Default::default()
        });
    }
    None
}

pub fn parse_output(text: &str, parse: &str, where_: Option<&str>) -> Result<Vec<String>> {
    if parse == "lines" {
        return Ok(text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.contains(char::is_whitespace))
            .map(String::from)
            .collect());
    }
    if let Some(r) = parse.strip_prefix("regex:") {
        let re = RegexBuilder::new(r).multi_line(true).build()?;
        return Ok(re
            .captures_iter(text)
            .filter_map(|c| c.get(1).or_else(|| c.get(0)).map(|m| m.as_str().trim().to_string()))
            .filter(|s| !s.is_empty())
            .collect());
    }
    let spec = parse.strip_prefix("json:").unwrap_or(parse);
    let doc: Value = serde_json::from_str(text.trim())?;
    let render = |v: &Value| match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    };
    if let Some(w) = where_ {
        // Split "data[].id" into the item list "data[]" and the field "id".
        if let Some(idx) = spec.rfind("[].") {
            let (list, field) = (&spec[..idx + 2], &spec[idx + 3..]);
            let cond = FieldSpec::parse(w);
            let fspec = FieldSpec::parse(field);
            let items = fieldpath::json_values(&doc, list);
            return Ok(items
                .iter()
                .filter(|it| cond.matches(it))
                .flat_map(|it| fspec.extract(it).into_iter().filter_map(render).collect::<Vec<_>>())
                .collect());
        }
    }
    Ok(fieldpath::json_values(&doc, spec).iter().filter_map(render).collect())
}

/// Discover models now (no cache).
pub async fn discover(p: &Provider) -> Result<Vec<ModelRow>> {
    let Some(m) = effective(p) else {
        if let Some(d) = p.default_model() {
            return Ok(vec![ModelRow { model: d, free: false, source: "default".into() }]);
        }
        return Ok(vec![]);
    };
    let mut vars = crate::template::Vars::new(&p.path_map);
    vars.set_opt("endpoint", p.endpoint.clone());
    let mut names: Vec<(String, &'static str)> = m.static_.iter().map(|s| (s.clone(), "static")).collect();
    if !m.run.is_empty() {
        let argv = vars.subst_all(&m.run)?;
        let env = crate::run::provider_env(p, &vars)?;
        let cwd = std::env::temp_dir();
        let (ok, out, err) = crate::spawn::run_capture(&argv, &cwd, &env, Duration::from_secs(60)).await?;
        if !ok && out.trim().is_empty() {
            bail!("model list command failed: {}", err.lines().last().unwrap_or("").trim());
        }
        names.extend(parse_output(&out, &m.parse, m.where_.as_deref())?.into_iter().map(|n| (n, "command")));
    }
    if let Some(u) = &m.url {
        let url = vars.subst(u)?;
        let resp = reqwest::Client::new()
            .get(&url)
            .timeout(Duration::from_secs(20))
            .send()
            .await
            .map_err(|e| anyhow::anyhow!(crate::ollama::describe_conn_error(&url, &e)))?;
        if !resp.status().is_success() {
            bail!("{url}: HTTP {}", resp.status());
        }
        let text = resp.text().await?;
        names.extend(parse_output(&text, &m.parse, m.where_.as_deref())?.into_iter().map(|n| (n, "url")));
    }
    let free = m.free.as_deref().map(|r| RegexBuilder::new(r).case_insensitive(true).build()).transpose()?;
    let exclude = m.exclude.as_deref().map(|r| RegexBuilder::new(r).case_insensitive(true).build()).transpose()?;
    let mut seen = std::collections::HashSet::new();
    let mut rows = Vec::new();
    for (n, src) in names {
        if exclude.as_ref().is_some_and(|r| r.is_match(&n)) || !seen.insert(n.clone()) {
            continue;
        }
        rows.push(ModelRow { free: free.as_ref().is_some_and(|r| r.is_match(&n)), model: n, source: src.into() });
    }
    // Free models first, otherwise discovery order.
    rows.sort_by_key(|r| !r.free);
    Ok(rows)
}

pub struct Listed {
    pub models: Vec<ModelRow>,
    pub fetched: Option<String>,
    pub error: Option<String>,
}

/// Cached list, refreshed when older than `refresh_h` or when asked.
pub async fn list(db: &Db, p: &Provider, refresh: bool) -> Listed {
    let (cached, fetched, cached_err) = db.models_get(&p.name).unwrap_or_default();
    let refresh_h = effective(p).map(|m| m.refresh_h).unwrap_or(6.0);
    let stale = match fetched.as_deref().and_then(crate::db::parse_time) {
        Some(t) => (chrono::Utc::now() - t).num_seconds() as f64 > refresh_h * 3600.0,
        None => true,
    };
    if !refresh && !stale {
        return Listed { models: cached, fetched, error: cached_err };
    }
    match discover(p).await {
        Ok(rows) => {
            let _ = db.models_put(&p.name, &rows, None);
            Listed { models: rows, fetched: Some(crate::db::now()), error: None }
        }
        Err(e) => {
            let msg = format!("{e:#}");
            let _ = db.models_put(&p.name, &[], Some(&msg));
            Listed { models: cached, fetched, error: Some(msg) }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sources() {
        assert_eq!(parse_output("a/b\n\nheader line\nc/d\n", "lines", None).unwrap(), vec!["a/b", "c/d"]);
        let doc = r#"{"data":[{"id":"x:free","supported_parameters":["tools"]},{"id":"y","supported_parameters":[]}]}"#;
        assert_eq!(parse_output(doc, "json:data[].id", Some("supported_parameters[]=tools")).unwrap(), vec!["x:free"]);
        assert_eq!(parse_output(doc, "json:data[].id", None).unwrap(), vec!["x:free", "y"]);
        assert_eq!(parse_output("model: a\nmodel: b", "regex:^model: (\\S+)", None).unwrap(), vec!["a", "b"]);
    }

    #[test]
    fn parses_antigravity_models() {
        let text = crate::install::STARTERS.iter().find(|(n, _)| *n == "antigravity.toml").unwrap().1;
        let (p, _) = crate::provider::parse_provider(text, Some("antigravity")).unwrap();
        let parse = p.models.unwrap().parse;
        let out = "gemini-4-neon-xhigh   Gemini 4 Neon (XHigh)\r\ngemini-4-neon-high    Gemini 4 Neon (High)\r\ngemini-3.1-pro-high   Gemini 3.1 Pro (High)\r\n";
        assert_eq!(parse_output(out, &parse, None).unwrap(), vec!["gemini-4-neon-xhigh", "gemini-4-neon-high", "gemini-3.1-pro-high"]);
        // agy 1.5 on Windows: a line before the list, then a tab between the slug and its name.
        let tabbed = "Fetching available models...\r\ngemini-4-hydrogen-high\tGemini 4 Hydrogen (High)\r\ngemini-4-hydrogen-low\tGemini 4 Hydrogen (Low)\r\n";
        assert_eq!(parse_output(tabbed, &parse, None).unwrap(), vec!["gemini-4-hydrogen-high", "gemini-4-hydrogen-low"]);
    }
}
