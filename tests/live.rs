//! Live smoke tests against the real CLIs (one tiny prompt each). Opt-in:
//!   cargo test -- --ignored live_
//! Ollama ones use RELAY_LIVE_OLLAMA (e.g. http://127.0.0.1:11435) and skip without it.

use relay::app::App;
use relay::paths::Paths;

async fn live(name: &str, extra: Option<(&str, String)>) {
    let dir = std::env::temp_dir().join(format!("relay-live-{name}-{}", std::process::id()));
    let paths = Paths::at(&dir);
    relay::install::init_data(&paths).unwrap();
    if let Some((file, text)) = extra {
        std::fs::write(paths.providers().join(file), text).unwrap();
    }
    let app = App::open(paths).unwrap();
    let srv = relay::tools::RelayServer::new(app);
    let r = relay::testprov::run(&srv, name).await;
    println!("{}", serde_json::to_string_pretty(&r).unwrap());
    assert_eq!(r["pass"], true);
}

fn ollama(template: &str, name: &str, model: &str) -> Option<(String, String)> {
    let ep = std::env::var("RELAY_LIVE_OLLAMA").ok()?;
    let t = relay::install::TEMPLATES.iter().find(|(n, _)| *n == format!("{template}.toml"))?.1;
    let text = t
        .replace(&format!("name    = \"{template}\""), &format!("name    = \"{name}\""))
        .replace("# endpoint = \"http://127.0.0.1:11434\"", &format!("endpoint = \"{ep}\""));
    let text = if text.contains("[model]") {
        text.replacen("[model]\n", &format!("[model]\ndefault = \"{model}\"\n"), 1)
    } else {
        format!("{text}\n[model]\ndefault = \"{model}\"\n")
    };
    Some((format!("{name}.toml"), text))
}

#[tokio::test] #[ignore] async fn live_claude() { live("claude", None).await }
#[tokio::test] #[ignore] async fn live_opencode() { live("opencode", None).await }
#[tokio::test] #[ignore] async fn live_ori() { live("ori", None).await }
#[tokio::test] #[ignore] async fn live_deepcode() { live("deepcode", None).await }

#[tokio::test] #[ignore] async fn live_ollama() {
    let Some((f, t)) = ollama("ollama", "ollama-live", "qwen3.5:9b") else { return eprintln!("skipped: RELAY_LIVE_OLLAMA not set") };
    live("ollama-live", Some((&f, t))).await
}
#[tokio::test] #[ignore] async fn live_claude_ollama() {
    let Some((f, t)) = ollama("claude-ollama", "claude-ollama-live", "qwen3.5-9b-128k:latest") else { return eprintln!("skipped") };
    live("claude-ollama-live", Some((&f, t))).await
}
#[tokio::test] #[ignore] async fn live_opencode_ollama() {
    let Some((f, t)) = ollama("opencode-ollama", "opencode-ollama-live", "qwen3.5-9b-128k:latest") else { return eprintln!("skipped") };
    live("opencode-ollama-live", Some((&f, t))).await
}
