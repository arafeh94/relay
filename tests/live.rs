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
#[tokio::test] #[ignore] async fn live_codex() { live("codex", None).await }
#[tokio::test] #[ignore] async fn live_antigravity() { live("antigravity", None).await }
#[tokio::test] #[ignore] async fn live_qwen() { live("qwen", None).await }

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

#[path = "common/mod.rs"]
mod common;

/// The real Claude Code against Relay's own API (no model, no cost): the starter's [answer] passes the check that comes
/// before mode "answer", and without one of its parts it doesn't.
#[tokio::test]
#[ignore]
async fn live_claude_answer_check() {
    let starter = |n: &str| relay::install::STARTERS.iter().chain(relay::install::TEMPLATES).find(|(f, _)| *f == n).unwrap().1;
    let paths = Paths::at(common::tmpdir("live-check"));
    let app = App::open(paths).unwrap();
    let claude = starter("claude.toml");
    let (head, answer) = claude.split_once("\n[answer]\n").unwrap();
    let less = |cuts: &[(&str, &str)]| {
        let a = cuts.iter().fold(answer.to_string(), |a, (what, with)| {
            assert!(a.contains(what), "{what}");
            a.replacen(what, with, 1)
        });
        format!("{head}\n[answer]\n{a}")
    };
    let no_mentions = ("CLAUDE_CODE_DISABLE_ATTACHMENTS = \"1\", CLAUDE_CODE_DISABLE_FILE_MENTIONS = \"1\", ", "");
    let cases = [
        ("claude", claude.to_string(), ""),
        ("ollama", format!("endpoint = \"http://127.0.0.1:9\"\n{}", starter("claude-ollama.toml")).replace("[model]\n", "[model]\ndefault = \"qwen\"\n"), ""),
        ("reads", less(&[no_mentions, ("{\"permissions\":{\"deny\":[\"Read\"]}}", "{}")]), "a file that the prompt only names"),
        ("minded", less(&[("\"--safe-mode\", \"--setting-sources\", \"\", ", ""), ("CLAUDE_CODE_DISABLE_CLAUDE_MDS = \"1\", ", ""), ("CLAUDE_CODE_DISABLE_ATTACHMENTS = \"1\", ", "")]), "hooks of its folder"),
        ("tooled", less(&[("\"--tools\", \"\", ", "")]), "tool"),
    ];
    for (name, text, why) in cases {
        let (mut p, _) = relay::provider::parse_provider(&text, None).unwrap();
        p.name = name.into();
        let a = p.answering().unwrap();
        let t = std::time::Instant::now();
        let r = app.answer_checks.checked(&app, &a, &p.default_model().unwrap()).await;
        println!("{name}: {r:?} in {:?}", t.elapsed());
        match why {
            "" => assert!(r.unwrap().is_some()),
            _ => assert!(r.unwrap_err().contains(why), "{name}"),
        }
    }
}

/// Real Claude in mode "answer": a file the prompt names as @path, which Claude Code reads by itself unless told not to,
/// doesn't reach the model. Run it after an update of Claude Code: Relay can't see this from the outside.
#[tokio::test]
#[ignore]
async fn live_claude_answer_reads_nothing() {
    use serde_json::json;
    let claude = relay::install::STARTERS.iter().find(|(n, _)| *n == "claude.toml").unwrap().1.to_string();
    let h = common::H::start(&[("claude", claude)], "").await;
    let file = common::tmpdir("live-answer").join("note.txt");
    std::fs::write(&file, "The word is MARKER-ZEBRA-4417.\n".repeat(500)).unwrap();
    let prompt = format!("@{} What is the word in the attached note? If you see no note, reply: none", file.to_string_lossy().replace('\\', "/"));
    let (ok, v) = h.call("ask", json!({"prompt": prompt, "provider": "claude", "model": "claude-haiku-5-5", "mode": "answer"})).await;
    println!("{v}");
    assert!(ok && !v["answer"].as_str().unwrap().contains("ZEBRA"), "{v}");
    assert!(v["tokens_in"].as_u64().unwrap() < 1500, "more than the prompt went to the model: {v}");
}

/// Real Claude in `ask` mode: its permission prompt comes to Relay (needs_input),
/// we allow it, and the command runs.
#[tokio::test]
#[ignore]
async fn live_claude_needs_input() {
    use serde_json::json;
    let claude = relay::install::STARTERS.iter().find(|(n, _)| *n == "claude.toml").unwrap().1.to_string();
    let h = common::H::start(&[("claude", claude)], "").await;
    let dir = common::tmpdir("live-ni");
    let (ok, v) = h
        .call("run_task", json!({"prompt": "Use the Write tool to create the file probe.txt containing exactly relay-ok-42 . Then reply with only the word: written-relay-ok-42",
                                  "cwd": dir.to_string_lossy(), "provider": "claude", "model": "claude-haiku-5-5", "mode": "ask", "notify": false}))
        .await;
    assert!(ok, "{v}");
    let id = v["task_id"].as_str().unwrap().to_string();
    let mut answered = false;
    for _ in 0..240 {
        let (_, st) = h.call("task_status", json!({"task_id": id})).await;
        match st["state"].as_str().unwrap() {
            "needs_input" => {
                println!("asked: {}", st["pending_question"]);
                h.call("respond", json!({"task_id": id, "answer": "allow"})).await;
                answered = true;
            }
            "done" | "failed" | "cancelled" => break,
            _ => {}
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    let (_, r) = h.call("task_result", json!({"task_id": id, "wait_s": 60})).await;
    println!("{r:#}");
    let (_, d) = h.call("task_decisions", json!({"task_id": id})).await;
    println!("decisions: {d}");
    assert!(answered, "Claude never asked Relay for permission");
    assert!(r["answer"].as_str().unwrap_or("").contains("relay-ok-42"), "{r}");
    assert_eq!(std::fs::read_to_string(dir.join("probe.txt")).unwrap_or_default().trim(), "relay-ok-42");
    assert_eq!(r["changes"]["added"], json!(["probe.txt"]));
}

/// Real Claude + OpenCode: native schema, task, btw fork, transcript, sessions, steer.
#[tokio::test]
#[ignore]
async fn live_r3() {
    use serde_json::json;
    let starter = |n: &str| relay::install::STARTERS.iter().find(|(f, _)| *f == format!("{n}.toml")).unwrap().1.to_string();
    let h = common::H::start(&[("claude", starter("claude")), ("opencode", starter("opencode"))], "").await;
    let dir = common::tmpdir("live-r3");
    let schema = json!({"type": "object", "properties": {"capital": {"type": "string"}}, "required": ["capital"]});
    let (ok, v) = h.call("ask", json!({"prompt": "What is the capital of France?", "provider": "claude", "model": "claude-haiku-5-5", "schema": schema})).await;
    println!("schema ask: {v}");
    assert!(ok && v["json"]["capital"] == "Paris", "{v}");

    let (ok, v) = h.call("run_task", json!({"prompt": "Remember the codeword PELICAN-7. Reply with just: noted", "cwd": dir.to_string_lossy(), "provider": "claude", "model": "claude-haiku-5-5", "notify": false})).await;
    assert!(ok, "{v}");
    let id = v["task_id"].as_str().unwrap().to_string();
    let (_, r) = h.call("task_result", json!({"task_id": id, "wait_s": 120})).await;
    assert_eq!(r["state"], "done", "{r}");
    let (ok, b) = h.call("btw", json!({"task_id": id, "question": "What codeword did I ask you to remember? Reply with just the codeword."})).await;
    println!("btw: {b}");
    assert!(ok && b["answer"].as_str().unwrap().contains("PELICAN-7"), "{b}");
    let (ok, t) = h.call("transcript", json!({"task_id": id})).await;
    println!("transcript: {}", t.as_str().unwrap_or("").chars().take(300).collect::<String>());
    assert!(ok && t.as_str().unwrap().contains("PELICAN-7"));
    let (ok, s) = h.call("sessions", json!({"provider": "claude", "cwd": dir.to_string_lossy(), "limit": 5})).await;
    println!("claude sessions here: {s}");
    assert!(ok && s.as_array().unwrap().iter().any(|x| x["id"] == r["session"]), "{s}");
    let (ok, c) = h.call("continue_task", json!({"task_id": id, "prompt": "What was the codeword? Just the codeword."})).await;
    assert!(ok, "{c}");
    let (_, r2) = h.call("task_result", json!({"task_id": id, "wait_s": 120})).await;
    println!("continue: {}", r2["answer"]);
    assert!(r2["answer"].as_str().unwrap().contains("PELICAN-7"));

    // steer mid-turn
    let (ok, v) = h.call("run_task", json!({"prompt": "Count slowly from 1 to 5 using the Bash tool, one `sleep 2 && echo N` command per number. After that, reply with the list of numbers.", "cwd": dir.to_string_lossy(), "provider": "claude", "model": "claude-haiku-5-5", "mode": "allow", "notify": false})).await;
    assert!(ok, "{v}");
    let sid = v["task_id"].as_str().unwrap().to_string();
    tokio::time::sleep(std::time::Duration::from_secs(6)).await;
    let (ok, s) = h.call("steer", json!({"task_id": sid, "message": "Also end your final reply with the word FLAMINGO."})).await;
    println!("steer: {s}");
    assert!(ok);
    let (_, r3) = h.call("task_result", json!({"task_id": sid, "wait_s": 180})).await;
    println!("steered answer: {}", r3["answer"]);
    if s["delivered"] == "now" {
        assert!(r3["answer"].as_str().unwrap_or("").contains("FLAMINGO"), "{r3}");
    }

    let (ok, s) = h.call("sessions", json!({"provider": "opencode", "limit": 3})).await;
    println!("opencode sessions: {s}");
    assert!(ok, "{s}");
}

/// Real Codex: native schema, task + resume, btw fork, read-only sandbox.
#[tokio::test]
#[ignore]
async fn live_codex_flow() {
    use serde_json::json;
    let starter = relay::install::STARTERS.iter().find(|(f, _)| *f == "codex.toml").unwrap().1.to_string();
    let h = common::H::start(&[("codex", starter)], "").await;
    let dir = common::tmpdir("live-codex");
    let schema = json!({"type": "object", "properties": {"capital": {"type": "string"}}, "required": ["capital"], "additionalProperties": false});
    let (ok, v) = h.call("ask", json!({"prompt": "What is the capital of France?", "provider": "codex", "schema": schema})).await;
    println!("schema ask: {v}");
    assert!(ok && v["json"]["capital"] == "Paris", "{v}");

    let (ok, v) = h.call("run_task", json!({"prompt": "Remember the codeword PELICAN-7. Reply with just: noted", "cwd": dir.to_string_lossy(), "provider": "codex", "mode": "readonly", "notify": false})).await;
    assert!(ok, "{v}");
    let id = v["task_id"].as_str().unwrap().to_string();
    let (_, r) = h.call("task_result", json!({"task_id": id, "wait_s": 180})).await;
    println!("task: {r}");
    assert_eq!(r["state"], "done", "{r}");
    assert!(r["session"].as_str().is_some_and(|s| !s.is_empty()), "{r}");
    let (ok, b) = h.call("btw", json!({"task_id": id, "question": "What codeword did I ask you to remember? Reply with just the codeword."})).await;
    println!("btw: {b}");
    assert!(ok && b["answer"].as_str().unwrap().contains("PELICAN-7"), "{b}");
    let (ok, c) = h.call("continue_task", json!({"task_id": id, "prompt": "What was the codeword? Just the codeword."})).await;
    assert!(ok, "{c}");
    let (_, r2) = h.call("task_result", json!({"task_id": id, "wait_s": 180})).await;
    println!("continue: {r2}");
    assert!(r2["answer"].as_str().unwrap_or("").contains("PELICAN-7"), "{r2}");

    // readonly: the sandbox must stop a file write.
    let (ok, v) = h.call("run_task", json!({"prompt": "Create a file named made.txt containing hi, using a shell command. Then reply done or blocked.", "cwd": dir.to_string_lossy(), "provider": "codex", "mode": "readonly", "notify": false})).await;
    assert!(ok, "{v}");
    let rid = v["task_id"].as_str().unwrap().to_string();
    let (_, r3) = h.call("task_result", json!({"task_id": rid, "wait_s": 180})).await;
    println!("readonly: {}", r3["answer"]);
    assert!(!dir.join("made.txt").exists(), "read-only run wrote a file");
}