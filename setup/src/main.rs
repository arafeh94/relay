//! RelaySetup.exe: installs or updates Relay, and removes it.
//!
//!   RelaySetup.exe                        a window that installs or updates (window.rs)
//!   RelaySetup.exe /uninstall             the same, to remove the programs; settings, keys and tasks stay
//!   RelaySetup.exe [/uninstall] /silent   without the window
//!   RelaySetup.exe [/uninstall] /headless without the window, for another program: it says on stdout how far it is
//!   RelaySetup.exe /finish                setup's own second step: starts the new version once Relay has nothing to do
//!
//! The work is done by `relay install`, as with install.ps1. Setup adds what an app of Windows has besides: an entry in the
//! Start menu and in the list of installed apps. And it never ends a running task: the new files go in place at once, the
//! service changes over when it is idle.
#![windows_subsystem = "windows"]

mod place;
mod test_place;
mod win;
mod window;

use anyhow::{Context, Result, bail};
use std::cell::Cell;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use win::Held;

const VERSION: &str = env!("RELAY_VERSION");
const NO_WINDOW: u32 = 0x0800_0000;
/// The end of RelaySetup.exe: <gzip> <its length, 8 bytes> <this>.
const MARK: &[u8; 16] = b"RELAY-PROGRAMS-1";

struct Setup {
    root: PathBuf,
    bin: PathBuf,
    app: PathBuf,
    port: u16,
    /// For another program that installs Relay: no window, not even a question, and what happens goes to stdout.
    headless: bool,
    /// For the window: told how far it is, and can say stop until something is changed.
    on_step: Option<Box<dyn Fn(u32) + Send>>,
    stop: Arc<AtomicBool>,
    autostart: bool,
    /// The person has already said yes to stopping what runs.
    sure: bool,
    /// The new version waits for work that runs.
    later: Cell<bool>,
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).map(|a| a.trim_start_matches(['/', '-']).to_lowercase()).collect();
    let has = |a: &str| args.iter().any(|x| x == a);
    win::keep_pipes();
    let s = Setup::new(has("headless"));
    let quiet = has("silent") || s.headless;
    if !quiet && !has("finish") {
        std::process::exit(match window::open(has("uninstall") || !has_programs()) {
            Ok(code) => code,
            Err(e) => {
                s.log(&format!("stopped: no window: {e}"));
                place::say(&format!("Relay's setup could not open its window.\n\n{e}"), true);
                1
            }
        });
    }
    let r = if has("finish") {
        s.finish()
    } else if has("uninstall") {
        s.uninstall().map(|_| s.tell("done removed"))
    } else {
        s.install().map(|_| s.tell(&format!("done {VERSION}")))
    };
    if let Err(e) = r {
        s.log(&format!("stopped: {e:#}"));
        s.tell(&format!("failed {e:#}"));
        std::process::exit(1);
    }
}

impl Setup {
    fn new(headless: bool) -> Setup {
        let root = place::root();
        // As src/shim.rs reads it.
        let port = std::fs::read_to_string(root.join("relay.toml")).unwrap_or_default();
        let port = port.lines().find_map(|l| l.trim().strip_prefix("port")?.trim_start().strip_prefix('=')?.split('#').next()?.trim().parse().ok()).unwrap_or(4791);
        Setup { bin: root.join("bin"), app: root.join("app"), root, port, headless, on_step: None, stop: Arc::default(), autostart: true, sure: false, later: Cell::new(false) }
    }

    /// One line for the program that started a headless setup: "step <percent> <what>", then "done <version>" or "failed <why>".
    fn tell(&self, line: &str) {
        if let (Some(f), Some(p)) = (&self.on_step, line.strip_prefix("step ").and_then(|l| l.split(' ').next()?.parse().ok())) {
            f(p);
        }
        if self.headless {
            let mut out = std::io::stdout();
            // It may have stopped listening, which is no reason to stop here.
            let _ = writeln!(out, "{}", line.split_whitespace().collect::<Vec<_>>().join(" ")).and_then(|_| out.flush());
        }
    }

    fn log(&self, line: &str) {
        let at = self.root.join("logs");
        let _ = std::fs::create_dir_all(&at);
        if let Ok(mut f) = std::fs::OpenOptions::new().append(true).create(true).open(at.join("setup.log")) {
            let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
            let _ = writeln!(f, "{} {VERSION} [{}] {line}", utc(secs), std::process::id());
        }
    }

    /// One of Relay's programs without a window, in the environment of the desktop. Its output goes to `out`.
    fn command(&self, exe: &Path, out: Option<std::fs::File>) -> Result<Command> {
        let mut c = Command::new(exe);
        c.env_clear().envs(win::desktop_env()?).creation_flags(NO_WINDOW).stdin(Stdio::null());
        if let Ok(h) = std::env::var("RELAY_HOME") {
            c.env("RELAY_HOME", h);
        }
        test_place::env(&mut c);
        match out {
            Some(f) => c.stdout(f.try_clone()?).stderr(f),
            None => c.stdout(Stdio::null()).stderr(Stdio::null()),
        };
        Ok(c)
    }

    /// Runs it to its end and returns what it said.
    fn run(&self, exe: &Path, args: &[&str], input: Option<&str>, limit: Duration) -> Result<(ExitStatus, String)> {
        // A file and not a pipe: a service that it starts would keep a pipe open.
        let said = std::env::temp_dir().join(format!("relay-setup-{}-{}.txt", std::process::id(), args.first().unwrap_or(&"")));
        let r = (|| {
            let mut c = self.command(exe, Some(std::fs::File::create(&said)?))?;
            c.args(args);
            if input.is_some() {
                c.stdin(Stdio::piped());
            }
            let mut p = c.spawn().with_context(|| format!("{} could not be started", exe.display()))?;
            if let (Some(text), Some(mut i)) = (input, p.stdin.take()) {
                i.write_all(text.as_bytes())?;
            }
            let Some(code) = wait(&mut p, limit)? else {
                let _ = p.kill();
                bail!("`relay {}` took longer than {} seconds", args.join(" "), limit.as_secs());
            };
            Ok(code)
        })();
        let text = String::from_utf8_lossy(&std::fs::read(&said).unwrap_or_default()).into_owned();
        let _ = std::fs::remove_file(&said);
        Ok((r?, text))
    }

    /// Is Relay's old Node.js runtime what is installed? As install.ps1 tells it.
    fn node(&self) -> bool {
        match std::fs::read_to_string(self.bin.join("relay.cmd")) {
            Ok(t) => t.contains("relay.js"),
            Err(_) => !self.bin.join("relay.exe").exists() && self.root.join("node").join("dist").join("relay.js").exists(),
        }
    }

    // ---------- install ----------

    fn install(&self) -> Result<()> {
        let Some(_alone) = win::alone(&self.root) else { bail!("Relay is already being installed.") };
        let work = std::env::temp_dir().join(format!("relay-setup-{}", std::process::id()));
        std::fs::create_dir_all(&work)?;
        let r = self.install_from(&work);
        let _ = std::fs::remove_dir_all(&work);
        r
    }

    fn install_from(&self, work: &Path) -> Result<()> {
        // ---- Up to here, nothing on this PC is changed ----
        self.tell("step 5 Unpacking");
        unpack(work)?;
        self.tell("step 25 Checking");
        let new = work.join("relay.exe");
        let (code, said) = self.run(&new, &["--version"], None, Duration::from_secs(60)).context("Windows did not let the new version start. Nothing was changed")?;
        if !code.success() || !said.contains(&format!("relay {VERSION}")) {
            bail!("The new version did not start (it said \"{}\"). Nothing was changed.", said.trim());
        }
        let node = self.node();
        if let Some(pid) = win::listener(self.port) {
            let who = win::programs().into_iter().find(|p| p.pid == pid);
            if !who.as_ref().is_some_and(|p| self.ours(p, node)) {
                let who = who.map(|p| p.image.display().to_string()).unwrap_or_else(|| "a program of another user".into());
                bail!("Port {} is used by {who}. Close it, then try again. Nothing was changed.", self.port);
            }
        }
        let had = win::file_version(&self.bin.join("relay.exe"));
        let newer = !node && had > win::file_version(&new);
        if self.stop.load(Ordering::Relaxed) {
            bail!("Cancelled");
        }
        // ---- From here on, it is ----
        self.log(&format!("installing over {}", if node { "the Node.js runtime".into() } else { had.map(|v| format!("{}.{}.{}", v.0, v.1, v.2)).unwrap_or("nothing".into()) }));
        // An earlier setup that still waits for an idle moment: this one does that now.
        win::stop(win::programs().into_iter().filter(|p| p.within(&self.app) && p.named("relaysetup.exe")));
        if newer {
            // It came from GitHub. The store only has to know that Relay is there.
            self.log("Relay itself is newer already and stays");
        } else {
            self.tell("step 45 Installing");
            self.programs(work, &new, node, had.is_some())?;
        }
        self.tell("step 80 Adding it to the Start menu");
        self.app_files(work, newer.then_some(had).flatten()).context("Relay was installed, but not its entry in the Start menu")?;
        if newer {
            return Ok(());
        }

        self.tell("step 90 Starting Relay");
        let mut c = self.command(&self.app.join("RelaySetup.exe"), None)?;
        let mut p = c.arg("/finish").current_dir(&self.root).creation_flags(NO_WINDOW | 0x200 /* a group of its own */).spawn()?;
        if wait(&mut p, Duration::from_secs(20))?.is_none() {
            self.log("Relay is busy: the new version starts when it is done");
            self.later.set(true);
        }
        Ok(())
    }

    /// `relay install`, with the old programs put back when it fails.
    fn programs(&self, work: &Path, new: &Path, node: bool, update: bool) -> Result<()> {
        const FILES: [&str; 3] = ["relay.exe", "relayw.exe", "relay.cmd"];
        let old = work.join("old");
        std::fs::create_dir_all(&old)?;
        for f in FILES {
            if self.bin.join(f).exists() {
                std::fs::copy(self.bin.join(f), old.join(f)).with_context(|| format!("copying the old {f}"))?;
            }
        }
        let run = test_place::hkcu(RUN);
        let login = windows_registry::CURRENT_USER.open(&run).and_then(|k| k.get_string("Relay")).ok();
        let mut args = vec!["install"];
        // Someone who installed Relay without these keeps it so.
        if (update && !node && login.is_none()) || !self.autostart {
            args.push("--no-autostart");
        }
        if test_place::ON || (update && !node && !in_claude()) {
            args.push("--no-claude");
        }
        let done = self.run(new, &args, None, Duration::from_secs(5 * 60)).and_then(|(code, said)| {
            self.log(&format!("relay {}\n{}", args.join(" "), said.trim()));
            let last = said.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").to_string();
            if !code.success() {
                bail!("{last}");
            }
            if win::file_version(&self.bin.join("relay.exe")) != win::file_version(new) {
                bail!("the new relay.exe is not in place");
            }
            Ok(())
        });
        let Err(e) = done else {
            if node {
                self.node_secrets();
            }
            return Ok(());
        };
        let mut back = Ok(());
        for f in FILES {
            let kept = old.join(f);
            let r = if kept.exists() { put(&kept, &self.bin.join(f)) } else { clear(&self.bin.join(f)) };
            back = back.and(r);
        }
        if let Ok(k) = windows_registry::CURRENT_USER.create(&run) {
            let _ = match &login {
                Some(v) => k.set_string("Relay", v),
                None => k.remove_value("Relay"),
            };
        }
        match back {
            Ok(()) => bail!("Relay was not installed: {e:#}. {}", if update || node { "The version you had is still there." } else { "" }),
            Err(b) => bail!("Relay was not installed: {e:#}. The version you had could not be put back: {b:#}"),
        }
    }

    /// The Node.js runtime kept its secrets in a file; the program reads them from Windows' Credential Manager.
    fn node_secrets(&self) {
        let Ok(text) = std::fs::read_to_string(self.root.join("secrets.json")) else { return };
        let Ok(serde_json::Value::Object(all)) = serde_json::from_str(&text) else { return };
        for (name, value) in &all {
            let Some(value) = value.as_str() else { continue };
            let ok = self.run(&self.bin.join("relay.exe"), &["secret", "set", name], Some(&format!("{value}\n")), Duration::from_secs(30)).is_ok_and(|r| r.0.success());
            self.log(&format!("secret {name}: {}", if ok { "moved" } else { "not moved, store it again with `relay secret set`" }));
        }
    }

    /// What makes it an app: the program that opens it, the Start menu, the list of installed apps. The program comes last,
    /// because My Apps reads the installed version from it.
    fn app_files(&self, work: &Path, newer: Option<(u16, u16, u16)>) -> Result<()> {
        std::fs::create_dir_all(&self.app)?;
        let me = work.join("RelaySetup.exe");
        std::fs::write(&me, own_program()?)?;
        let (setup, opens) = (self.app.join("RelaySetup.exe"), self.app.join("Relay.exe"));
        put(&me, &setup)?;
        let k = windows_registry::CURRENT_USER.create(test_place::hkcu(ENTRY))?;
        let version = newer.map(|v| format!("{}.{}.{}", v.0, v.1, v.2)).unwrap_or(VERSION.into());
        let remove = format!("\"{}\" /uninstall", setup.display());
        for (n, v) in [
            ("DisplayName", "Relay".to_string()),
            ("DisplayVersion", version),
            ("Publisher", "Mohamad Arafeh".into()),
            ("DisplayIcon", opens.display().to_string()),
            ("InstallLocation", self.app.display().to_string()),
            ("QuietUninstallString", format!("{remove} /silent")),
            ("UninstallString", remove),
        ] {
            k.set_string(n, v)?;
        }
        let size: u64 = [&self.bin, &self.app].iter().flat_map(|d| std::fs::read_dir(d).into_iter().flatten().flatten()).filter_map(|e| e.metadata().ok()).map(|m| m.len()).sum();
        k.set_u32("EstimatedSize", (size / 1024) as u32)?;
        k.set_u32("NoModify", 1)?;
        k.set_u32("NoRepair", 1)?;
        put(&work.join("opens.exe"), &opens)?;
        win::shortcut(&start_menu()?, &opens)?;
        Ok(())
    }

    // ---------- the change to the new version ----------

    fn ours(&self, p: &win::Program, node: bool) -> bool {
        p.within(&self.bin) || (node && p.named("node.exe"))
    }

    /// Waits until Relay has nothing to do, lets it end, and starts the new version the way signing in to Windows does. The
    /// old supervisor would start the new program too, but with the environment it got long ago.
    fn finish(&self) -> Result<()> {
        // Only what has the port can still be the old runtime here: relay.cmd is the new one already.
        let old_node = self.root.join("node").join("dist").join("relay.js").exists();
        for round in 0u32.. {
            let service = win::listener(self.port).and_then(|pid| win::programs().into_iter().find(|p| p.pid == pid));
            let Some(service) = service else {
                // Its supervisor may be about to bring it back, or someone else (install.ps1) is changing it.
                if round == 0 && !win::programs().iter().any(|p| p.within(&self.bin) && p.named("relayw.exe")) {
                    return self.start(None, old_node);
                }
                std::thread::sleep(Duration::from_secs(20));
                if win::listener(self.port).is_none() {
                    return self.start(None, old_node);
                }
                continue;
            };
            if !self.ours(&service, old_node) {
                bail!("port {} is used by {}", self.port, service.image.display());
            }
            let Some(old) = Held::open(service.pid) else { continue };
            let supervisor = win::programs().into_iter().find(|p| p.pid == service.parent && ((p.within(&self.bin) && p.named("relayw.exe")) || (old_node && p.named("node.exe"))));
            let supervisor = supervisor.and_then(|p| Held::open(p.pid));

            // It says no while a task or a question runs.
            let mut ask = self.command(&self.bin.join("relay.exe"), None)?.arg("restart").spawn()?;
            let until = Instant::now() + Duration::from_secs(60);
            let ends = loop {
                if old.ended(50) {
                    break true;
                }
                if let Some(code) = ask.try_wait()? {
                    if !code.success() || Instant::now() > until {
                        break false;
                    }
                }
                if Instant::now() > until + Duration::from_secs(60) {
                    break false;
                }
            };
            if ends {
                // Within the two seconds the supervisor waits before it starts the service again.
                let r = self.start(supervisor, old_node);
                // It would go on looking for a moment without a service, which was too short to see.
                let _ = ask.kill();
                return r;
            }
            std::thread::sleep(Duration::from_secs(if round < 10 { 2 } else { 10 }));
        }
        Ok(())
    }

    fn start(&self, supervisor: Option<Held>, old_node: bool) -> Result<()> {
        if let Some(s) = supervisor {
            s.stop();
        }
        win::stop(win::programs().into_iter().filter(|p| p.within(&self.bin) && p.named("relayw.exe")));
        self.command(&self.bin.join("relayw.exe"), None)?.current_dir(&self.root).creation_flags(NO_WINDOW | 0x200).spawn().context("starting Relay")?;
        for _ in 0..100 {
            if win::listener(self.port).is_some() {
                self.log("the new version runs");
                if old_node {
                    let _ = std::fs::remove_dir_all(self.root.join("node"));
                }
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        bail!("Relay was started but does not answer on port {}; see {}", self.port, self.root.join("logs").join("relay.log").display())
    }

    // ---------- uninstall ----------

    /// False: the person wanted to keep it after all.
    fn uninstall(&self) -> Result<bool> {
        let Some(_alone) = win::alone(&self.root) else { bail!("Relay is just being installed.") };
        let relay = self.bin.join("relay.exe");
        let busy = self.busy(&relay);
        if busy > 0 && self.headless {
            self.log("kept: it is working");
            self.tell("failed Relay is still working on a task");
            std::process::exit(2);
        }
        if busy > 0 && !self.sure && !test_place::yes().unwrap_or_else(|| win::ask_yes(&format!("Relay is still working on {}.\n\nUninstall it and stop that work?", if busy == 1 { "a task".into() } else { format!("{busy} tasks") }))) {
            self.log("kept: it is working");
            // My Apps says that it was not removed.
            std::process::exit(2);
        }
        self.log("uninstalling");
        self.tell("step 20 Stopping Relay");
        win::stop(win::programs().into_iter().filter(|p| p.within(&self.app)));
        if relay.exists() {
            let (code, said) = self.run(&relay, &["uninstall"], None, Duration::from_secs(120))?;
            self.log(said.trim());
            if !code.success() {
                bail!("Relay was not removed: {}", said.trim());
            }
        }
        self.tell("step 70 Removing its files");
        // Supervisors first, or they start the service again.
        win::stop(win::programs().into_iter().filter(|p| p.within(&self.bin) && p.named("relayw.exe")));
        win::stop(win::programs().into_iter().filter(|p| p.within(&self.bin)));
        for e in std::fs::read_dir(&self.bin).into_iter().flatten().flatten() {
            let n = e.file_name().to_string_lossy().to_lowercase();
            if n == "relay.cmd" || n.starts_with("relay.exe") || n.starts_with("relayw.exe") {
                patiently(|| std::fs::remove_file(e.path())).with_context(|| format!("{} is still in use", e.path().display()))?;
            }
        }
        let _ = std::fs::remove_dir(&self.bin);
        let _ = std::fs::remove_file(start_menu()?);
        // Windows keeps the folder that a program was started in.
        let _ = std::env::set_current_dir(std::env::temp_dir());
        // A running program can't be deleted, but it can be moved away. This one is small.
        let me = std::env::current_exe()?;
        if me.starts_with(&self.app) {
            let _ = std::fs::rename(&me, std::env::temp_dir().join(format!("relay-removed-{}.exe", std::process::id())));
        }
        let _ = windows_registry::CURRENT_USER.remove_tree(test_place::hkcu(ENTRY));
        patiently(|| std::fs::remove_dir_all(&self.app)).context("the app folder is still in use")?;
        self.log("removed; settings, keys and tasks stay");
        Ok(true)
    }

    /// The AI tools that Relay finds on this PC. A provider's file says nothing: it stays when the program is gone.
    fn found(&self) -> Option<Vec<String>> {
        let (code, said) = self.run(&self.bin.join("relay.exe"), &["providers", "--json"], None, Duration::from_secs(20)).ok()?;
        let v: serde_json::Value = serde_json::from_str(&said).ok().filter(|_| code.success())?;
        Some(v["providers"].as_array()?.iter().filter_map(|p| Some(p["name"].as_str()?.to_string())).collect())
    }

    fn starts_with_windows(&self) -> bool {
        windows_registry::CURRENT_USER.open(test_place::hkcu(RUN)).and_then(|k| k.get_string("Relay")).is_ok()
    }

    fn busy(&self, relay: &Path) -> usize {
        if win::listener(self.port).is_none() || !relay.exists() {
            return 0;
        }
        let Ok((_, said)) = self.run(relay, &["tasks", "--json"], None, Duration::from_secs(20)) else { return 0 };
        let v: serde_json::Value = serde_json::from_str(&said).unwrap_or_default();
        let all = v["tasks"].as_array().or(v.as_array()).cloned().unwrap_or_default();
        all.iter().filter(|t| matches!(t["state"].as_str(), Some("queued" | "running" | "needs_input"))).count()
    }
}

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const ENTRY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Relay";

fn start_menu() -> Result<PathBuf> {
    Ok(match test_place::start_menu() {
        Some(d) => d,
        None => win::start_menu()?,
    }
    .join("Relay.lnk"))
}

/// Does any Claude Code profile have Relay's skill? `relay install` puts it there, unless it was told not to.
fn in_claude() -> bool {
    let home = PathBuf::from(std::env::var("USERPROFILE").unwrap_or_default());
    let all = std::fs::read_dir(&home).into_iter().flatten().flatten().filter(|e| e.file_name().to_string_lossy().starts_with(".claude"));
    all.map(|e| e.path()).any(|d| d.join("skills").join("relay-provider").exists())
}

fn wait(p: &mut std::process::Child, limit: Duration) -> Result<Option<ExitStatus>> {
    let until = Instant::now() + limit;
    loop {
        if let Some(c) = p.try_wait()? {
            return Ok(Some(c));
        }
        if Instant::now() > until {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn patiently(f: impl Fn() -> std::io::Result<()>) -> std::io::Result<()> {
    for _ in 0..30 {
        match f() {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => std::thread::sleep(Duration::from_millis(100)),
            _ => return Ok(()),
        }
    }
    f()
}

/// Takes a file away. One that runs can't be deleted, but it can be renamed; `relay install` deletes what is left of those.
fn clear(f: &Path) -> Result<()> {
    if f.exists() && std::fs::remove_file(f).is_err() {
        let name = f.file_name().unwrap_or_default().to_string_lossy();
        let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
        std::fs::rename(f, f.with_file_name(format!("{name}.old-{n}"))).with_context(|| format!("{} is in use", f.display()))?;
    }
    Ok(())
}

/// Puts a file in place of one that may be running: first beside it, so that there is never half a file.
fn put(from: &Path, to: &Path) -> Result<()> {
    let dir = to.parent().unwrap();
    let name = to.file_name().unwrap().to_string_lossy().into_owned();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if e.file_name().to_string_lossy().starts_with(&format!("{name}.old-")) {
            let _ = std::fs::remove_file(e.path());
        }
    }
    let next = dir.join(format!("{name}.new"));
    std::fs::copy(from, &next).with_context(|| format!("writing {}", next.display()))?;
    clear(to)?;
    std::fs::rename(&next, to).with_context(|| format!("writing {}", to.display()))
}

// ---------- the programs inside RelaySetup.exe ----------

/// Where they begin and how long they are, or None in the copy that stays on the PC, which only removes Relay.
fn inside(f: &mut std::fs::File) -> Result<Option<(u64, u64)>> {
    let len = f.metadata()?.len();
    let mut end = [0u8; 24];
    f.seek(SeekFrom::Start(len.saturating_sub(24)))?;
    f.read_exact(&mut end)?;
    if &end[8..] != MARK {
        return Ok(None);
    }
    let n = u64::from_le_bytes(end[..8].try_into().unwrap());
    Ok(len.checked_sub(24 + n).map(|at| (at, n)))
}

/// False in the copy that stays on the PC, which can only remove.
fn has_programs() -> bool {
    std::env::current_exe().and_then(std::fs::File::open).is_ok_and(|mut f| inside(&mut f).is_ok_and(|p| p.is_some()))
}

/// Unpacks them. Gzip has a checksum, so a damaged download ends here.
fn unpack(to: &Path) -> Result<()> {
    let mut f = std::fs::File::open(std::env::current_exe()?)?;
    let (at, n) = inside(&mut f)?.context("This copy can only remove Relay. Install it from My Apps.")?;
    f.seek(SeekFrom::Start(at))?;
    let mut all = vec![];
    flate2::read::GzDecoder::new(f.take(n)).read_to_end(&mut all).context("The download is damaged. Nothing was changed")?;
    // For each program: <length of its name, 1 byte> <name> <length, 8 bytes> <the program>
    let mut rest = &all[..];
    while !rest.is_empty() {
        let k = rest[0] as usize;
        let name = std::str::from_utf8(&rest[1..1 + k])?;
        let size = u64::from_le_bytes(rest[1 + k..9 + k].try_into()?) as usize;
        std::fs::write(to.join(name), &rest[9 + k..9 + k + size])?;
        rest = &rest[9 + k + size..];
    }
    test_place::add_to(to);
    Ok(())
}

/// This program without them.
fn own_program() -> Result<Vec<u8>> {
    let mut f = std::fs::File::open(std::env::current_exe()?)?;
    let n = inside(&mut f)?.map(|x| x.0).unwrap_or(f.metadata()?.len());
    f.seek(SeekFrom::Start(0))?;
    let mut b = vec![];
    f.take(n).read_to_end(&mut b)?;
    Ok(b)
}

/// 2026-12-28T01:26:06Z (days to date: Howard Hinnant's civil_from_days)
fn utc(secs: u64) -> String {
    let (day, s) = ((secs / 86400) as i64 + 719_468, secs % 86400);
    let era = day / 146_097;
    let doe = day - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y}-{m:02}-{:02}T{:02}:{:02}:{:02}Z", doy - (153 * mp + 2) / 5 + 1, s / 3600, s / 60 % 60, s % 60)
}
