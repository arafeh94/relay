//! Agent host: tasks run under a small detached `relay agent-host <dir>`
//! process that owns the CLI and its pipes and talks to Relay through files,
//! so a task keeps running when the Relay service restarts and Relay picks it
//! up again afterwards.
//!
//! Files in `<dir>`: spec.json (what to run), run.json (Relay's notes),
//! host.pid, child.pid, stdout.log, stderr.log, steer.jsonl (Relay -> CLI),
//! close-stdin and cancel (flags from Relay), exit.json (written last).

use crate::fieldpath;
use crate::provider::{PromptMode, Provider};
use crate::run::{FailKind, Launch, LogSink, Outcome, Parser, RunControl, RunRequest, user_message};
use crate::template::Vars;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Serialize, Deserialize)]
pub struct HostSpec {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: String,
    /// none | text | jsonl
    pub stdin_mode: String,
    pub first_input: Option<String>,
    /// `[output] done` specs: stdin is closed when one matches.
    pub done: Vec<String>,
}

/// Relay's own notes about a hosted run, enough to reattach after a restart.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct RunMeta {
    pub provider: String,
    pub model: Option<String>,
    pub timeout_s: u64,
    pub structured_spec: Option<String>,
    pub started_ms: u64,
    pub cwd: String,
    #[serde(default)]
    pub extra: Value,
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn touch(p: &Path) {
    let _ = std::fs::write(p, b"");
}

fn append(p: &Path, bytes: &[u8]) {
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
        let _ = f.write_all(bytes);
        let _ = f.flush();
    }
}

// ---------- process helpers ----------

#[cfg(windows)]
pub fn pid_alive(pid: u32) -> bool {
    use windows::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return false };
        let mut code = 0u32;
        let ok = GetExitCodeProcess(h, &mut code).is_ok() && code == STILL_ACTIVE.0 as u32;
        let _ = CloseHandle(h);
        ok
    }
}

#[cfg(windows)]
pub fn kill_pid(pid: u32) {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
    unsafe {
        if let Ok(h) = OpenProcess(PROCESS_TERMINATE, false, pid) {
            let _ = TerminateProcess(h, 1);
            let _ = CloseHandle(h);
        }
    }
}

#[cfg(not(windows))]
pub fn pid_alive(_pid: u32) -> bool {
    false
}
#[cfg(not(windows))]
pub fn kill_pid(_pid: u32) {}

fn read_pid(p: &Path) -> Option<u32> {
    std::fs::read_to_string(p).ok()?.trim().parse().ok()
}

/// The relay.exe that can run `agent-host` (RELAY_EXE overrides, for tests).
pub fn relay_exe() -> PathBuf {
    if let Ok(e) = std::env::var("RELAY_EXE") {
        if !e.is_empty() {
            return PathBuf::from(e);
        }
    }
    let cur = std::env::current_exe().unwrap_or_default();
    if cur.file_stem().and_then(|s| s.to_str()) == Some("relay") {
        return cur;
    }
    let sib = cur.with_file_name("relay.exe");
    if sib.exists() {
        return sib;
    }
    crate::paths::Paths::from_env().root.join("bin").join("relay.exe")
}

// ---------- the host process ----------

/// `relay agent-host <dir>`: run the CLI described in spec.json to completion.
pub fn host_main(dir: &Path) -> Result<()> {
    let spec: HostSpec = serde_json::from_str(&std::fs::read_to_string(dir.join("spec.json")).context("spec.json")?)?;
    std::fs::write(dir.join("host.pid"), std::process::id().to_string())?;
    let write_exit = |code: Option<i32>, error: Option<String>| {
        let v = json!({"code": code, "success": code == Some(0) && error.is_none(), "error": error, "at_ms": now_ms()});
        let tmp = dir.join("exit.json.tmp");
        let _ = std::fs::write(&tmp, v.to_string());
        let _ = std::fs::rename(&tmp, dir.join("exit.json"));
    };
    let mut cmd = std::process::Command::new(&spec.program);
    cmd.args(&spec.args)
        .current_dir(&spec.cwd)
        .stdin(if spec.first_input.is_some() { std::process::Stdio::piped() } else { std::process::Stdio::null() })
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(crate::spawn::CREATE_NO_WINDOW);
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            write_exit(None, Some(format!("can't start {}: {e}", spec.program)));
            return Ok(());
        }
    };
    let job = crate::spawn::Job::new().ok();
    if let Some(j) = &job {
        j.assign(child.id());
    }
    std::fs::write(dir.join("child.pid"), child.id().to_string())?;
    let close = Arc::new(AtomicBool::new(false));

    let mut out = child.stdout.take().unwrap();
    let out_path = dir.join("stdout.log");
    let done_specs = fieldpath::specs(&spec.done);
    let close2 = close.clone();
    let t_out = std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        let mut line = Vec::new();
        loop {
            let n = match out.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            append(&out_path, &buf[..n]);
            if done_specs.is_empty() {
                continue;
            }
            line.extend_from_slice(&buf[..n]);
            while let Some(i) = line.iter().position(|b| *b == b'\n') {
                let l: Vec<u8> = line.drain(..=i).collect();
                if let Ok(v) = serde_json::from_slice::<Value>(&l) {
                    if fieldpath::any_match(&done_specs, &v) {
                        close2.store(true, Ordering::SeqCst);
                    }
                }
            }
        }
    });
    let mut err = child.stderr.take().unwrap();
    let err_path = dir.join("stderr.log");
    let t_err = std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        loop {
            match err.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => append(&err_path, &buf[..n]),
            }
        }
    });
    if let Some(mut stdin) = child.stdin.take() {
        let first = spec.first_input.clone().unwrap_or_default();
        let jsonl = spec.stdin_mode == "jsonl";
        let dir2 = dir.to_path_buf();
        let close3 = close.clone();
        std::thread::spawn(move || {
            if stdin.write_all(first.as_bytes()).is_err() {
                return;
            }
            let _ = stdin.flush();
            if !jsonl {
                return;
            }
            let steer = dir2.join("steer.jsonl");
            // Lines for the CLI itself, as they are (stopping one of its own agents).
            let raw = dir2.join("lines.jsonl");
            let mut raw_at = 0u64;
            let mut offset = 0u64;
            // How many the CLI was given: Relay keeps the rest for the next turn.
            let mut read = 0usize;
            let _ = std::fs::write(dir2.join("steer.read"), "0");
            loop {
                std::thread::sleep(Duration::from_millis(100));
                let more = read_from(&raw, &mut raw_at);
                if !more.is_empty() {
                    if stdin.write_all(&more).is_err() {
                        return;
                    }
                    let _ = stdin.flush();
                }
                if let Ok(mut f) = std::fs::File::open(&steer) {
                    let _ = f.seek(SeekFrom::Start(offset));
                    let mut s = String::new();
                    let _ = f.read_to_string(&mut s);
                    let complete = s.rfind('\n').map(|i| i + 1).unwrap_or(0);
                    for l in s[..complete].lines() {
                        if let Ok(text) = serde_json::from_str::<String>(l) {
                            if stdin.write_all(user_message(&text, &[]).as_bytes()).is_err() {
                                return;
                            }
                            let _ = stdin.flush();
                        }
                    }
                    offset += complete as u64;
                    if complete > 0 {
                        read += s[..complete].lines().count();
                        let _ = std::fs::write(dir2.join("steer.read"), read.to_string());
                    }
                }
                if close3.load(Ordering::SeqCst) || dir2.join("close-stdin").exists() {
                    return; // dropping stdin closes it
                }
            }
        });
    }
    let status = loop {
        if dir.join("cancel").exists() {
            if let Some(j) = &job {
                j.terminate();
            }
            let _ = child.kill();
        }
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) => std::thread::sleep(Duration::from_millis(200)),
            Err(_) => break None,
        }
    };
    // Let the readers drain; a grandchild holding the pipe must not hang us.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = t_out.join();
        let _ = t_err.join();
        let _ = tx.send(());
    });
    let _ = rx.recv_timeout(Duration::from_secs(5));
    write_exit(status.and_then(|s| s.code()), None);
    Ok(())
}

// ---------- Relay's side ----------

fn spawn_host(dir: &Path, launch: &Launch, cwd: &Path) -> Result<u32> {
    let exe = relay_exe();
    let mut c = std::process::Command::new(&exe);
    c.arg("agent-host").arg(dir).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    for (k, v) in &launch.env {
        c.env(k, v);
    }
    c.env("PWD", cwd);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
        let base = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | crate::spawn::CREATE_NO_WINDOW;
        c.creation_flags(base | CREATE_BREAKAWAY_FROM_JOB);
        match c.spawn() {
            Ok(ch) => return Ok(ch.id()),
            Err(_) => {
                // Our job doesn't allow breakaway: start it inside the job.
                c.creation_flags(base);
            }
        }
    }
    let ch = c.spawn().with_context(|| format!("can't start the agent host ({})", exe.display()))?;
    Ok(ch.id())
}

pub async fn run_hosted(req: &RunRequest, launch: Launch, mut ctl: RunControl, dir: &Path) -> Outcome {
    let _ = std::fs::remove_dir_all(dir);
    if let Err(e) = std::fs::create_dir_all(dir) {
        return Outcome::fail(FailKind::Config, format!("can't create {}: {e}", dir.display()));
    }
    let r = match crate::spawn::resolve(&launch.argv[0]) {
        Ok(r) => r,
        Err(e) => return Outcome::fail(FailKind::Unreachable, format!("{e:#}")),
    };
    let mut args = r.prefix.clone();
    args.extend(launch.argv[1..].iter().cloned());
    let spec = HostSpec {
        program: r.program.to_string_lossy().into_owned(),
        args,
        cwd: req.cwd.to_string_lossy().into_owned(),
        stdin_mode: match launch.stdin_mode {
            PromptMode::StdinJsonl => "jsonl",
            PromptMode::Stdin => "text",
            _ => "none",
        }
        .into(),
        first_input: launch.first_input.clone(),
        done: req.provider.output.done.0.clone(),
    };
    let meta = RunMeta {
        provider: req.provider.name.clone(),
        model: req.model.clone(),
        timeout_s: req.timeout.as_secs(),
        structured_spec: req.structured_spec.clone(),
        started_ms: now_ms(),
        cwd: req.cwd.to_string_lossy().into_owned(),
        extra: req.meta.clone(),
    };
    let write = std::fs::write(dir.join("spec.json"), serde_json::to_string(&spec).unwrap_or_default())
        .and_then(|_| std::fs::write(dir.join("run.json"), serde_json::to_string(&meta).unwrap_or_default()));
    if let Err(e) = write {
        return Outcome::fail(FailKind::Config, format!("can't write the run files: {e}"));
    }
    if let Err(e) = spawn_host(dir, &launch, &req.cwd) {
        return Outcome::fail(FailKind::Config, format!("{e:#}"));
    }
    // Report the agent's pid once the host has started it.
    for _ in 0..100 {
        if let Some(pid) = read_pid(&dir.join("child.pid")) {
            if let Some(cb) = ctl.on_pid.take() {
                cb(pid);
            }
            break;
        }
        if dir.join("exit.json").exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    collect(dir, &launch.p, &launch.vars, &meta, ctl, (0, 0)).await
}

/// Rebuild what a hosted run needs from its run.json (after a Relay restart).
pub fn load_meta(dir: &Path) -> Option<RunMeta> {
    serde_json::from_str(&std::fs::read_to_string(dir.join("run.json")).ok()?).ok()
}

/// How much of a hosted run's output (stdout, stderr) Relay has passed on.
pub fn seen(dir: &Path) -> (u64, u64) {
    let len = |f: &str| std::fs::metadata(dir.join(f)).map(|m| m.len()).unwrap_or(0);
    let kept = std::fs::read_to_string(dir.join("seen")).ok().and_then(|s| {
        let (a, b) = s.split_once(' ')?;
        Some((a.parse().ok()?, b.parse().ok()?))
    });
    // A run from before that was kept: all that is there.
    kept.unwrap_or_else(|| (len("stdout.log"), len("stderr.log")))
}

/// Is a hosted run still going (or finished but not yet collected)?
pub fn resumable(dir: &Path) -> bool {
    if !dir.join("run.json").exists() {
        return false;
    }
    dir.join("exit.json").exists() || read_pid(&dir.join("host.pid")).is_some_and(pid_alive)
}

fn read_from(path: &Path, offset: &mut u64) -> Vec<u8> {
    let Ok(mut f) = std::fs::File::open(path) else { return vec![] };
    if f.seek(SeekFrom::Start(*offset)).is_err() {
        return vec![];
    }
    let mut buf = Vec::new();
    let _ = f.read_to_end(&mut buf);
    *offset += buf.len() as u64;
    buf
}

/// Follow a hosted run's files until it exits, then build the outcome.
/// Output before `replay_until` bytes is parsed again but not logged again.
pub async fn collect(dir: &Path, p: &Arc<Provider>, vars: &Vars, meta: &RunMeta, mut ctl: RunControl, replay: (u64, u64)) -> Outcome {
    let started = Instant::now() - Duration::from_millis(now_ms().saturating_sub(meta.started_ms));
    let started_wall = UNIX_EPOCH + Duration::from_millis(meta.started_ms) - Duration::from_secs(2);
    let timeout = Duration::from_secs(meta.timeout_s);
    let mut parser = Parser::new(p, meta.structured_spec.as_deref());
    let (mut out_off, mut err_off) = (0u64, 0u64);
    let mut pending = Vec::<u8>::new();
    let mut line_end = 0u64; // file position after the last whole stdout line
    let mut stderr_acc = String::new();
    let mut end: Option<FailKind> = None;
    let mut cancel_at: Option<Instant> = None;
    let mut last_out = Instant::now(); // reattached: the limit counts again from here
    let mut hard_cap = false;
    let mut last_alive_check = Instant::now();
    let log: Option<LogSink> = ctl.log.clone();
    let mut steer = ctl.steer.take();
    let mut lines = ctl.lines.as_ref().map(|l| l.subscribe());
    parser.can_stop_agents(lines.is_some() && p.prompt == PromptMode::StdinJsonl);
    let host_pid = read_pid(&dir.join("host.pid"));
    let exit: Option<Value> = loop {
        let exited = dir.join("exit.json").exists();
        // stdout
        let bytes = read_from(&dir.join("stdout.log"), &mut out_off);
        if !bytes.is_empty() {
            last_out = Instant::now();
            pending.extend_from_slice(&bytes);
            let kept = line_end;
            while let Some(i) = pending.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = pending.drain(..=i).collect();
                line_end += line.len() as u64;
                let text = String::from_utf8_lossy(&line).into_owned();
                let replaying = line_end <= replay.0;
                let lg = if replaying { None } else { log.as_ref() };
                let on_s = if replaying { None } else { ctl.on_session.as_ref() };
                if parser.feed(&text, lg, on_s) {
                    touch(&dir.join("close-stdin"));
                }
            }
            if line_end > kept.max(replay.0) {
                let _ = std::fs::write(dir.join("seen"), format!("{line_end} {err_off}"));
            }
        }
        // stderr
        let start_err = err_off;
        let eb = read_from(&dir.join("stderr.log"), &mut err_off);
        if !eb.is_empty() {
            // Only the part written after the reattach is new to the log.
            let new_from = replay.1.saturating_sub(start_err).min(eb.len() as u64) as usize;
            if let Some(l) = &log {
                if new_from < eb.len() {
                    l("stderr", &String::from_utf8_lossy(&eb[new_from..]));
                }
            }
            let s = String::from_utf8_lossy(&eb).into_owned();
            stderr_acc.push_str(&s);
            if stderr_acc.len() > 64 * 1024 {
                let cut = stderr_acc.len() - 32 * 1024;
                let mut i = cut;
                while !stderr_acc.is_char_boundary(i) {
                    i += 1;
                }
                stderr_acc.drain(..i);
            }
        }
        if exited && bytes.is_empty() && eb.is_empty() {
            if !pending.is_empty() {
                let text = String::from_utf8_lossy(&pending).into_owned();
                pending.clear();
                parser.feed(&text, log.as_ref(), ctl.on_session.as_ref());
            }
            break std::fs::read_to_string(dir.join("exit.json")).ok().and_then(|s| serde_json::from_str(&s).ok());
        }
        if let Some(rx) = lines.as_mut() {
            while let Ok(l) = rx.try_recv() {
                append(&dir.join("lines.jsonl"), l.as_bytes());
            }
        }
        // steering
        if let Some(rx) = steer.as_mut() {
            while let Ok(m) = rx.try_recv() {
                append(&dir.join("steer.jsonl"), format!("{}\n", Value::String(m)).as_bytes());
            }
        }
        // cancel / timeout
        if end.is_none() {
            let extra = ctl.extend.as_ref().map(|r| *r.borrow()).unwrap_or_default();
            if ctl.cancel.is_cancelled() {
                end = Some(FailKind::Cancelled);
            } else if let Err(cap) = crate::run::time_left(started.elapsed(), last_out.elapsed(), timeout, extra) {
                hard_cap = cap;
                end = Some(FailKind::Timeout);
            }
            if end.is_some() {
                touch(&dir.join("cancel"));
                cancel_at = Some(Instant::now());
            }
        }
        if let Some(t) = cancel_at {
            if t.elapsed() > Duration::from_secs(10) {
                for f in ["child.pid", "host.pid"] {
                    if let Some(pid) = read_pid(&dir.join(f)) {
                        kill_pid(pid);
                    }
                }
                break None;
            }
        }
        if last_alive_check.elapsed() > Duration::from_secs(1) {
            last_alive_check = Instant::now();
            if let Some(pid) = host_pid {
                if !pid_alive(pid) && !dir.join("exit.json").exists() {
                    // One more look: the host may have written exit.json just now.
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    if !dir.join("exit.json").exists() {
                        if end.is_none() {
                            end = Some(FailKind::Error);
                        }
                        break None;
                    }
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    if let Some(e) = exit.as_ref().and_then(|x| x.get("error")).and_then(|e| e.as_str()) {
        return Outcome::fail(FailKind::Unreachable, e.to_string());
    }
    let code = exit.as_ref().and_then(|x| x.get("code")).and_then(|c| c.as_i64()).map(|c| c as i32);
    let out = parser.finish(p, vars, timeout, end, code == Some(0), code, &stderr_acc, started.elapsed().as_millis() as u64, started_wall);
    if hard_cap { crate::run::capped(out, timeout) } else { out }
}
