use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use relay::paths::Paths;

#[derive(Parser)]
#[command(name = "relay", version = concat!(env!("CARGO_PKG_VERSION"), " (rust)"), about = "Relay: any LLM agent CLI on this PC through one MCP server")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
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
enum KeyCmd {
    /// Create a client key (printed once)
    Add { name: String },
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
    match cli.cmd {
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
        Cmd::AgentHost { dir } => relay::host::host_main(&dir)?,
        Cmd::Restart { wait, force } => {
            let port = relay::shim::port(&paths);
            let base = format!("http://127.0.0.1:{port}");
            let key = std::fs::read_to_string(paths.stdio_key()).context("no stdio key (run: relay install)")?;
            let client = reqwest::Client::new();
            if !relay::shim::healthy(&base).await {
                println!("Relay isn't running; starting it");
            } else {
                loop {
                    let r = client
                        .post(format!("{base}/admin/restart{}", if force { "?force=1" } else { "" }))
                        .bearer_auth(key.trim())
                        .send()
                        .await?;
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
                        println!("not restarting: tasks are running:");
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
            let exe = relay::install::install_bins(&paths)?;
            println!("binaries: {} (command: {})", exe.parent().unwrap().display(), relay::install::relay_cmd_path(&paths).display());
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
            println!("removed autostart, bin\\relay.cmd and the Claude Code entry");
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
                KeyCmd::Add { name } => {
                    let key = relay::install::new_key();
                    db.add_key(&name, &key, "client", None)?;
                    println!("{key}");
                    eprintln!("(shown once; use it as: Authorization: Bearer <key>)");
                }
                KeyCmd::List => {
                    for (n, _, created) in db.list_keys()? {
                        println!("{n}\t{created}");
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
    }
    Ok(())
}
