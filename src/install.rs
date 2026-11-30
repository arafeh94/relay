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

/// Data dir, starter files and the stdio key. Safe to run again (keeps edits).
pub fn init_data(paths: &Paths) -> Result<Vec<String>> {
    paths.ensure()?;
    std::fs::create_dir_all(paths.templates())?;
    let mut report = Vec::new();
    write_if_missing(&paths.relay_toml(), RELAY_TOML, &mut report)?;
    write_if_missing(&paths.routes_toml(), ROUTES_TOML, &mut report)?;
    for (name, text) in STARTERS {
        write_if_missing(&paths.providers().join(name), text, &mut report)?;
    }
    for (name, text) in TEMPLATES {
        // Templates are ours: refresh them so fixes arrive with updates.
        std::fs::write(paths.templates().join(name), text)?;
    }
    report.push(format!("wrote  {} (templates)", paths.templates().display()));
    let db = Db::open(&paths.db())?;
    crate::tasks::migrate(&db)?;
    if !paths.stdio_key().exists() {
        let key = new_key();
        db.add_key("stdio", &key, "client", None)?;
        std::fs::write(paths.stdio_key(), &key)?;
        report.push(format!("wrote  {} (key for `relay stdio`)", paths.stdio_key().display()));
    }
    Ok(report)
}

/// Copy relay.exe (and relayw.exe next to it) into <data>in so autostart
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
    Ok(target)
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

pub fn install_skill() -> Result<PathBuf> {
    let dir = claude_dir().join("skills").join("relay-provider");
    std::fs::create_dir_all(&dir)?;
    let f = dir.join("SKILL.md");
    std::fs::write(&f, SKILL_MD)?;
    Ok(f)
}

/// Add Relay to Claude Code (user scope) with a fresh client key.
pub fn add_to_claude(paths: &Paths, port: u16) -> Result<String> {
    let db = Db::open(&paths.db())?;
    let key = new_key();
    db.add_key("claude-code", &key, "client", None)?;
    let json = mcp_config_json(port, &key)["mcpServers"]["relay"].to_string();
    let _ = std::process::Command::new("claude").args(["mcp", "remove", "relay", "-s", "user"]).output();
    let out = std::process::Command::new(crate::spawn::resolve("claude")?.program)
        .args(["mcp", "add-json", "relay", &json, "-s", "user"])
        .output()
        .context("running `claude mcp add-json`")?;
    if !out.status.success() {
        anyhow::bail!("claude mcp add-json failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok("added `relay` to Claude Code (user scope)".into())
}

pub fn remove_from_claude() {
    if let Ok(r) = crate::spawn::resolve("claude") {
        let _ = std::process::Command::new(r.program).args(["mcp", "remove", "relay", "-s", "user"]).output();
    }
    let _ = std::fs::remove_dir_all(claude_dir().join("skills").join("relay-provider"));
}
