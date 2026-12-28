//! The model that answers apps: `[route.apps]` in routes.toml, which they ask with. `relay apps` and `/apps` change its
//! chain here, and nothing else in the file.

use crate::client::Client;
use crate::paths::Paths;
use crate::provider::RoutesToml;
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{BufRead, IsTerminal, Write};

pub const ROUTE: &str = "apps";
/// Until the person picks one.
pub const USUAL: &str = "claude:claude-haiku-5-5";
/// What is different with a provider that has no mode "answer".
pub const NO_ANSWER: &str = "no answer-only mode: apps need a full key and ask in readonly or auto";

#[derive(serde::Deserialize)]
struct Chains {
    #[serde(default)]
    route: BTreeMap<String, Chain>,
}
#[derive(serde::Deserialize)]
struct Chain {
    chain: toml::Spanned<Vec<String>>,
}

/// The text of routes.toml; None when there is no such file. One that can't be read is an error, never a missing one.
fn read(paths: &Paths) -> Result<Option<String>> {
    match std::fs::read_to_string(paths.routes_toml()) {
        Ok(t) => Ok(Some(t)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("can't read {}", paths.routes_toml().display())),
    }
}

fn chains(text: &str, paths: &Paths) -> Result<Chains> {
    toml::from_str(text).with_context(|| format!("{} is broken, nothing was changed", paths.routes_toml().display()))
}

/// The chain of `[route.apps]`; empty when it isn't there.
pub fn current(paths: &Paths) -> Result<Vec<String>> {
    let Some(text) = read(paths)? else { return Ok(vec![]) };
    Ok(chains(&text, paths)?.route.remove(ROUTE).map(|c| c.chain.into_inner()).unwrap_or_default())
}

/// How a chain names exactly this model: the special characters of a glob in its name stand for themselves.
pub fn entry(provider: &str, model: &str) -> String {
    let model = if model.contains(['*', '?', '[']) { glob::Pattern::escape(model) } else { model.to_string() };
    format!("{provider}:{model}")
}

/// `text` with `entry` as the only one in the chain of `[route.apps]`, added at its end when it isn't there.
fn with_chain(text: &str, entry: &str, paths: &Paths) -> Result<String> {
    let old = chains(text, paths)?;
    let value = format!("[{}]", toml::Value::String(entry.into()));
    let new = match old.route.get(ROUTE) {
        Some(c) => {
            let at = c.chain.span();
            format!("{}{value}{}", &text[..at.start], &text[at.end..])
        }
        None => {
            let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
            let gap = if text.is_empty() { "" } else if text.ends_with('\n') { nl } else { &nl.repeat(2) };
            format!("{text}{gap}# The model that answers apps. Change it with `relay apps`, or /apps in the chat screen.{nl}[route.{ROUTE}]{nl}chain = {value}{nl}")
        }
    };
    // Nothing else in it may have changed.
    let mut want: RoutesToml = toml::from_str(text)?;
    want.route.entry(ROUTE.into()).or_insert_with(|| toml::from_str("chain = []").unwrap()).chain = vec![entry.into()];
    let same = toml::from_str::<RoutesToml>(&new).is_ok_and(|got| serde_json::to_value(got.route).ok() == serde_json::to_value(want.route).ok());
    if !same {
        bail!("can't change [route.{ROUTE}] in {} without changing the rest of the file: change it by hand", paths.routes_toml().display());
    }
    Ok(new)
}

/// Change the file with `f` (None: leave it), one at a time, whole or not at all.
fn edit(paths: &Paths, f: impl Fn(Option<&str>) -> Result<Option<String>>) -> Result<bool> {
    let file = paths.routes_toml();
    let lock = std::fs::File::create(file.with_extension("toml.lock"))?;
    lock.lock()?;
    for _ in 0..5 {
        let before = read(paths)?;
        let Some(new) = f(before.as_deref())? else { return Ok(false) };
        let part = file.with_extension("toml.new");
        let written = std::fs::File::create(&part).and_then(|mut o| o.write_all(new.as_bytes()).and_then(|_| o.sync_all()));
        if let Err(e) = written {
            let _ = std::fs::remove_file(&part);
            return Err(e).with_context(|| format!("can't write {}", part.display()));
        }
        // Somebody saved it in an editor meanwhile: their text counts.
        if read(paths).ok() != Some(before) {
            let _ = std::fs::remove_file(&part);
            continue;
        }
        if let Err(e) = std::fs::rename(&part, &file) {
            let _ = std::fs::remove_file(&part);
            return Err(e).with_context(|| format!("can't write {}", file.display()));
        }
        return Ok(true);
    }
    bail!("{} keeps changing, nothing was changed", file.display())
}

/// Make this model the one that answers apps. The caller has checked that it is there. Counts from the next question
/// on: Relay reads the file for each one.
pub fn set(paths: &Paths, provider: &str, model: &str) -> Result<()> {
    let e = entry(provider, model);
    edit(paths, |t| with_chain(t.unwrap_or(crate::install::ROUTES_TOML), &e, paths).map(Some)).map(|_| ())
}

/// `relay install`: a routes.toml from before the route gets it. One that has it is never changed.
pub fn add_route(paths: &Paths) -> Option<String> {
    let shown = paths.routes_toml().display().to_string();
    let done = edit(paths, |t| {
        let Some(t) = t else { return Ok(None) };
        if chains(t, paths)?.route.contains_key(ROUTE) { Ok(None) } else { with_chain(t, USUAL, paths).map(Some) }
    });
    match done {
        Ok(false) => None,
        Ok(true) => Some(format!("added  [route.{ROUTE}] to {shown} ({USUAL} answers apps; change it with `relay apps`)")),
        Err(e) => Some(format!("left   {shown}: no [route.{ROUTE}] added: {e:#}")),
    }
}

/// `relay apps [provider:model]`.
pub async fn command(c: &Client, paths: &Paths, pick: Option<String>, as_json: bool) -> Result<()> {
    let before = current(paths)?;
    let providers = c.call("providers", json!({})).await?;
    let all: Vec<&Value> = providers["providers"].as_array().into_iter().flatten().collect();
    let mut models = vec![];
    let mut errors = vec![];
    let listed = c.call("models", json!({})).await?;
    for p in &all {
        let name = p["name"].as_str().unwrap_or("");
        let answers = p["features"].as_array().is_some_and(|f| f.iter().any(|x| x == "answer"));
        let problem = if p["reachable"] == false { "unreachable" } else if p["auth"]["state"] == "signed_out" { "signed out" } else { "" };
        let Some(l) = listed.as_array().into_iter().flatten().find(|l| l["provider"] == name) else { continue };
        if let Some(e) = l["error"].as_str() {
            errors.push((name.to_string(), e.to_string()));
        }
        models.extend(l["models"].as_array().into_iter().flatten().filter_map(|m| m["model"].as_str()).map(|m| Choice { provider: name.into(), model: m.into(), answers, problem }));
    }
    let chosen = match pick {
        Some(want) => Some(find(&want, &all, &models, &errors)?),
        None if as_json => None,
        None => {
            println!("{}", show(&before, &models));
            for (p, e) in &errors {
                eprintln!("{p}: the model list failed: {}", crate::client::one_line(e, 100));
            }
            if models.is_empty() {
                bail!("no provider here has a model to choose (`relay providers` shows them)");
            }
            if !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal()) { None } else { ask(models.len())? }
        }
    };
    if let Some(i) = chosen {
        let Choice { provider: p, model: m, answers, .. } = &models[i];
        set(paths, p, m)?;
        if !as_json {
            println!("Apps are answered by {p}:{m} from the next question on");
            if !answers {
                println!("{p} has {NO_ANSWER}");
            }
        }
    }
    if as_json {
        let list: Vec<Value> = models.iter().map(|c| json!({"provider": c.provider, "model": c.model, "answer": c.answers, "problem": Some(c.problem).filter(|n| !n.is_empty())})).collect();
        println!("{}", serde_json::to_string_pretty(&json!({"route": ROUTE, "chain": current(paths)?, "changed": chosen.is_some(), "models": list}))?);
    }
    Ok(())
}

/// A model that can be picked.
struct Choice {
    provider: String,
    model: String,
    /// Its provider has the mode "answer".
    answers: bool,
    /// Why it can't be used now; "" when it can.
    problem: &'static str,
}

/// Which of `models` is meant by `provider:model`, or why none is.
fn find(want: &str, providers: &[&Value], models: &[Choice], errors: &[(String, String)]) -> Result<usize> {
    let want = want.trim();
    let Some((p, m)) = want.split_once(':').filter(|(p, m)| !p.is_empty() && !m.is_empty()) else {
        bail!("give provider:model, such as {USUAL} (`relay apps` lists them); nothing was changed");
    };
    if let Some(i) = models.iter().position(|c| c.provider == p && c.model == m) {
        return Ok(i);
    }
    if !providers.iter().any(|x| x["name"] == p) {
        bail!("there is no provider '{p}' here; nothing was changed");
    }
    if let Some((_, e)) = errors.iter().find(|(n, _)| n == p) {
        bail!("can't tell whether {p} has '{m}', its model list failed: {e}; nothing was changed");
    }
    bail!("{p} has no model '{m}' (`relay models {p} --refresh` looks again); nothing was changed")
}

fn show(chain: &[String], models: &[Choice]) -> String {
    let mut out = match chain {
        [] => "Apps have no model yet".to_string(),
        c => format!("Apps are answered by {}", c.join(" → ")),
    };
    out.push('\n');
    let w = models.len().to_string().len();
    for (i, Choice { provider: p, model: m, answers, problem }) in models.iter().enumerate() {
        let now = chain.first().is_some_and(|c| *c == entry(p, m));
        let tags: Vec<&str> = [if now { "now" } else { "" }, problem, if *answers { "" } else { "full key" }].into_iter().filter(|t| !t.is_empty()).collect();
        let tags = if tags.is_empty() { String::new() } else { format!("  ({})", tags.join(", ")) };
        out.push_str(&format!("\n  {:>w$}  {p}:{m}{tags}", i + 1));
    }
    if models.iter().any(|c| !c.answers) {
        out.push_str(&format!("\n\nfull key: {NO_ANSWER}; an answer-only key gets no_answer_mode"));
    }
    out
}

/// The number the person types; None keeps what is there.
fn ask(count: usize) -> Result<Option<usize>> {
    print!("\nNumber (enter keeps it): ");
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    number(&line, count)
}

fn number(line: &str, count: usize) -> Result<Option<usize>> {
    match line.trim() {
        "" => Ok(None),
        t => match t.parse::<usize>() {
            Ok(n) if (1..=count).contains(&n) => Ok(Some(n - 1)),
            _ => bail!("'{t}' is not a number from 1 to {count}; nothing was changed"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home(tag: &str) -> Paths {
        let d = std::env::temp_dir().join(format!("relay-apps-{tag}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&d).unwrap();
        Paths::at(d)
    }
    fn text(p: &Paths) -> String {
        std::fs::read_to_string(p.routes_toml()).unwrap()
    }

    #[test]
    fn only_the_chain_changes() {
        let p = home("chain");
        let old = "# mine\r\n[route.quick] # fast\r\nchain = [\"a:b\"]\r\n\r\n[route.apps]   # who answers\r\nchain  =  [\r\n  \"claude:x\",\r\n  \"claude:y\" ]  # é after\r\n\r\n[route.code]\r\nchain = ['c']";
        std::fs::write(p.routes_toml(), old).unwrap();
        set(&p, "claude", "claude-opus-5-5").unwrap();
        assert_eq!(text(&p), old.replace("[\r\n  \"claude:x\",\r\n  \"claude:y\" ]", "[\"claude:claude-opus-5-5\"]"));
        assert_eq!(current(&p).unwrap(), ["claude:claude-opus-5-5"]);
        // Added at the end, with the file's own line endings.
        std::fs::write(p.routes_toml(), "[route.quick]\r\nchain = [\"a\"]").unwrap();
        set(&p, "ollama", "qwen:7b").unwrap();
        assert!(text(&p).starts_with("[route.quick]\r\nchain = [\"a\"]\r\n\r\n# The") && text(&p).ends_with("[route.apps]\r\nchain = [\"ollama:qwen:7b\"]\r\n"), "{}", text(&p));
        assert_eq!(text(&p).matches('\n').count(), text(&p).matches("\r\n").count());
        // A name with a glob's characters means just that model.
        set(&p, "claude", "opus[1m]").unwrap();
        let c = current(&p).unwrap().remove(0);
        assert!(glob::Pattern::new(c.split_once(':').unwrap().1).unwrap().matches("opus[1m]"), "{c}");
        assert!(show(std::slice::from_ref(&c), &[Choice { provider: "claude".into(), model: "opus[1m]".into(), answers: true, problem: "" }]).contains("(now)"));
        let _ = std::fs::remove_dir_all(&p.root);
    }

    #[test]
    fn missing_broken_and_odd_files() {
        let p = home("odd");
        assert!(current(&p).unwrap().is_empty());
        set(&p, "claude", "m").unwrap();
        assert_eq!(current(&p).unwrap(), ["claude:m"]);
        assert!(text(&p).contains("[route.quick]"), "the starter's other routes: {}", text(&p));
        // Broken, not text, or written in a way that can't be added to: left as it is.
        for bad in [&b"[route.apps\nchain = 1"[..], b"\xff\xfe\x00", b"[route.apps]\nchain = \"x\"\n", b"route = { quick = { chain = [\"a\"] } }\n"] {
            std::fs::write(p.routes_toml(), bad).unwrap();
            assert!(set(&p, "claude", "m").is_err());
            assert!(add_route(&p).unwrap().starts_with("left"));
            assert_eq!(std::fs::read(p.routes_toml()).unwrap(), bad);
        }
        assert!(!p.root.join("routes.toml.new").exists());
        let _ = std::fs::remove_dir_all(&p.root);
    }

    #[test]
    fn install_adds_it_once() {
        let p = home("install");
        assert_eq!(add_route(&p), None, "a new file comes from the starter");
        let r: RoutesToml = toml::from_str(crate::install::ROUTES_TOML).unwrap();
        assert_eq!(r.route[ROUTE].chain, [USUAL]);
        let old = "# mine\n[route.quick]\nchain = [\"a\"]\n";
        std::fs::write(p.routes_toml(), old).unwrap();
        assert!(add_route(&p).unwrap().starts_with("added"));
        assert!(text(&p).starts_with(old) && current(&p).unwrap() == [USUAL]);
        set(&p, "claude", "mine").unwrap();
        let mine = text(&p);
        assert_eq!(add_route(&p), None);
        assert_eq!(text(&p), mine);
        let _ = std::fs::remove_dir_all(&p.root);
    }

    #[test]
    fn many_at_once() {
        let p = home("many");
        let old = "# mine\n[route.quick]\nchain = [\"a\"]\n";
        std::fs::write(p.routes_toml(), old).unwrap();
        std::thread::scope(|s| {
            for i in 0..8 {
                let p = &p;
                s.spawn(move || (0..10).for_each(|n| set(p, "claude", &format!("m{i}-{n}")).unwrap()));
            }
            s.spawn(|| (0..200).for_each(|_| assert!(std::fs::read_to_string(p.routes_toml()).is_ok_and(|t| t.starts_with(old)), "always whole")));
        });
        let t = text(&p);
        assert!(t.starts_with(old) && t.matches("[route.apps]").count() == 1, "{t}");
        let _ = std::fs::remove_dir_all(&p.root);
    }

    #[test]
    fn numbers() {
        assert_eq!((number("\r\n", 3).unwrap(), number(" 3\n", 3).unwrap()), (None, Some(2)));
        assert!(["0", "4", "x", "-1"].iter().all(|t| number(t, 3).is_err()));
    }
}
