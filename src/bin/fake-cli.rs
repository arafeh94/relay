//! fake-cli: a scripted stand-in for an agent CLI, used by the integration
//! tests (no network, no quota). Behaviour comes from flags and from keywords
//! in the prompt:
//!   --format text|jsonl     output style (jsonl = Claude-like stream-json)
//!   --stdin                 read the prompt from stdin (plain text)
//!   --stdin-jsonl           read stream-json user messages from stdin; exit on EOF
//!   --model M, --resume S, --mode X   echoed back
//!   auth [out]              print {"loggedIn": ...}
//!   models                  print a model list
//! Prompt keywords: LIMIT, FAIL, SLOW, TOOL, TOOL_THEN_FAIL, EDIT:<file>,
//! ENV:<NAME>, ASK_PERMISSION, WAIT_STEER, ARGS, SCHEMA_BAD, SCHEMA_GOOD.

use serde_json::{Value, json};
use std::io::{BufRead, Read, Write};
use std::time::Duration;

fn out(v: Value) {
    let mut o = std::io::stdout().lock();
    let _ = writeln!(o, "{v}");
    let _ = o.flush();
}

fn text_of(msg: &Value) -> String {
    msg.pointer("/message/content")
        .and_then(|c| c.as_array())
        .map(|a| a.iter().filter_map(|b| b.get("text").and_then(|t| t.as_str())).collect::<Vec<_>>().join(""))
        .unwrap_or_default()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Ok(log) = std::env::var("FAKE_LOG") {
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(log) {
            let _ = writeln!(f, "{}", serde_json::to_string(&args).unwrap());
        }
    }
    if args.first().map(String::as_str) == Some("auth") {
        let signed = args.get(1).map(String::as_str) != Some("out") && std::env::var("FAKE_AUTH").as_deref() != Ok("out");
        out(json!({"loggedIn": signed}));
        return;
    }
    if args.first().map(String::as_str) == Some("models") {
        println!("fake/alpha-free\nfake/beta\nfake/gamma-free");
        return;
    }
    if args.first().map(String::as_str) == Some("check") {
        if std::env::var("FAKE_DOWN").is_ok() {
            eprintln!("server down");
            std::process::exit(1);
        }
        return;
    }
    let flag = |f: &str| args.iter().any(|a| a == f);
    let val = |f: &str| args.iter().position(|a| a == f).and_then(|i| args.get(i + 1)).cloned();
    let format = val("--format").unwrap_or_else(|| "text".into());
    let model = val("--model").unwrap_or_else(|| "fake-default".into());
    let session = val("--resume").unwrap_or_else(|| format!("sess-{}", std::process::id()));
    let mode = val("--mode").unwrap_or_else(|| "none".into());

    let jsonl_in = flag("--stdin-jsonl");
    let mut stdin_lines = None;
    let prompt = if jsonl_in {
        let stdin = std::io::stdin();
        let mut lines = stdin.lock().lines();
        let first = lines.next().and_then(|l| l.ok()).unwrap_or_default();
        let v: Value = serde_json::from_str(&first).unwrap_or(Value::Null);
        stdin_lines = Some(());
        text_of(&v)
    } else if flag("--stdin") {
        let mut s = String::new();
        let _ = std::io::stdin().read_to_string(&mut s);
        s
    } else {
        args.last().cloned().unwrap_or_default()
    };

    if prompt.contains("SLOW") {
        std::thread::sleep(Duration::from_secs(30));
    }
    let mut answer = format!("echo: {}", prompt.trim());
    if prompt.contains("ARGS") {
        answer = serde_json::to_string(&args).unwrap();
    }
    if let Some(i) = prompt.find("ENV:") {
        let name: String = prompt[i + 4..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
        answer = format!("env {name}={}", std::env::var(&name).unwrap_or_default());
    }
    if prompt.contains("SCHEMA_GOOD") {
        answer = r#"{"name": "relay", "ok": true}"#.into();
    }
    if prompt.contains("SCHEMA_BAD") {
        answer = "not json at all".into();
    }
    let toolfail = prompt.contains("TOOL_THEN_FAIL") || flag("--force-toolfail");
    let mut tool = prompt.contains("TOOL") || toolfail;
    if let Some(i) = prompt.find("EDIT:") {
        let file: String = prompt[i + 5..].chars().take_while(|c| !c.is_whitespace()).collect();
        let _ = std::fs::write(&file, format!("edited by fake-cli ({model})\n"));
        tool = true;
    }
    let fail = prompt.contains("FAIL");
    let limit = prompt.contains("LIMIT") || flag("--force-limit");

    if format == "text" {
        if limit {
            eprintln!("Error: usage limit reached, resets in 2h");
            std::process::exit(1);
        }
        if fail {
            eprintln!("Error: boom");
            std::process::exit(2);
        }
        println!("{answer}");
        println!("(model {model}, mode {mode})");
        return;
    }

    // jsonl: Claude-like stream-json
    out(json!({"type": "system", "subtype": "init", "session_id": session, "model": model}));
    out(json!({"type": "stream_event", "session_id": session, "event": {"type": "content_block_delta", "delta": {"type": "text_delta", "text": "thinking about it. "}}}));
    if tool {
        out(json!({"type": "assistant", "session_id": session, "message": {"content": [{"type": "tool_use", "name": "Edit", "input": {}}], "usage": {"input_tokens": 5, "cache_read_input_tokens": 100}}}));
    }
    if toolfail {
        out(json!({"type": "result", "is_error": true, "result": "crashed after editing", "session_id": session}));
        return wait_eof(jsonl_in);
    }
    if prompt.contains("WAIT_STEER") && stdin_lines.is_some() {
        // Wait for one steering message and fold it into the answer.
        let stdin = std::io::stdin();
        if let Some(Ok(l)) = stdin.lock().lines().next() {
            let v: Value = serde_json::from_str(&l).unwrap_or(Value::Null);
            answer = format!("{answer} | steered: {}", text_of(&v));
        }
    }
    if limit {
        out(json!({"type": "result", "is_error": true, "result": "Claude usage limit reached. Your limit resets in 2h.", "session_id": session}));
        return wait_eof(jsonl_in);
    }
    if fail {
        out(json!({"type": "result", "is_error": true, "result": "boom", "session_id": session}));
        return wait_eof(jsonl_in);
    }
    out(json!({"type": "assistant", "session_id": session, "message": {"content": [{"type": "text", "text": answer}], "usage": {"input_tokens": 7, "cache_read_input_tokens": 1000, "cache_creation_input_tokens": 10}}}));
    let mut result = json!({"type": "result", "is_error": false, "result": answer, "session_id": session,
        "usage": {"input_tokens": 12, "cache_read_input_tokens": 2000, "cache_creation_input_tokens": 20, "output_tokens": 34}});
    if prompt.contains("SCHEMA_GOOD") {
        result["structured_output"] = json!({"name": "relay", "ok": true});
    }
    out(result);
    wait_eof(jsonl_in);
}

/// Like Claude with --input-format stream-json: stay alive until stdin closes.
fn wait_eof(jsonl_in: bool) {
    if !jsonl_in {
        return;
    }
    let stdin = std::io::stdin();
    for _ in stdin.lock().lines() {}
}
