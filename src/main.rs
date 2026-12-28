use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use relay::paths::Paths;

#[derive(Parser)]
#[command(
    name = "relay",
    version = concat!(env!("CARGO_PKG_VERSION"), " (rust)"),
    about = "Relay: any LLM agent CLI on this PC through one MCP server",
    long_about = "Relay: any LLM agent CLI on this PC through one MCP server.\n\nRun `relay` alone for the chat screen: sessions in a sidebar, each in its own folder with its git state."
)]
struct Cli {
    /// Print the tool's JSON instead of text (client commands)
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

/// Who answers: a provider (and model), or a route; and the permission mode.
#[derive(clap::Args)]
struct TargetArgs {
    /// Provider (default: relay.toml's default route)
    #[arg(short, long)]
    provider: Option<String>,
    /// Model for the provider
    #[arg(short, long)]
    model: Option<String>,
    /// Named fallback chain from routes.toml
    #[arg(short, long, conflicts_with = "provider")]
    route: Option<String>,
    /// readonly | ask | auto | allow; for `ask` also answer (no tools at all)
    #[arg(long)]
    mode: Option<String>,
}

impl TargetArgs {
    fn target(self) -> relay::client::Target {
        relay::client::Target { provider: self.provider, model: self.model, route: self.route, mode: self.mode }
    }
}

fn here() -> String {
    std::env::current_dir().map(|d| d.display().to_string()).unwrap_or_else(|_| ".".into())
}

#[derive(Subcommand)]
enum Cmd {
    /// List providers: state, default model, routes
    Providers,
    /// Models of every provider, or of one
    Models {
        provider: Option<String>,
        /// Discover again instead of using the cached list
        #[arg(long)]
        refresh: bool,
    },
    /// The model that answers apps (the My Apps SDK): shows it and lets you pick another
    Apps {
        /// provider:model to change it to, without asking
        model: Option<String>,
    },
    /// One-shot question; the answer streams in (prompt from stdin if omitted)
    Ask {
        prompt: Vec<String>,
        #[command(flatten)]
        target: TargetArgs,
        /// Folder the agent works in (default: an empty scratch folder; --here for this one)
        #[arg(long)]
        cwd: Option<String>,
        /// Work in the current folder
        #[arg(long, conflicts_with = "cwd")]
        here: bool,
    },
    /// Start an agent task in the background (in this folder unless --cwd)
    Run {
        prompt: Vec<String>,
        #[command(flatten)]
        target: TargetArgs,
        #[arg(long)]
        cwd: Option<String>,
        /// Run in a new git worktree on branch relay/<id>
        #[arg(long)]
        isolate: bool,
        /// Show its output until it ends, then the answer
        #[arg(short, long)]
        follow: bool,
    },
    /// Recent tasks, newest first
    Tasks {
        /// queued | running | needs_input | done | failed | cancelled
        #[arg(long)]
        state: Option<String>,
        #[arg(long, default_value_t = 20)]
        limit: i64,
    },
    /// State of a task
    Status { task: String },
    /// Answer of a task
    Result {
        task: String,
        /// Wait up to this many seconds for it to finish
        #[arg(long)]
        wait: Option<u64>,
    },
    /// Output of a task
    Log {
        task: String,
        /// Keep printing until the task ends
        #[arg(short, long)]
        follow: bool,
    },
    /// Cancel a task (and its child tasks)
    Cancel { task: String },
    /// Send one more message in a task's session; the reply streams in
    Continue { task: String, prompt: Vec<String> },
    /// Past sessions of a provider, including ones started in a terminal
    Sessions {
        #[arg(short, long, default_value = "claude")]
        provider: String,
        /// Only sessions started in the current folder
        #[arg(long)]
        here: bool,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Continue an existing session (from `relay sessions`) with a new message
    Resume {
        session: String,
        prompt: Vec<String>,
        #[arg(short, long, default_value = "claude")]
        provider: String,
        /// Folder to run in (default: the session's own)
        #[arg(long)]
        cwd: Option<String>,
        #[arg(long)]
        mode: Option<String>,
    },
    /// The conversation of a task, or of a session with --provider
    Transcript {
        /// Task id, or session id with --provider
        id: String,
        #[arg(short, long)]
        provider: Option<String>,
        /// text | md | json
        #[arg(long, default_value = "text")]
        format: String,
    },
    /// For an agent Relay started, from its shell: message the other agents of its job
    Team {
        /// The agent's own file (Relay tells the agent)
        #[arg(long = "as", value_name = "FILE")]
        file: std::path::PathBuf,
        #[command(subcommand)]
        cmd: TeamCmd,
    },
    /// Run the service (what autostart runs)
    Serve,
    /// stdio MCP shim for clients that only spawn stdio servers
    Stdio,
    /// Autostart at login, data dir, starter providers, Claude Code entry + skill
    Install {
        /// Don't register autostart at login
        #[arg(long)]
        no_autostart: bool,
        /// Don't add Relay and the relay-provider skill to Claude Code
        #[arg(long)]
        no_claude: bool,
    },
    /// Remove autostart and the Claude Code entry (keeps data unless --purge)
    Uninstall {
        #[arg(long)]
        purge: bool,
    },
    /// Client keys
    Key {
        #[command(subcommand)]
        cmd: KeyCmd,
    },
    /// Secrets in Windows Credential Manager (for `cred:` env values)
    Secret {
        #[command(subcommand)]
        cmd: SecretCmd,
    },
    /// Restart the service. Refuses while tasks are running unless --wait or --force
    Restart {
        /// Wait until no task is active, then restart
        #[arg(long)]
        wait: bool,
        /// Restart now even though tasks are running (agent tasks keep running and are picked up again)
        #[arg(long)]
        force: bool,
    },
    /// Internal: run one agent detached from the service (used by tasks)
    #[command(hide = true)]
    AgentHost { dir: std::path::PathBuf },
    /// Check a provider step by step (same as the provider_test tool)
    Test { provider: String },
    /// Print the JSON snippet to add Relay to an MCP client (creates a key)
    McpConfig {
        /// Name for the new key
        #[arg(long, default_value = "mcp-client")]
        name: String,
    },
}

#[derive(Subcommand)]
enum TeamCmd {
    /// The agents, the to-do list and the last messages
    Status,
    /// Send a message to an agent's id, "lead" or "all"
    Message { to: String, text: Vec<String> },
    /// Read the unread messages
    Inbox {
        /// Wait up to this many seconds for one
        #[arg(long)]
        wait: Option<u64>,
    },
    /// Put an item on the to-do list
    Add {
        title: String,
        #[arg(long)]
        detail: Option<String>,
    },
    /// Take an item (the next open one without a number)
    Claim { n: Option<i64> },
    /// Set an item to done, open or blocked
    Update { n: i64, state: String, note: Vec<String> },
    /// Start another agent in this folder
    Run {
        #[arg(short, long)]
        provider: String,
        #[arg(short, long)]
        model: Option<String>,
        prompt: Vec<String>,
    },
    /// Wait for an agent's answer
    Result {
        task: String,
        #[arg(long, default_value_t = 300)]
        wait: u64,
    },
}

#[derive(Subcommand)]
enum KeyCmd {
    /// Create a client key (printed once)
    Add {
        name: String,
        /// It may only `ask` in mode "answer" (no tools, no files): for apps that pass on other people's text
        #[arg(long)]
        answer_only: bool,
    },
    /// List client keys
    List,
    /// Revoke a client key by name
    Remove { name: String },
}

#[derive(Subcommand)]
enum SecretCmd {
    /// Store a secret (value from --value or stdin)
    Set {
        target: String,
        #[arg(long)]
        value: Option<String>,
    },
}

fn init_logging(paths: &Paths) {
    let _ = std::fs::create_dir_all(paths.logs());
    let log = paths.logs().join("relay.log");
    if std::fs::metadata(&log).map(|m| m.len() > 10 * 1024 * 1024).unwrap_or(false) {
        let _ = std::fs::rename(&log, paths.logs().join("relay.log.1"));
    }
    let file = std::fs::OpenOptions::new().create(true).append(true).open(&log);
    let filter = tracing_subscriber::EnvFilter::try_from_env("RELAY_LOG").unwrap_or_else(|_| "relay=info".into());
    if let Ok(f) = file {
        tracing_subscriber::fmt().with_env_filter(filter).with_ansi(false).with_writer(std::sync::Mutex::new(f)).init();
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let paths = Paths::from_env();
    let json = cli.json;
    let Some(cmd) = cli.cmd else {
        if let Err(e) = relay::tui::run(&paths).await {
            eprintln!("relay: {e:#}");
            std::process::exit(1);
        }
        return Ok(());
    };
    if is_client(&cmd) {
        if let Err(e) = client_cmd(cmd, &paths, json).await {
            eprintln!("relay: {e:#}");
            std::process::exit(1);
        }
        return Ok(());
    }
    match cmd {
        Cmd::Serve => {
            relay::install::init_data(&paths)?;
            init_logging(&paths);
            let app = relay::app::App::open(paths.clone())?;
            let port = relay::shim::port(&paths);
            let (addr, handle) = match relay::server::start(app.clone(), port).await {
                Ok(x) => x,
                Err(e) => {
                    if relay::shim::healthy(&format!("http://127.0.0.1:{port}")).await {
                        eprintln!("Relay is already running on port {port}");
                        std::process::exit(3);
                    }
                    return Err(e);
                }
            };
            tracing::info!("relay {} (rust) listening on {addr}", env!("CARGO_PKG_VERSION"));
            relay::tasks::on_start(&app).await;
            let a2 = app.clone();
            tokio::spawn(async move {
                let _ = tokio::signal::ctrl_c().await;
                a2.shutdown.cancel();
            });
            handle.await?;
            if app.restart_requested.load(std::sync::atomic::Ordering::SeqCst) {
                tracing::info!("restart requested");
                std::process::exit(75);
            }
        }
        Cmd::Stdio => relay::shim::run(paths).await?,
        Cmd::Team { file, cmd } => {
            if let Err(e) = team_cmd(&file, cmd).await {
                eprintln!("relay: {e:#}");
                std::process::exit(1);
            }
        }
        Cmd::AgentHost { dir } => relay::host::host_main(&dir)?,
        Cmd::Restart { wait, force } => {
            let port = relay::shim::port(&paths);
            let base = format!("http://127.0.0.1:{port}");
            let key = std::fs::read_to_string(paths.stdio_key()).context("no stdio key (run: relay install)")?;
            let client = relay::portowner::client(&base);
            if !relay::shim::healthy(&base).await {
                println!("Relay isn't running; starting it");
            } else {
                loop {
                    let r = client
                        .post(format!("{base}/admin/restart{}", if force { "?force=1" } else { "" }))
                        .bearer_auth(key.trim())
                        .send()
                        .await
                        .map_err(|e| anyhow::anyhow!(relay::portowner::full(&e)))?;
                    let status = r.status();
                    let v: serde_json::Value = r.json().await.unwrap_or_default();
                    if status.is_success() {
                        let killed = v["killed_tasks"].as_array().map(|a| a.len()).unwrap_or(0);
                        println!("restarting{}", if killed > 0 { format!(" ({killed} active task(s): agent tasks keep running and are picked up again)") } else { String::new() });
                        break;
                    }
                    if status.as_u16() == 409 && wait {
                        println!("waiting for {} active task(s)...", v["active_tasks"].as_array().map(|a| a.len()).unwrap_or(0));
                        tokio::time::sleep(std::time::Duration::from_secs(10)).await;
                        continue;
                    }
                    if status.as_u16() == 409 {
                        println!("not restarting: still busy:");
                        for t in v["active_tasks"].as_array().into_iter().flatten() {
                            println!("  {}", t.as_str().unwrap_or(""));
                        }
                        println!("use --wait to restart when they finish, or --force to kill them");
                        std::process::exit(1);
                    }
                    anyhow::bail!("restart failed: HTTP {status}: {v}");
                }
                for _ in 0..50 {
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                    if !relay::shim::healthy(&base).await {
                        break;
                    }
                }
            }
            // relayw normally brings it back; start it ourselves if nothing does.
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
            let exe = paths.root.join("bin").join("relay.exe");
            let exe = if exe.exists() { exe } else { std::env::current_exe()? };
            relay::shim::ensure_service_with(&base, &exe).await?;
            println!("running on {base}/mcp");
        }
        Cmd::Install { no_autostart, no_claude } => {
            for line in relay::install::init_data(&paths)? {
                println!("{line}");
            }
            for line in relay::install::add_answer(&paths) {
                println!("{line}");
            }
            if let Some(line) = relay::apps::add_route(&paths) {
                println!("{line}");
            }
            let exe = relay::install::install_bins(&paths)?;
            println!("binaries: {} (command: {})", exe.parent().unwrap().display(), relay::install::relay_cmd_path(&paths).display());
            match relay::userpath::add(exe.parent().unwrap()) {
                Ok(m) => println!("{m}"),
                Err(e) => println!("PATH: skipped ({e:#})"),
            }
            if !no_autostart {
                println!("autostart: {}", relay::install::autostart_on(&exe)?);
            }
            let port = relay::shim::port(&paths);
            if !no_claude {
                match relay::install::add_to_claude(&paths, port) {
                    Ok(m) => println!("{m}"),
                    Err(e) => println!("Claude Code: skipped ({e:#})"),
                }
                match relay::install::install_skill() {
                    Ok(fs) => fs.iter().for_each(|f| println!("skill: {}", f.display())),
                    Err(e) => println!("skill: skipped ({e:#})"),
                }
            }
            relay::shim::ensure_service_with(&format!("http://127.0.0.1:{port}"), &exe).await?;
            println!("service: running on http://127.0.0.1:{port}/mcp");
            println!("stdio clients: \"{}\" stdio", exe.display());
        }
        Cmd::Uninstall { purge } => {
            relay::install::autostart_off()?;
            relay::install::remove_from_claude();
            relay::install::remove_relay_cmd(&paths);
            let on_path = relay::userpath::remove(&paths.root.join("bin")).unwrap_or(false);
            println!("removed autostart, bin\\relay.cmd{} and the Claude Code entry", if on_path { ", the PATH entry" } else { "" });
            if purge {
                std::fs::remove_dir_all(&paths.root).with_context(|| format!("removing {}", paths.root.display()))?;
                println!("deleted {}", paths.root.display());
            } else {
                println!("kept data in {}", paths.root.display());
            }
        }
        Cmd::Key { cmd } => {
            paths.ensure()?;
            let db = relay::db::Db::open(&paths.db())?;
            match cmd {
                KeyCmd::Add { name, answer_only } => {
                    let key = relay::install::new_key();
                    db.add_key(&name, &key, if answer_only { relay::server::ANSWER_KEY } else { "client" }, None)?;
                    println!("{key}");
                    eprintln!("(shown once; use it as: Authorization: Bearer <key>)");
                }
                KeyCmd::List => {
                    for (n, kind, created) in db.list_keys()? {
                        println!("{n}\t{created}{}", if kind == relay::server::ANSWER_KEY { "\tanswer only" } else { "" });
                    }
                }
                KeyCmd::Remove { name } => println!("revoked {}", db.revoke_client_key(&name)?),
            }
        }
        Cmd::Secret { cmd: SecretCmd::Set { target, value } } => {
            let v = match value {
                Some(v) => v,
                None => {
                    let mut s = String::new();
                    std::io::stdin().read_line(&mut s)?;
                    s.trim_end_matches(['\r', '\n']).to_string()
                }
            };
            relay::secrets::set(&target, &v)?;
            println!("stored {target}");
        }
        Cmd::Test { provider } => {
            relay::install::init_data(&paths)?;
            let app = relay::app::App::open(paths)?;
            let srv = relay::tools::RelayServer::new(app);
            let r = relay::testprov::run(&srv, &provider).await;
            println!("{}", serde_json::to_string_pretty(&r)?);
            if r["pass"] != true {
                std::process::exit(1);
            }
        }
        Cmd::McpConfig { name } => {
            paths.ensure()?;
            let db = relay::db::Db::open(&paths.db())?;
            let key = relay::install::new_key();
            db.add_key(&name, &key, "client", None)?;
            let port = relay::shim::port(&paths);
            println!("{}", serde_json::to_string_pretty(&relay::install::mcp_config_json(port, &key))?);
            let exe = std::env::current_exe()?;
            eprintln!("\nstdio clients can instead run: \"{}\" stdio", exe.display());
            eprintln!("Claude Code: claude mcp add-json relay '<the \"relay\" object above>' -s user");
        }
        _ => unreachable!("client commands are handled above"),
    }
    Ok(())
}

/// `relay team`: the team tools with the agent's own key.
async fn team_cmd(file: &std::path::Path, cmd: TeamCmd) -> Result<()> {
    use serde_json::json as j;
    let c = relay::client::Client::connect_as(file).await?;
    let (tool, args) = match cmd {
        TeamCmd::Status => ("team", j!({"messages": 20})),
        TeamCmd::Message { to, text } => ("message", j!({"to": to, "text": text.join(" ")})),
        TeamCmd::Inbox { wait } => ("inbox", j!({"wait_s": wait})),
        TeamCmd::Add { title, detail } => ("todo_add", j!({"items": [{"title": title, "detail": detail}]})),
        TeamCmd::Claim { n } => ("todo_claim", j!({"n": n})),
        TeamCmd::Update { n, state, note } => ("todo_update", j!({"n": n, "state": state, "note": if note.is_empty() { None } else { Some(note.join(" ")) }})),
        TeamCmd::Run { provider, model, prompt } => ("run_task", j!({"provider": provider, "model": model, "prompt": prompt.join(" "), "cwd": here(), "notify": false})),
        TeamCmd::Result { task, wait } => ("task_result", j!({"task_id": task, "wait_s": wait})),
    };
    match c.call(tool, args).await? {
        serde_json::Value::String(s) => println!("{s}"),
        v => println!("{}", serde_json::to_string_pretty(&v)?),
    }
    Ok(())
}

fn is_client(cmd: &Cmd) -> bool {
    matches!(
        cmd,
        Cmd::Providers
            | Cmd::Models { .. }
            | Cmd::Apps { .. }
            | Cmd::Ask { .. }
            | Cmd::Run { .. }
            | Cmd::Tasks { .. }
            | Cmd::Status { .. }
            | Cmd::Result { .. }
            | Cmd::Log { .. }
            | Cmd::Cancel { .. }
            | Cmd::Continue { .. }
            | Cmd::Sessions { .. }
            | Cmd::Resume { .. }
            | Cmd::Transcript { .. }
    )
}

/// The commands that talk to the running service.
async fn client_cmd(cmd: Cmd, paths: &Paths, json: bool) -> Result<()> {
    use relay::client::{self as cl, prompt_from};
    use serde_json::json as j;
    let c = cl::Client::connect(paths).await?;
    match cmd {
        Cmd::Providers => cl::print(&c.call("providers", j!({})).await?, json, cl::fmt_providers),
        Cmd::Models { provider, refresh } => {
            cl::print(&c.call("models", j!({"provider": provider, "refresh": if refresh { Some(true) } else { None }})).await?, json, cl::fmt_models)
        }
        Cmd::Apps { model } => relay::apps::command(&c, paths, model, json).await,
        Cmd::Ask { prompt, target, cwd, here: h } => {
            let cwd = if h { Some(here()) } else { cwd };
            cl::ask(&c, prompt_from(prompt)?, target.target(), cwd, json).await
        }
        Cmd::Run { prompt, target, cwd, isolate, follow } => {
            cl::run(&c, prompt_from(prompt)?, target.target(), cwd.unwrap_or_else(here), isolate, follow, json).await
        }
        Cmd::Tasks { state, limit } => cl::print(&c.call("tasks", j!({"state": state, "limit": limit})).await?, json, cl::fmt_tasks),
        Cmd::Status { task } => cl::print(&c.call("task_status", j!({"task_id": task})).await?, json, cl::fmt_status),
        Cmd::Result { task, wait } => cl::result(&c, &task, wait, json).await,
        Cmd::Log { task, follow } => cl::log(&c, &task, follow).await,
        Cmd::Cancel { task } => {
            let v = c.call("cancel", j!({"task_id": task})).await?;
            if json {
                cl::print(&v, true, |_| String::new())
            } else {
                println!("cancelled {task}");
                Ok(())
            }
        }
        Cmd::Continue { task, prompt } => cl::cont(&c, &task, prompt_from(prompt)?, json).await,
        Cmd::Sessions { provider, here: h, limit } => {
            let cwd = if h { Some(here()) } else { None };
            cl::print(&c.call("sessions", j!({"provider": provider, "cwd": cwd, "limit": limit})).await?, json, cl::fmt_sessions)
        }
        Cmd::Resume { session, prompt, provider, cwd, mode } => cl::resume(&c, &provider, &session, prompt_from(prompt)?, cwd, mode, json).await,
        Cmd::Transcript { id, provider, format } => {
            let fmt = if json { "json".to_string() } else { format };
            match provider {
                Some(p) => cl::transcript(&c, None, Some(&p), Some(&id), &fmt).await,
                None => cl::transcript(&c, Some(&id), None, None, &fmt).await,
            }
        }
        _ => unreachable!(),
    }
}
