//! `relay install` on a PC that has Relay already: provider files that are still as Relay shipped them become today's, and
//! edited ones get what is new around the edits. The file as it was is kept next to it.
//!
//! Before a release, copy each starter that is about to change to `starters/shipped/<the last version>/` and name it in
//! [`SHIPPED`]: that is how the files of the version before are known.

use crate::install::{STARTERS, TEMPLATES, claude_profiles};
use crate::paths::Paths;
use std::collections::BTreeSet;
use std::path::Path;
use toml::{Table, Value};
use toml_edit::{DocumentMut, Item};

/// What earlier versions shipped, oldest first; one that stayed the same is here once.
const SHIPPED: &[(&str, &[&str])] = &[
    ("claude-ollama.toml", &[include_str!("../starters/shipped/v0.1.0/claude-ollama.toml"), include_str!("../starters/shipped/v0.3.1-dev/claude-ollama.toml"), include_str!("../starters/shipped/v0.3.1-dev2/claude-ollama.toml")]),
    ("claude.toml", &[include_str!("../starters/shipped/v0.1.0/claude.toml"), include_str!("../starters/shipped/v0.3.1-dev/claude.toml"), include_str!("../starters/shipped/v0.3.1-dev2/claude.toml")]),
    ("codex.toml", &[include_str!("../starters/shipped/v0.1.0/codex.toml"), include_str!("../starters/shipped/v0.3.1-dev/codex.toml")]),
    ("deepcode.toml", &[include_str!("../starters/shipped/v0.1.0/deepcode.toml"), include_str!("../starters/shipped/v0.3.1-dev/deepcode.toml")]),
    ("ollama.toml", &[include_str!("../starters/shipped/v0.1.0/ollama.toml")]),
    ("opencode-ollama.toml", &[include_str!("../starters/shipped/v0.1.0/opencode-ollama.toml"), include_str!("../starters/shipped/v0.3.1-dev/opencode-ollama.toml")]),
    ("opencode.toml", &[include_str!("../starters/shipped/v0.1.0/opencode.toml"), include_str!("../starters/shipped/v0.3.1-dev/opencode.toml")]),
    ("ori.toml", &[include_str!("../starters/shipped/v0.1.0/ori.toml"), include_str!("../starters/shipped/v0.3.1-dev/ori.toml")]),
    ("qwen.toml", &[include_str!("../starters/shipped/v0.1.0/qwen.toml")]),
    ("antigravity.toml", &[include_str!("../starters/shipped/v0.2.0/antigravity.toml"), include_str!("../starters/shipped/v0.3.0/antigravity.toml"), include_str!("../starters/shipped/v0.3.1-dev/antigravity.toml")]),
];

/// A section and a key in it; "" is the top of the file.
type Key = (String, String);

/// These go together: `[agents]` adds its one tool to the list its mode has, so it fits only the modes it came with.
const TOGETHER: &[(&str, &str)] = &[("permissions", "ask"), ("permissions", "auto"), ("permissions", "allow"), ("agents", "args"), ("agents", "readonly")];

pub fn run(paths: &Paths) -> Vec<String> {
    run_with(paths, &dirs::home_dir().unwrap_or_default())
}

pub fn run_with(paths: &Paths, home: &Path) -> Vec<String> {
    let files = STARTERS.iter().chain(TEMPLATES).map(|(n, t)| (n.to_string(), *n, *t));
    let claude = STARTERS.iter().find(|(n, _)| *n == "claude.toml").map(|(_, t)| *t).unwrap_or_default();
    // A profile made by hand may be a whole copy of claude's.
    let profiles = claude_profiles(home).into_iter().map(|n| (format!("{n}.toml"), "claude.toml", claude));
    let mut report = vec![];
    for (name, family, new) in files.chain(profiles) {
        let file = paths.providers().join(&name);
        let Ok(text) = std::fs::read_to_string(&file) else { continue };
        let older = SHIPPED.iter().find(|(n, _)| *n == family).map_or(&[][..], |(_, all)| all);
        let shown = file.display();
        let (text, kept) = match updated(&text, older, new) {
            Ok(Some(x)) => x,
            Ok(None) => continue,
            Err(why) => {
                report.push(format!("left   {shown}: not brought up to date, {why}"));
                continue;
            }
        };
        let yours = if kept.is_empty() { String::new() } else { format!("; yours differ from Relay's new ones and were kept: {}", kept.join(", ")) };
        let Some(text) = text else {
            report.push(format!("kept   {shown}{yours}"));
            continue;
        };
        let dirs = [paths.providers(), paths.templates()];
        if let Err(e) = crate::provider::parse_provider_in(&text, name.strip_suffix(".toml"), &[&dirs[0], &dirs[1]]) {
            report.push(format!("left   {shown}: not brought up to date, the result would not load: {e:#}"));
            continue;
        }
        // Not *.toml: Relay would read it as a provider.
        let before = file.with_file_name(format!("{name}.bak-{}", chrono::Local::now().format("%Y%m%d-%H%M%S")));
        let part = file.with_file_name(format!("{name}.new"));
        let done = std::fs::copy(&file, &before).and_then(|_| std::fs::write(&part, text)).and_then(|_| std::fs::rename(&part, &file));
        report.push(match done {
            Ok(()) => format!("updated {shown} (the file before: {}){yours}", before.display()),
            Err(e) => format!("left   {shown}: can't write it: {e}"),
        });
    }
    report
}

fn plain(text: &str) -> String {
    text.replace("\r\n", "\n").trim_end().to_string()
}

fn get<'a>(t: &'a Table, (section, key): &Key) -> Option<&'a Value> {
    if section.is_empty() { t.get(key) } else { t.get(section)?.as_table()?.get(key) }
}

/// Every value of a file, sections one level deep.
fn keys(t: &Table) -> BTreeSet<Key> {
    let mut all = BTreeSet::new();
    for (k, v) in t {
        match v {
            Value::Table(s) => all.extend(s.keys().map(|x| (k.clone(), x.clone()))),
            _ => drop(all.insert((String::new(), k.clone()))),
        }
    }
    all
}

fn differ(a: &Table, b: &Table) -> usize {
    keys(a).union(&keys(b)).filter(|k| get(a, k) != get(b, k)).count()
}

/// Does this file still start its CLI as ours did (more may be added to `run`), and read its output the same way? What
/// is new relies on it.
fn still_ours(file: &Table, base: &Table) -> bool {
    let run = |t: &Table| t.get("run").and_then(|r| r.as_array()).cloned().unwrap_or_default();
    run(file).starts_with(&run(base)) && ["prompt", "output", "runner"].iter().all(|k| file.get(*k) == base.get(*k))
}

/// The new text (None: as it is), and the keys that are the user's where Relay's changed too. None: nothing to do.
type Update = Option<(Option<String>, Vec<String>)>;

fn updated(text: &str, older: &[&str], new: &str) -> Result<Update, &'static str> {
    let old = plain(text);
    if old == plain(new) {
        return Ok(None);
    }
    if older.iter().any(|o| plain(o) == old) {
        return Ok(Some((Some(new.into()), vec![])));
    }
    let mine: Table = toml::from_str(text).map_err(|_| "it can't be read as TOML")?;
    if mine.contains_key("extends") {
        return Ok(None); // it follows the file it builds on
    }
    let ours: Table = toml::from_str(new).map_err(|_| "Relay's own is broken")?;
    // The one it was made from is the one it is most like; of two, the newer.
    let bases = older.iter().filter_map(|o| toml::from_str::<Table>(o).ok()).chain([ours.clone()]);
    let base = bases.rev_min_by_key(|b| differ(&mine, b)).ok_or("Relay's own is broken")?;
    if !still_ours(&mine, &base) {
        return Err("it runs its CLI in another way than Relay's own file");
    }
    let mut doc: DocumentMut = text.parse().map_err(|_| "it can't be read as TOML")?;
    let from: DocumentMut = new.parse().map_err(|_| "Relay's own is broken")?;
    let mut want = mine.clone();
    let mut kept = vec![];
    let is_together = |k: &Key| TOGETHER.contains(&(k.0.as_str(), k.1.as_str()));
    let edited = TOGETHER.iter().map(|(s, k)| (s.to_string(), k.to_string())).any(|k| get(&mine, &k) != get(&base, &k) && get(&mine, &k) != get(&ours, &k));
    for k in keys(&base).union(&keys(&ours)) {
        let (b, n, m) = (get(&base, k), get(&ours, k), get(&mine, k));
        if b == n || m == n {
            continue;
        }
        let label = if k.0.is_empty() { k.1.clone() } else { format!("[{}] {}", k.0, k.1) };
        // A section of the user's own, which ours had not: theirs, whole.
        let own_section = !k.0.is_empty() && mine.contains_key(&k.0) && !base.contains_key(&k.0);
        let mut value = from_item(&from, k);
        if k.0.is_empty() && k.1 == "run" && m != b {
            // What they added stays behind what is new.
            let list = |v: Option<&Value>| v.and_then(|v| v.as_array()).cloned().unwrap_or_default();
            let (b, n, m) = (list(b), list(n), list(m));
            if !n.starts_with(&b) {
                kept.push(label);
                continue;
            }
            let more: Vec<Value> = m[b.len()..].iter().filter(|x| !n[b.len()..].contains(x)).cloned().collect();
            if !more.is_empty() {
                kept.push("what you added to run".into());
            }
            let all: Vec<Value> = n.into_iter().chain(more).collect();
            let mut array = toml_edit::Array::new();
            for x in &all {
                array.push(x.as_str().ok_or("its `run` isn't a list of texts")?);
            }
            value = Some(toml_edit::value(array));
        } else if m != b || own_section || is_together(k) && edited {
            kept.push(label);
            continue;
        }
        put(&mut doc, &mut want, k, value, &from)?;
    }
    let text = if text.contains("\r\n") { doc.to_string().replace("\r\n", "\n").replace('\n', "\r\n") } else { doc.to_string() };
    // Read again, it must say what was meant.
    if toml::from_str::<Table>(&text).ok().as_ref() != Some(&want) {
        return Err("changing it would change the rest of the file");
    }
    let changed = want != mine;
    Ok((changed || !kept.is_empty()).then_some((changed.then_some(text), kept)))
}

trait Nearest: Iterator<Item = Table> + Sized {
    /// The last of those with the least.
    fn rev_min_by_key(self, by: impl Fn(&Table) -> usize) -> Option<Table> {
        self.fold(None, |best: Option<(usize, Table)>, t| {
            let n = by(&t);
            if best.as_ref().is_none_or(|(m, _)| n <= *m) { Some((n, t)) } else { best }
        })
        .map(|(_, t)| t)
    }
}
impl<I: Iterator<Item = Table>> Nearest for I {}

fn from_item(doc: &DocumentMut, (section, key): &Key) -> Option<Item> {
    if section.is_empty() { doc.get(key).cloned() } else { doc.get(section)?.get(key).cloned() }
}

/// Sets a key in the text and in what it should come to; None takes it out. A section that isn't there comes with its
/// comment, behind the others.
fn put(doc: &mut DocumentMut, want: &mut Table, (section, key): &Key, item: Option<Item>, from: &DocumentMut) -> Result<(), &'static str> {
    let value: Option<Value> = match &item {
        Some(i) => Some(toml::from_str::<Table>(&format!("x = {}", i.as_value().ok_or("Relay's own has a section in a section")?.to_string().trim())).map_err(|_| "Relay's own is broken")?.remove("x").ok_or("Relay's own is broken")?),
        None => None,
    };
    let (table, into) = if section.is_empty() {
        (doc.as_table_mut(), want)
    } else {
        if !doc.contains_key(section) {
            let mut t = from.get(section).and_then(|s| s.as_table()).cloned().unwrap_or_default();
            t.clear();
            t.set_position(None);
            doc.insert(section, Item::Table(t));
        }
        let into = want.entry(section.clone()).or_insert_with(|| Value::Table(Table::new())).as_table_mut().ok_or("a section of it isn't one")?;
        (doc.get_mut(section).and_then(|s| s.as_table_mut()).ok_or("a section of it isn't written as one")?, into)
    };
    match (item, value) {
        (Some(i), Some(v)) => {
            // An existing key keeps its place and its comments.
            if let Some(old) = table.get_mut(key) { *old = i } else { table.insert(key, i); }
            into.insert(key.clone(), v);
        }
        _ => {
            table.remove(key);
            into.remove(key);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::parse_provider;

    fn ours(name: &str) -> &'static str {
        STARTERS.iter().chain(TEMPLATES).find(|(n, _)| *n == name).unwrap().1
    }
    fn older(name: &str) -> &'static [&'static str] {
        SHIPPED.iter().find(|(n, _)| *n == name).unwrap().1
    }

    #[test]
    fn every_file_ever_shipped_becomes_todays() {
        for (name, all) in SHIPPED {
            for old in *all {
                for text in [old.to_string(), old.replace('\n', "\r\n")] {
                    match updated(&text, all, ours(name)).unwrap() {
                        Some((Some(new), kept)) => assert!(new == ours(name) && kept.is_empty(), "{name}"),
                        None => assert_eq!(plain(&text), plain(ours(name)), "{name}"),
                        x => panic!("{name}: {x:?}"),
                    }
                }
            }
            assert!(updated(ours(name), all, ours(name)).unwrap().is_none());
            // Edited, each of them can still be merged, and what comes out loads.
            for old in *all {
                let text = format!("{old}\n# mine\n[usage]\nrun = [\"x\"]\n");
                if toml::from_str::<Table>(&text).is_err() {
                    continue;
                }
                let Some((Some(new), _)) = updated(&text, all, ours(name)).unwrap_or_else(|e| panic!("{name}: {e}")) else { continue };
                parse_provider(&new, None).unwrap_or_else(|e| panic!("{name}: {e:#}\n{new}"));
                assert!(new.contains("# mine"));
            }
        }
    }

    #[test]
    fn edits_stay_and_the_rest_is_todays() {
        let all = older("claude.toml");
        // The last one that had another `run` than today's.
        let old = &all[1];
        let text = old
            .replace("\"--include-partial-messages\"]\nprompt", "\"--include-partial-messages\",\n           # mine\n           \"--strict-mcp-config\", \"--mcp-config\", \"mine.json\"]\nprompt")
            .replace("concurrency = 4", "concurrency = 9 # my PC is fast");
        let (new, kept) = updated(&text, all, ours("claude.toml")).unwrap().unwrap();
        let new = new.unwrap();
        let (p, _) = parse_provider(&new, None).unwrap();
        assert_eq!(kept, ["what you added to run"]);
        assert_eq!(p.run[p.run.len() - 3..], ["--strict-mcp-config", "--mcp-config", "mine.json"]);
        assert!(new.contains("concurrency = 9 # my PC is fast") && new.contains("[caller]") && new.contains("# What an app brings"));
        assert!(p.takes_servers() && p.permissions.unwrap().readonly.unwrap()[1].contains("Bash"));
        assert!(updated(&new, all, ours("claude.toml")).unwrap().is_none_or(|(t, _)| t.is_none()), "once is enough");

        // A mode of their own: it stays, and with it what goes together with the modes.
        let text = old.replace("auto     = [\"--permission-mode\", \"auto\"]", "auto     = [\"--permission-mode\", \"acceptEdits\"]").replace('\n', "\r\n");
        let (new, kept) = updated(&text, all, ours("claude.toml")).unwrap().unwrap();
        let new = new.unwrap();
        let (p, _) = parse_provider(&new, None).unwrap();
        let perm = p.permissions.unwrap();
        assert_eq!(perm.auto.unwrap(), ["--permission-mode", "acceptEdits"]);
        assert!(!perm.allow.unwrap().contains(&"--tools".to_string()) && p.agents.unwrap().args.is_empty());
        assert!(perm.readonly.unwrap()[1].contains("Bash") && kept.iter().any(|k| k == "[permissions] auto"), "{kept:?}");
        assert!(!new.replace("\r\n", "").contains('\n'));

        // From before mode "answer", with an [answer] of their own: not mixed with ours.
        let text = format!("{}\n[answer]\nrun = [\"claude\", \"-p\", \"--tools\", \"\"]\n", all[0]);
        let (new, _) = updated(&text, all, ours("claude.toml")).unwrap().unwrap();
        let (p, _) = parse_provider(&new.unwrap(), None).unwrap();
        assert!(p.answer.unwrap().check.is_empty() && p.agents.is_some() && p.caller.is_some());
    }

    #[test]
    fn what_isnt_ours_is_left_alone() {
        let all = older("claude.toml");
        for text in ["name = \"claude\"\nrun = [\"wsl\", \"claude\", \"-p\"]\n", "not toml ["] {
            assert!(updated(text, all, ours("claude.toml")).is_err());
        }
        assert!(updated("name = \"claude\"\nextends = \"x\"\nrun = [\"y\"]\n", all, ours("claude.toml")).unwrap().is_none());
    }

    #[test]
    fn the_file_before_is_kept_and_profiles_follow() {
        let new_dir = |t: &str| {
            let d = std::env::temp_dir().join(format!("relay-refresh-{t}-{}", uuid::Uuid::new_v4().simple()));
            std::fs::create_dir_all(&d).unwrap();
            d
        };
        let (home, data) = (new_dir("home"), new_dir("data"));
        for p in ["claude-work", "claude-ultra"] {
            std::fs::create_dir_all(home.join(format!(".{p}"))).unwrap();
            std::fs::write(home.join(format!(".{p}")).join(".claude.json"), "{}").unwrap();
        }
        let paths = Paths::at(&data);
        crate::install::init_data_with(&paths, &home, &|c| c == "claude").unwrap();
        let live = |n: &str| paths.providers().join(format!("{n}.toml"));
        assert!(run_with(&paths, &home).is_empty(), "a new install is today's");
        let old = older("claude.toml").last().unwrap();
        std::fs::write(live("claude"), old).unwrap();
        // One profile builds on claude, the other is a whole file.
        let profile = std::fs::read_to_string(live("claude-work")).unwrap();
        let whole = old.replace("name    = \"claude\"", "name    = \"claude-ultra\"");
        std::fs::write(live("claude-ultra"), &whole).unwrap();
        let report = run_with(&paths, &home);
        assert_eq!(report.iter().filter(|l| l.starts_with("updated")).count(), 2, "{report:?}");
        assert_eq!(std::fs::read_to_string(live("claude")).unwrap(), ours("claude.toml"));
        assert_eq!(std::fs::read_to_string(live("claude-work")).unwrap(), profile);
        let (loaded, errors) = crate::provider::load_dir(&paths.providers(), &[&paths.templates()]);
        assert!(errors.is_empty(), "{errors:?}");
        for n in ["claude", "claude-work", "claude-ultra"] {
            assert!(loaded.iter().find(|l| l.provider.name == n).unwrap().provider.takes_servers(), "{n}");
        }
        let kept: Vec<_> = std::fs::read_dir(paths.providers()).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().contains(".bak-")).collect();
        assert!(kept.len() == 2 && kept.iter().any(|e| std::fs::read_to_string(e.path()).unwrap() == *old));
        assert!(run_with(&paths, &home).is_empty(), "again: nothing");
        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&data);
    }
}
