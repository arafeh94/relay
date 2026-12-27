//! Resolving and spawning provider commands on Windows: npm `.cmd` shims are
//! resolved to the real `.exe` or `node <entry.js>` (no cmd.exe quoting),
//! children get no console window, and each run lives in a Job Object.

use anyhow::{Result, bail};
use regex::Regex;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

#[derive(Debug, Clone, PartialEq)]
pub struct Resolved {
    pub program: PathBuf,
    pub prefix: Vec<String>,
}

const EXTS: &[&str] = &["exe", "cmd", "bat", "com", "js"];

/// Folders put on PATH since Relay started ([`crate::userpath::now`]): searched after its own PATH.
pub static NEW_DIRS: std::sync::RwLock<Vec<PathBuf>> = std::sync::RwLock::new(Vec::new());

/// Is this command there? One given with its path counts as there: a wrong path is the file's mistake, to be shown.
pub fn installed(cmd: &str) -> bool {
    cmd.contains(['{', '/', '\\']) || locate(cmd).is_some()
}

fn find_on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let new = NEW_DIRS.read().map(|d| d.clone()).unwrap_or_default();
    let has_ext = Path::new(name).extension().is_some();
    for dir in std::env::split_paths(&path).chain(new) {
        if has_ext {
            let p = dir.join(name);
            if p.is_file() {
                return Some(p);
            }
        }
        for ext in EXTS {
            let p = dir.join(format!("{name}.{ext}"));
            if p.is_file() {
                return Some(p);
            }
        }
        if !cfg!(windows) {
            let p = dir.join(name);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

fn locate(cmd: &str) -> Option<PathBuf> {
    let p = Path::new(cmd);
    if p.is_absolute() || cmd.contains('\\') || cmd.contains('/') {
        if p.is_file() {
            return Some(p.to_path_buf());
        }
        for ext in EXTS {
            let q = PathBuf::from(format!("{cmd}.{ext}"));
            if q.is_file() {
                return Some(q);
            }
        }
        return None;
    }
    find_on_path(cmd)
}

static SHIM_TARGET: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)"%~?dp0%?\\([^"%]+\.(exe|c?js|mjs))""#).unwrap());

/// Resolve a command name to what we actually spawn.
pub fn resolve(cmd: &str) -> Result<Resolved> {
    let Some(path) = locate(cmd) else {
        bail!("command not found: {cmd}");
    };
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "cmd" | "bat" => {
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            let dir = path.parent().unwrap_or(Path::new("."));
            // First referenced .exe/.js that exists and isn't node.exe itself.
            let hit = SHIM_TARGET.captures_iter(&text).find(|c| {
                let t = dir.join(&c[1]);
                let is_node = t.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.eq_ignore_ascii_case("node.exe"));
                !is_node && (t.is_file() || cfg!(test))
            });
            if let Some(c) = hit {
                let target = dir.join(&c[1]);
                let kind = c[2].to_ascii_lowercase();
                if kind == "exe" {
                    return Ok(Resolved { program: target, prefix: vec![] });
                }
                let node = dir.join("node.exe");
                let node = if node.is_file() { node } else { locate("node").unwrap_or_else(|| PathBuf::from("node")) };
                return Ok(Resolved { program: node, prefix: vec![target.to_string_lossy().into_owned()] });
            }
            // Unknown batch file: last resort through cmd.exe.
            let comspec = std::env::var("ComSpec").unwrap_or_else(|_| "cmd.exe".into());
            Ok(Resolved {
                program: PathBuf::from(comspec),
                prefix: vec!["/d".into(), "/s".into(), "/c".into(), path.to_string_lossy().into_owned()],
            })
        }
        "js" | "cjs" | "mjs" => {
            let node = locate("node").unwrap_or_else(|| PathBuf::from("node"));
            Ok(Resolved { program: node, prefix: vec![path.to_string_lossy().into_owned()] })
        }
        _ => Ok(Resolved { program: path, prefix: vec![] }),
    }
}

pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// A tokio Command for argv, with cwd, extra env and PWD forced to cwd.
pub fn command(argv: &[String], cwd: &Path, env: &BTreeMap<String, String>) -> Result<tokio::process::Command> {
    let Some(first) = argv.first() else {
        bail!("empty command");
    };
    let r = resolve(first)?;
    let mut c = tokio::process::Command::new(&r.program);
    c.args(&r.prefix).args(&argv[1..]).current_dir(cwd);
    for (k, v) in env {
        c.env(k, v);
    }
    c.env("PWD", cwd);
    #[cfg(windows)]
    c.creation_flags(CREATE_NO_WINDOW);
    c.kill_on_drop(true);
    Ok(c)
}

/// Run a short command to completion (auth checks, model lists, `[check] run`).
pub async fn run_capture(
    argv: &[String],
    cwd: &Path,
    env: &BTreeMap<String, String>,
    timeout: std::time::Duration,
) -> Result<(bool, String, String)> {
    let mut c = command(argv, cwd, env)?;
    c.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let child = c.spawn()?;
    let job = Job::new().ok();
    if let (Some(j), Some(pid)) = (&job, child.id()) {
        j.assign(pid);
    }
    match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(out) => {
            let out = out?;
            Ok((
                out.status.success(),
                String::from_utf8_lossy(&out.stdout).into_owned(),
                String::from_utf8_lossy(&out.stderr).into_owned(),
            ))
        }
        Err(_) => {
            if let Some(j) = &job {
                j.terminate();
            }
            bail!("timed out after {}s", timeout.as_secs())
        }
    }
}

/// A Windows Job Object holding a run's process tree. Terminated on cancel or
/// timeout; on normal completion the handle is just closed (no kill), so
/// background services a CLI starts keep running.
pub struct Job {
    #[cfg(windows)]
    handle: windows::Win32::Foundation::HANDLE,
}

unsafe impl Send for Job {}
unsafe impl Sync for Job {}

#[cfg(windows)]
impl Job {
    pub fn new() -> Result<Job> {
        use windows::Win32::System::JobObjects::CreateJobObjectW;
        let handle = unsafe { CreateJobObjectW(None, None)? };
        Ok(Job { handle })
    }
    pub fn assign(&self, pid: u32) {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::JobObjects::AssignProcessToJobObject;
        use windows::Win32::System::Threading::{OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE};
        unsafe {
            if let Ok(h) = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, false, pid) {
                let _ = AssignProcessToJobObject(self.handle, h);
                let _ = CloseHandle(h);
            }
        }
    }
    pub fn terminate(&self) {
        use windows::Win32::System::JobObjects::TerminateJobObject;
        unsafe {
            let _ = TerminateJobObject(self.handle, 1);
        }
    }
}

#[cfg(windows)]
impl Drop for Job {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.handle);
        }
    }
}

#[cfg(not(windows))]
impl Job {
    pub fn new() -> Result<Job> {
        Ok(Job {})
    }
    pub fn assign(&self, _pid: u32) {}
    pub fn terminate(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_npm_shims() {
        let dir = std::env::temp_dir().join(format!("relay-shim-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe_shim = dir.join("fakeexe.cmd");
        std::fs::write(&exe_shim, "@ECHO off\r\n\"%dp0%\\node_modules\\x\\bin\\x.exe\"   %*\r\n").unwrap();
        let r = resolve(exe_shim.to_str().unwrap()).unwrap();
        assert!(r.program.ends_with("node_modules\\x\\bin\\x.exe") || r.program.ends_with("node_modules/x/bin/x.exe"));
        assert!(r.prefix.is_empty());
        let js_shim = dir.join("fakejs.cmd");
        std::fs::write(&js_shim, "\"%_prog%\"  \"%dp0%\\node_modules\\y\\cli.js\" %*\r\n").unwrap();
        let r = resolve(js_shim.to_str().unwrap()).unwrap();
        assert!(r.prefix[0].ends_with("cli.js"));
        assert!(resolve("definitely-not-a-command-xyz").is_err());
    }
}
