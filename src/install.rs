//! `relay install` / `uninstall`: data dir, starter files, stdio key,
//! autostart at login (relayw.exe, no window, restarts on crash), and the
//! Claude Code MCP entry + relay-provider skill.

use crate::db::Db;
use crate::paths::Paths;
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

pub const STARTERS: &[(&str, &str)] = &[
    ("claude.toml", include_str!("../starters/claude.toml")),
    ("opencode.toml", include_str!("../starters/opencode.toml")),
    ("ori.toml", include_str!("../starters/ori.toml")),
    ("deepcode.toml", include_str!("../starters/deepcode.toml")),
    ("codex.toml", include_str!("../starters/codex.toml")),
    ("antigravity.toml", include_str!("../starters/antigravity.toml")),
    ("qwen.toml", include_str!("../starters/qwen.toml")),
];
pub const TEMPLATES: &[(&str, &str)] = &[
    ("ollama.toml", include_str!("../starters/templates/ollama.toml")),
    ("claude-ollama.toml", include_str!("../starters/templates/claude-ollama.toml")),
    ("opencode-ollama.toml", include_str!("../starters/templates/opencode-ollama.toml")),
];
pub const RELAY_TOML: &str = include_str!("../starters/relay.toml");
pub const ROUTES_TOML: &str = include_str!("../starters/routes.toml");
pub const SKILL_MD: &str = include_str!("../skills/relay-provider/SKILL.md");

pub fn new_key() -> String {
    use rand::RngExt;
    let bytes: [u8; 24] = rand::rng().random();
    format!("rk_{}", hex::encode(bytes))
}

fn write_if_missing(path: &Path, text: &str, report: &mut Vec<String>) -> Result<()> {
    if path.exists() {
        report.push(format!("kept   {}", path.display()));
        return Ok(());
    }
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::write(path, text)?;
    report.push(format!("wrote  {}", path.display()));
    Ok(())
}

/// Put a starter where it belongs: live in `providers\` when its CLI is on
/// PATH, else in `providers\templates\` with a note saying how to get it.
/// A live file is never touched (it may hold the user's edits), nor moved
/// back to the templates when the CLI can't be found. Returns whether the
/// provider is live.
fn place_provider(paths: &Paths, name: &str, text: &str, cli_found: &dyn Fn(&str) -> bool, report: &mut Vec<String>) -> Result<bool> {
    let live = paths.providers().join(name);
    let waiting = paths.templates().join(name);
    if live.exists() {
        report.push(format!("kept   {}", live.display()));
        let _ = std::fs::remove_file(&waiting);
        return Ok(true);
    }
    let cli = provider_cli(text).unwrap_or_default();
    if cli_found(&cli) {
        std::fs::write(&live, text)?;
        let _ = std::fs::remove_file(&waiting);
        report.push(format!("wrote  {} (`{cli}` found)", live.display()));
        return Ok(true);
    }
    let hint = install_hint(&cli);
    std::fs::write(&waiting, format!("# Not active: `{cli}` was not found on PATH.\n# To use it: {hint}.\n{text}"))?;
    report.push(format!("waits  {}: `{cli}` not found ({hint})", name.trim_end_matches(".toml")));
    Ok(false)
}

/// Turn on the providers that waited for a CLI which is there now, while Relay runs. Only those waiting in the
/// templates: a provider file the user deleted stays deleted. Returns the ones turned on.
pub fn scan(paths: &Paths) -> Vec<String> {
    if let Ok(mut d) = crate::spawn::NEW_DIRS.write() {
        *d = crate::userpath::now();
    }
    scan_with(paths, &|cli| crate::spawn::resolve(cli).is_ok())
}

pub fn scan_with(paths: &Paths, cli_found: &dyn Fn(&str) -> bool) -> Vec<String> {
    let mut on = Vec::new();
    for (name, text) in STARTERS {
        let waits = paths.templates().join(name).exists() && !paths.providers().join(name).exists();
        if waits && cli_found(&provider_cli(text).unwrap_or_default()) && place_provider(paths, name, text, cli_found, &mut vec![]).unwrap_or(false) {
            on.push(name.trim_end_matches(".toml").to_string());
        }
    }
    // Claude Code's other profiles waited with it.
    if on.iter().any(|n| n == "claude") {
        for e in std::fs::read_dir(paths.templates()).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let ours = std::fs::read_to_string(e.path()).is_ok_and(|t| t.contains("found by `relay install`"));
            let live = paths.providers().join(&name);
            if ours && !live.exists() && std::fs::rename(e.path(), live).is_ok() {
                on.push(name.trim_end_matches(".toml").to_string());
            }
        }
    }
    on
}

/// Claude Code profiles in the user's home: `.claude-<x>` folders that hold a
/// Claude config. Names that a shipped provider uses are left out.
pub fn claude_profiles(home: &Path) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(home) else { return vec![] };
    let mut out: Vec<String> = rd
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().to_str().map(String::from))
        .filter_map(|n| n.strip_prefix('.').map(String::from))
        .filter(|n| n.starts_with("claude-") && n.len() > "claude-".len())
        .filter(|n| n.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.'))
        .filter(|n| !STARTERS.iter().chain(TEMPLATES).any(|(f, _)| f.trim_end_matches(".toml") == n))
        .filter(|n| [".claude.json", ".credentials.json"].iter().any(|f| home.join(format!(".{n}")).join(f).is_file()))
        .collect();
    out.sort();
    out
}

/// How to get each starter's CLI, for the note on a starter that waits as a template.
pub const CLI_INSTALL: &[(&str, &str)] = &[
    ("claude", "npm install -g @anthropic-ai/claude-code"),
    ("opencode", "npm install -g opencode-ai"),
    ("ori", "see Ori's documentation"),
    ("deepcode", "see DeepCode's documentation"),
    ("codex", "npm install -g @openai/codex, then `codex login`"),
    ("agy", "PowerShell: irm https://antigravity.google/cli/install.ps1 | iex; macOS/Linux: curl -fsSL https://antigravity.google/cli/install.sh | bash; then run `agy` once to sign in"),
    ("qwen", "npm install -g @qwen-code/qwen-code, then run `qwen` and `/auth` to sign in"),
];

pub fn install_hint(cli: &str) -> String {
    let how = CLI_INSTALL.iter().find(|(c, _)| *c == cli).map(|(_, h)| format!(" ({h})")).unwrap_or_default();
    format!("install `{cli}`{how}, then run `relay install` again")
}

/// The program a provider file runs (first word of `run`), if any.
pub fn provider_cli(text: &str) -> Option<String> {
    let t: toml::Table = toml::from_str(text).ok()?;
    t.get("run")?.as_array()?.first()?.as_str().map(String::from)
}

/// Data dir, starter files and the stdio key. Safe to run again (keeps edits).
pub fn init_data(paths: &Paths) -> Result<Vec<String>> {
    let home = dirs::home_dir().unwrap_or_default();
    init_data_with(paths, &home, &|cli| crate::spawn::resolve(cli).is_ok())
}

/// `init_data` with the home folder and the "is this CLI installed?" check
/// passed in (tests use a fake home and a fake PATH).
pub fn init_data_with(paths: &Paths, home: &Path, cli_found: &dyn Fn(&str) -> bool) -> Result<Vec<String>> {
    paths.ensure()?;
    std::fs::create_dir_all(paths.templates())?;
    let mut report = Vec::new();
    write_if_missing(&paths.relay_toml(), RELAY_TOML, &mut report)?;
    write_if_missing(&paths.routes_toml(), ROUTES_TOML, &mut report)?;
    for (name, text) in TEMPLATES {
        // Templates are ours: refresh them so fixes arrive with updates.
        std::fs::write(paths.templates().join(name), text)?;
    }
    report.push(format!("wrote  {} (templates)", paths.templates().display()));
    let mut claude_live = false;
    for (name, text) in STARTERS {
        let live = place_provider(paths, name, text, cli_found, &mut report)?;
        claude_live |= live && *name == "claude.toml";
    }
    for profile in claude_profiles(home) {
        let name = format!("{profile}.toml");
        let text = format!(
            "# Claude Code profile in ~/.{profile}, found by `relay install`.\n\
             name    = \"{profile}\"\n\
             extends = \"claude\"\n\
             description = \"Claude Code, profile .{profile}\"\n\n\
             [env]\n\
             CLAUDE_CONFIG_DIR = \"{{home}}/.{profile}\"\n"
        );
        if claude_live {
            write_if_missing(&paths.providers().join(&name), &text, &mut report)?;
            let _ = std::fs::remove_file(paths.templates().join(&name));
        } else if !paths.providers().join(&name).exists() {
            std::fs::write(paths.templates().join(&name), &text)?;
            report.push(format!("waits  {profile}: Claude Code is not installed ({})", install_hint("claude")));
        }
    }
    let db = Db::open(&paths.db())?;
    crate::tasks::migrate(&db)?;
    crate::team::migrate(&db)?;
    if !paths.stdio_key().exists() {
        let key = new_key();
        db.add_key("stdio", &key, "client", None)?;
        std::fs::write(paths.stdio_key(), &key)?;
        report.push(format!("wrote  {} (key for `relay stdio`)", paths.stdio_key().display()));
    }
    Ok(report)
}

/// Copy relay.exe (and relayw.exe next to it) into <data>\bin so autostart
/// doesn't point into a build folder. Returns the installed relay.exe.
pub fn install_bins(paths: &Paths) -> Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let bin = paths.root.join("bin");
    std::fs::create_dir_all(&bin)?;
    let target = bin.join("relay.exe");
    // Copies renamed away by an earlier update: delete the ones no longer running.
    if let Ok(rd) = std::fs::read_dir(&bin) {
        for e in rd.flatten() {
            if e.file_name().to_string_lossy().contains(".exe.old-") {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    let same = std::fs::canonicalize(&exe).ok() == std::fs::canonicalize(&target).ok();
    if !same {
        for name in ["relay.exe", "relayw.exe"] {
            let src = exe.with_file_name(name);
            if src.exists() {
                let dst = bin.join(name);
                // A running copy can't be overwritten, but it can be renamed away.
                if dst.exists() && std::fs::remove_file(&dst).is_err() {
                    let _ = std::fs::rename(&dst, bin.join(format!("{name}.old-{}", std::process::id())));
                }
                std::fs::copy(&src, &dst).with_context(|| format!("copying {name} to {}", bin.display()))?;
            }
        }
    }
    std::fs::write(relay_cmd_path(paths), RELAY_CMD).with_context(|| format!("writing {}", relay_cmd_path(paths).display()))?;
    Ok(target)
}

/// `<data>\bin\relay.cmd`: the one command callers use, whichever runtime is
/// installed (the Node runtime writes its own, running node.exe + relay.js).
pub const RELAY_CMD: &str = "@\"%~dp0relay.exe\" %*\r\n";

pub fn relay_cmd_path(paths: &Paths) -> PathBuf {
    paths.root.join("bin").join("relay.cmd")
}

/// Remove `bin\relay.cmd` if it is ours (uninstall).
pub fn remove_relay_cmd(paths: &Paths) {
    let p = relay_cmd_path(paths);
    if std::fs::read_to_string(&p).is_ok_and(|t| t == RELAY_CMD) {
        let _ = std::fs::remove_file(p);
    }
}

fn relayw_path(relay_exe: &Path) -> PathBuf {
    let w = relay_exe.with_file_name("relayw.exe");
    if w.exists() { w } else { relay_exe.to_path_buf() }
}

const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

pub fn autostart_on(relay_exe: &Path) -> Result<String> {
    let w = relayw_path(relay_exe);
    let cmd = if w.file_name().and_then(|n| n.to_str()) == Some("relayw.exe") {
        format!("\"{}\"", w.display())
    } else {
        format!("\"{}\" serve", w.display())
    };
    let st = std::process::Command::new("reg")
        .args(["add", RUN_KEY, "/v", "Relay", "/t", "REG_SZ", "/d", &cmd, "/f"])
        .output()
        .context("reg.exe")?;
    if !st.status.success() {
        anyhow::bail!("reg add failed: {}", String::from_utf8_lossy(&st.stderr));
    }
    Ok(cmd)
}

pub fn autostart_off() -> Result<()> {
    let _ = std::process::Command::new("reg").args(["delete", RUN_KEY, "/v", "Relay", "/f"]).output();
    Ok(())
}

pub fn mcp_config_json(port: u16, key: &str) -> serde_json::Value {
    serde_json::json!({
        "mcpServers": {
            "relay": {
                "type": "http",
                "url": format!("http://127.0.0.1:{port}/mcp"),
                "headers": {"Authorization": format!("Bearer {key}")}
            }
        }
    })
}

/// Claude Code's config dir (CLAUDE_CONFIG_DIR or ~/.claude).
pub fn claude_dir() -> PathBuf {
    std::env::var("CLAUDE_CONFIG_DIR")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join(".claude"))
}

/// Claude Code config dirs to register in: the default one (None) plus every
/// profile (~/.claude-<x>), as the Node runtime does, so switching runtime
/// replaces every entry the other one wrote.
fn claude_config_dirs() -> Vec<Option<PathBuf>> {
    let home = dirs::home_dir().unwrap_or_default();
    std::iter::once(None).chain(claude_profiles(&home).into_iter().map(|p| Some(home.join(format!(".{p}"))))).collect()
}

fn claude_cmd(r: &crate::spawn::Resolved, dir: &Option<PathBuf>) -> std::process::Command {
    let mut c = std::process::Command::new(&r.program);
    c.args(&r.prefix);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(crate::spawn::CREATE_NO_WINDOW);
    }
    if let Some(d) = dir {
        c.env("CLAUDE_CONFIG_DIR", d);
    }
    c
}

pub fn install_skill() -> Result<Vec<PathBuf>> {
    let mut out = vec![];
    for d in claude_config_dirs() {
        let dir = d.unwrap_or_else(claude_dir).join("skills").join("relay-provider");
        std::fs::create_dir_all(&dir)?;
        let f = dir.join("SKILL.md");
        std::fs::write(&f, SKILL_MD)?;
        out.push(f);
    }
    Ok(out)
}

/// Add Relay to Claude Code (user scope, default config and every profile) with a fresh client key.
pub fn add_to_claude(paths: &Paths, port: u16) -> Result<String> {
    let program = crate::spawn::resolve("claude")?;
    let db = Db::open(&paths.db())?;
    let key = new_key();
    db.add_key("claude-code", &key, "client", None)?;
    let json = mcp_config_json(port, &key)["mcpServers"]["relay"].to_string();
    let mut done = vec![];
    for dir in claude_config_dirs() {
        let _ = claude_cmd(&program, &dir).args(["mcp", "remove", "relay", "-s", "user"]).output();
        let out = claude_cmd(&program, &dir).args(["mcp", "add-json", "relay", &json, "-s", "user"]).output().context("running `claude mcp add-json`")?;
        if !out.status.success() {
            anyhow::bail!("claude mcp add-json failed: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
        done.push(dir.as_ref().and_then(|d| d.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "default".into()));
    }
    Ok(format!("added `relay` to Claude Code (user scope: {})", done.join(", ")))
}

pub fn remove_from_claude() {
    let program = crate::spawn::resolve("claude").ok();
    for dir in claude_config_dirs() {
        if let Some(p) = &program {
            let _ = claude_cmd(p, &dir).args(["mcp", "remove", "relay", "-s", "user"]).output();
        }
        let _ = std::fs::remove_dir_all(dir.unwrap_or_else(claude_dir).join("skills").join("relay-provider"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("relay-install-{tag}-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A fake home: two real profiles, one folder without a Claude config,
    /// and one whose name a shipped template already uses.
    fn fake_home() -> PathBuf {
        let home = tmp("home");
        for (dir, file) in [(".claude-work", ".claude.json"), (".claude-ultra", ".credentials.json"), (".claude-ollama", ".claude.json")] {
            std::fs::create_dir_all(home.join(dir)).unwrap();
            std::fs::write(home.join(dir).join(file), "{}").unwrap();
        }
        std::fs::create_dir_all(home.join(".claude-empty")).unwrap();
        home
    }

    #[test]
    fn finds_only_real_profiles() {
        let home = fake_home();
        assert_eq!(claude_profiles(&home), vec!["claude-ultra", "claude-work"]);
        assert!(claude_profiles(&home.join("missing")).is_empty());
    }

    #[test]
    fn starters_go_live_only_when_their_cli_is_found() {
        let (home, data) = (fake_home(), tmp("data"));
        let paths = Paths::at(&data);
        let only = |names: &'static [&'static str]| move |c: &str| names.contains(&c);
        let report = init_data_with(&paths, &home, &only(&["claude"])).unwrap();

        // claude and its profiles are live; the rest wait with a note.
        for n in ["claude", "claude-work", "claude-ultra"] {
            assert!(paths.providers().join(format!("{n}.toml")).is_file(), "{n} live: {report:?}");
        }
        assert!(!paths.providers().join("claude-empty.toml").exists());
        assert!(!paths.providers().join("opencode.toml").exists());
        let waiting = std::fs::read_to_string(paths.templates().join("opencode.toml")).unwrap();
        assert!(waiting.starts_with("# Not active: `opencode` was not found on PATH."), "{waiting}");
        assert!(waiting.contains("npm install -g opencode-ai"));
        assert!(report.iter().any(|l| l.starts_with("waits  opencode")), "{report:?}");

        // Everything loads: profiles resolve `extends`, waiting starters are templates.
        let (live, errors) = crate::provider::load_dir(&paths.providers(), &[&paths.templates()]);
        assert!(errors.is_empty(), "{errors:?}");
        let work = live.iter().find(|l| l.provider.name == "claude-work").unwrap();
        assert_eq!(work.provider.run.first().map(String::as_str), Some("claude"));
        assert_eq!(work.provider.env.get("CLAUDE_CONFIG_DIR").map(String::as_str), Some("{home}/.claude-work"));
        let (tmpl, errors) = crate::provider::load_dir(&paths.templates(), &[&paths.providers()]);
        assert!(errors.is_empty(), "{errors:?}");
        let oc = tmpl.iter().find(|l| l.provider.name == "opencode").unwrap();
        assert!(!oc.needs_endpoint);

        // The user edits claude.toml; opencode gets installed; claude goes off PATH.
        let edited = std::fs::read_to_string(paths.providers().join("claude.toml")).unwrap() + "\n# my edit\n";
        std::fs::write(paths.providers().join("claude.toml"), &edited).unwrap();
        init_data_with(&paths, &home, &only(&["opencode"])).unwrap();
        assert!(paths.providers().join("opencode.toml").is_file(), "promoted");
        assert!(!paths.templates().join("opencode.toml").exists(), "no copy left waiting");
        assert_eq!(std::fs::read_to_string(paths.providers().join("claude.toml")).unwrap(), edited, "kept, not demoted");
        assert!(paths.providers().join("claude-work.toml").is_file());
        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn relay_cmd_is_written_and_removed() {
        let data = tmp("cmd");
        let paths = Paths::at(&data);
        install_bins(&paths).unwrap();
        let cmd = relay_cmd_path(&paths);
        assert_eq!(std::fs::read_to_string(&cmd).unwrap(), "@\"%~dp0relay.exe\" %*\r\n");
        remove_relay_cmd(&paths);
        assert!(!cmd.exists());
        // One the Node runtime wrote is not ours to remove.
        std::fs::write(&cmd, "@\"C:\\node.exe\" \"x\\relay.js\" %*\r\n").unwrap();
        remove_relay_cmd(&paths);
        assert!(cmd.exists());
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn a_scan_turns_on_what_was_installed_meanwhile() {
        let (home, data) = (fake_home(), tmp("data"));
        let paths = Paths::at(&data);
        init_data_with(&paths, &home, &|c| c == "opencode").unwrap();
        let live = |n: &str| paths.providers().join(format!("{n}.toml"));
        assert!(scan_with(&paths, &|c| c == "opencode").is_empty(), "nothing new");
        // Codex and Claude Code are installed; the user deleted OpenCode's file.
        std::fs::remove_file(live("opencode")).unwrap();
        let on = scan_with(&paths, &|c| ["opencode", "codex", "claude"].contains(&c));
        assert!(["codex", "claude", "claude-work", "claude-ultra"].iter().all(|n| on.contains(&n.to_string()) && live(n).is_file()), "{on:?}");
        assert!(!live("opencode").exists(), "deleted stays deleted");
        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn profiles_wait_with_claude() {
        let (home, data) = (fake_home(), tmp("data"));
        let paths = Paths::at(&data);
        init_data_with(&paths, &home, &|_| false).unwrap();
        assert!(!paths.providers().join("claude-work.toml").exists());
        assert!(paths.templates().join("claude-work.toml").is_file());
        // Installing Claude Code later turns both on.
        init_data_with(&paths, &home, &|c| c == "claude").unwrap();
        assert!(paths.providers().join("claude-work.toml").is_file());
        assert!(!paths.templates().join("claude-work.toml").exists());
        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&data);
    }
}