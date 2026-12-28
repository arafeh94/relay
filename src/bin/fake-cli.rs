//! fake-cli: a scripted stand-in for an agent CLI, used by the integration
//! tests (no network, no quota). Behaviour comes from flags and from keywords
//! in the prompt:
//!   --format text|jsonl     output style (jsonl = Claude-like stream-json)
//!   --stdin                 read the prompt from stdin (plain text)
//!   --stdin-jsonl           read stream-json user messages from stdin; exit on EOF
//!   --model M, --resume S, --mode X   echoed back
//!   --init-tool T, --init-mcp S   what it says it has when it starts (jsonl)
//!   --no-init, --init-bare        it doesn't say it, or leaves out the lists; --init-version V
//!   --reads-mentions, --reads-memory   puts a file named as @path, or the folder's CLAUDE.md, into the prompt
//!   --format items           Codex-like events, which don't say what it has. `--catalog F` is its list of models: one with
//!                           a `tool` there gets it, and says so to the API at `--api URL` (OpenAI's Responses)
//!   catalog                 print that list
//!   auth [out]              print {"loggedIn": ...}
//!   models                  print a model list
//! Prompt keywords: LIMIT, FAIL, SLOW, TOOL, TOOL_THEN_FAIL, EDIT:<file>,
//! NO_LOGIN fails as Claude Code does when it isn't signed in. With FAKE_AUTH_OUT set, `auth` says so once that file exists.
//! WRITE_THEN_FAIL writes the prompt as its answer, then fails without saying why.
//! With CHECK_URL set it asks that (an Anthropic API) and gives its answer.
//! ENV:<NAME>, ASK_PERMISSION, WAIT_STEER, AGENT, STUCK_HELPER, PIDFILE:<file>, ARGS, SCHEMA_BAD, SCHEMA_GOOD.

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
        let signed = args.get(1).map(String::as_str) != Some("out") && std::env::var("FAKE_AUTH").as_deref() != Ok("out") && !std::env::var("FAKE_AUTH_OUT").is_ok_and(|f| std::path::Path::new(&f).exists());
        out(json!({"loggedIn": signed}));
        return;
    }
    if args.first().map(String::as_str) == Some("models") {
        println!("fake/alpha-free\nfake/beta\nfake/gamma-free");
        return;
    }
    if args.first().map(String::as_str) == Some("catalog") {
        out(json!({"models": [{"slug": "m1", "tool": "shell"}, {"slug": "m2", "tool": "shell"}]}));
        return;
    }
    if args.first().map(String::as_str) == Some("usage") {
        out(json!({"sessions": 3, "prompts": 9, "tokens": {"input": 1500, "output": 200, "cache": {"read": 9000}}, "cost": 0.25,
                   "models": [{"model": {"id": "m1", "providerID": "fake"}, "steps": 4, "cost": 0.2}]}));
        return;
    }
    if args.first().map(String::as_str) == Some("touch") {
        let _ = std::fs::write(args.get(1).cloned().unwrap_or_default(), args.get(2..).map(|a| a.join(" ")).unwrap_or_default());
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
        let images = v.pointer("/message/content").and_then(|c| c.as_array()).map(|a| a.iter().filter(|b| b["type"] == "image").count()).unwrap_or(0);
        if images > 0 {
            format!("{} images:{images}", text_of(&v))
        } else {
            text_of(&v)
        }
    } else if flag("--stdin") {
        let mut s = String::new();
        let _ = std::io::stdin().read_to_string(&mut s);
        s
    } else {
        args.last().cloned().unwrap_or_default()
    };

    // `MCP {...}` lines are calls to make (below); keywords in them belong to whoever gets them.
    let (calls, rest): (Vec<&str>, Vec<&str>) = prompt.lines().partition(|l| l.starts_with("MCP "));
    let calls: Vec<String> = calls.into_iter().map(String::from).collect();
    let prompt = if calls.is_empty() { prompt } else { rest.join("\n") };

    // Keywords inside a CHILD:<provider>/<prompt> token belong to the child.
    let own: String = prompt.split_whitespace().filter(|w| !w.starts_with("CHILD:")).collect::<Vec<_>>().join(" ");
    if let Some(i) = own.find("SLEEP:") {
        let n: u64 = own[i + 6..].chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().unwrap_or(1);
        std::thread::sleep(Duration::from_secs(n));
    }
    let mcp = val("--mcp-config");
    let mut mcp_note = String::new();
    if prompt.contains("ASK_PERMISSION") {
        mcp_note = match mcp.as_deref().map(|f| mcp_call(f, "approve", json!({"tool_name": "Bash", "input": {"command": "echo hi"}}))) {
            Some(Ok(v)) => {
                let inner: Value = serde_json::from_str(&tool_text(&v)).unwrap_or(Value::Null);
                format!(" permission: {}", inner["behavior"].as_str().unwrap_or("?"))
            }
            Some(Err(e)) => format!(" permission error: {e}"),
            None => " permission: no mcp config".into(),
        };
    }
    // Several at once, as a model that calls tools in parallel.
    if prompt.contains("ASK_BOTH") {
        let one = |c: &'static str| {
            let f = mcp.clone().expect("mcp config");
            std::thread::spawn(move || mcp_call(&f, "approve", json!({"tool_name": c, "input": {"command": c}})))
        };
        for t in [one("Bash"), one("Edit")] {
            let v = t.join().unwrap().map(|v| tool_text(&v)).unwrap_or_default();
            mcp_note += &format!(" {}", serde_json::from_str::<Value>(&v).unwrap_or(Value::Null)["behavior"].as_str().unwrap_or("?"));
        }
    }
    if let Some(i) = prompt.find("CHILD:") {
        let spec: String = prompt[i + 6..].chars().take_while(|c| !c.is_whitespace()).collect();
        let (prov, child_prompt) = spec.split_once('/').unwrap_or((spec.as_str(), "SLEEP:20"));
        let cwd = std::env::current_dir().unwrap().to_string_lossy().to_string();
        mcp_note = match mcp.as_deref().map(|f| mcp_call(f, "run_task", json!({"prompt": child_prompt.replace('_', " "), "cwd": cwd, "provider": prov}))) {
            Some(Ok(v)) => format!(" child: {}", tool_text(&v)).replace('\n', " "),
            Some(Err(e)) => format!(" child error: {e}"),
            None => " child: no mcp config".into(),
        };
        if prompt.contains("CHILD_WAIT") {
            std::thread::sleep(Duration::from_secs(20));
        }
    }
    // A line `MCP {"tool": ..., "args": {...}}` calls that Relay tool; its reply goes into the answer. `$ID` in the
    // args is the task_id of the first reply that had one.
    let mut id = String::new();
    for l in calls.iter().filter_map(|l| l.strip_prefix("MCP ")) {
        let v: Value = serde_json::from_str(&l.replace("$ID", &id)).expect("MCP line");
        if let Some(n) = v["sleep"].as_u64() {
            std::thread::sleep(Duration::from_millis(n));
            continue;
        }
        let reply = match mcp.as_deref().map(|f| mcp_call(f, v["tool"].as_str().unwrap(), v["args"].clone())) {
            Some(Ok(r)) => tool_text(&r),
            Some(Err(e)) => format!("error: {e}"),
            None => "no mcp config".into(),
        };
        if let (true, Ok(r)) = (id.is_empty(), serde_json::from_str::<Value>(&reply)) {
            id = r["task_id"].as_str().unwrap_or("").into();
        }
        mcp_note += &format!("\n<<{} {reply}>>", v["tool"].as_str().unwrap());
    }
    if prompt.contains("SLOW") {
        std::thread::sleep(Duration::from_secs(30));
    }
    let mut answer = format!("echo: {}{mcp_note}", prompt.trim());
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
    if let Ok(url) = std::env::var("CHECK_URL") {
        let mut sent = prompt.clone();
        if flag("--reads-memory") {
            sent += &std::fs::read_to_string("CLAUDE.md").unwrap_or_default();
        }
        for f in prompt.split_whitespace().filter_map(|w| w.strip_prefix('@')).filter(|_| flag("--reads-mentions")) {
            sent += &std::fs::read_to_string(f.trim_matches('"')).unwrap_or_default();
        }
        answer = api_call(&format!("{url}/v1/messages"), json!({"model": model, "tools": [], "messages": [{"role": "user", "content": sent}]}));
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

    if let Ok(d) = std::env::var("FAKE_SESSION_DIR") {
        let _ = std::fs::create_dir_all(&d);
        let _ = std::fs::write(std::path::Path::new(&d).join(format!("{session}.jsonl")), "{}
");
    }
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
        eprintln!("session {session} (continue it with --session {session})");
        return;
    }

    if format == "items" {
        let list = val("--catalog").and_then(|f| std::fs::read_to_string(f).ok()).and_then(|t| serde_json::from_str::<Value>(&t).ok()).unwrap_or(Value::Null);
        if let Some(url) = val("--api") {
            let mut input = vec![json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": prompt}]})];
            let has = list["models"].as_array().into_iter().flatten().find(|m| m["slug"] == model.as_str()).map_or(json!("shell"), |m| m["tool"].clone());
            if !has.is_null() {
                input.insert(0, json!({"type": "additional_tools", "tools": [has]}));
            }
            if flag("--wordy") {
                input.push(json!({"type": "message", "role": "developer", "content": [{"type": "input_text", "text": "Today is Monday"}]}));
            }
            answer = api_call(&format!("{url}/responses"), json!({"model": model, "input": input}));
        }
        if let Some(p) = val("--picture") {
            answer = format!("picture {p} {}", std::fs::read(&p).map_or(0, |b| b.len()));
        }
        out(json!({"type": "thread.started", "thread_id": session}));
        if tool {
            out(json!({"type": "item.started", "item": {"type": "command_execution", "command": "dir"}}));
            std::thread::sleep(Duration::from_secs(20));
        }
        out(json!({"type": "item.completed", "item": {"type": "agent_message", "text": answer}}));
        out(json!({"type": "turn.completed", "usage": {"input_tokens": 1, "output_tokens": 1}}));
        return;
    }

    // jsonl: Claude-like stream-json
    let servers: Vec<Value> = val("--init-mcp").map(|s| json!({"name": s, "status": "connected"})).into_iter().collect();
    let tools: Vec<String> = val("--init-tool").into_iter().collect();
    let mut init = json!({"type": "system", "subtype": "init", "session_id": session, "model": model, "tools": tools, "mcp_servers": servers});
    if flag("--init-bare") {
        init = json!({"type": "system", "subtype": "init", "session_id": session, "model": model});
    }
    // From a file, so that it changes as an update would change it.
    if let Some(v) = val("--init-version") {
        init["claude_code_version"] = json!(std::fs::read_to_string(v).unwrap_or_default());
    }
    if !flag("--no-init") {
        out(init);
    }
    out(json!({"type": "stream_event", "session_id": session, "event": {"type": "content_block_delta", "delta": {"type": "text_delta", "text": "thinking about it. "}}}));
    if let Some(i) = own.find("HOLD:") {
        let n: u64 = own[i + 5..].chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().unwrap_or(1);
        std::thread::sleep(Duration::from_secs(n));
    }
    // DRIP:n streams n small text pieces, 30 ms apart (live streaming tests).
    if let Some(i) = own.find("DRIP:") {
        let n: u64 = own[i + 5..].chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().unwrap_or(1);
        for k in 0..n {
            out(json!({"type": "stream_event", "session_id": session, "event": {"type": "content_block_delta", "delta": {"type": "text_delta", "text": format!("w{k} ")}}}));
            std::thread::sleep(Duration::from_millis(30));
        }
    }
    // PIDFILE:f says which process this is (is it gone after a cancel?).
    if let Some(i) = own.find("PIDFILE:") {
        let file: String = own[i + 8..].chars().take_while(|c| !c.is_whitespace()).collect();
        let _ = std::fs::write(file, std::process::id().to_string());
        std::thread::sleep(Duration::from_secs(30));
    }
    // An agent of the CLI's own, as Claude Code reports it.
    if prompt.contains("AGENT") {
        out(json!({"type": "assistant", "parent_tool_use_id": null, "message": {"id": "msg-0", "content": [{"type": "text", "text": "Splitting this up"}]}}));
        out(json!({"type": "system", "subtype": "task_started", "task_type": "local_agent", "tool_use_id": "t1", "description": "Read a.txt", "spawn_depth": 1}));
        out(json!({"type": "stream_event", "parent_tool_use_id": "t1", "event": {"type": "content_block_delta", "delta": {"type": "text_delta", "text": "not the answer"}}}));
        out(json!({"type": "assistant", "parent_tool_use_id": "t1", "message": {"id": "msg-a", "content": [{"type": "tool_use", "name": "Read", "input": {"file_path": "a.txt"}}], "usage": {"input_tokens": 9999}}}));
        out(json!({"type": "assistant", "parent_tool_use_id": "t1", "message": {"id": "msg-b", "content": [{"type": "text", "text": "alpha is 1"}]}}));
        out(json!({"type": "system", "subtype": "task_notification", "tool_use_id": "t1", "status": "completed", "usage": {"total_tokens": 70, "duration_ms": 900}}));
    }
    // One that hangs until the client stops it, as Claude Code's `stop_task` does.
    if prompt.contains("STUCK_HELPER") && stdin_lines.is_some() {
        out(json!({"type": "system", "subtype": "task_started", "task_type": "local_agent", "task_id": "bg7", "tool_use_id": "t7", "description": "Hang", "spawn_depth": 1}));
        let stdin = std::io::stdin();
        if let Some(Ok(l)) = stdin.lock().lines().next() {
            let v: Value = serde_json::from_str(&l).unwrap_or(Value::Null);
            answer = format!("{} {}", v["request"]["subtype"].as_str().unwrap_or("?"), v["request"]["task_id"].as_str().unwrap_or("?"));
            out(json!({"type": "system", "subtype": "task_notification", "tool_use_id": "t7", "task_id": "bg7", "status": "stopped", "summary": "Hang"}));
        }
    }
    // A command that waits for input that never comes, until the client stops it.
    if prompt.contains("STUCK_COMMAND") && stdin_lines.is_some() {
        out(json!({"type": "assistant", "parent_tool_use_id": null, "message": {"id": "msg-c", "content": [{"type": "tool_use", "id": "c8", "name": "Bash", "input": {"command": "cat > /dev/null"}}]}}));
        out(json!({"type": "system", "subtype": "task_started", "task_type": "local_bash", "task_id": "bg8", "tool_use_id": "c8", "description": "Wait"}));
        let stdin = std::io::stdin();
        if let Some(Ok(l)) = stdin.lock().lines().next() {
            let v: Value = serde_json::from_str(&l).unwrap_or(Value::Null);
            answer = format!("{} {}", v["request"]["subtype"].as_str().unwrap_or("?"), v["request"]["task_id"].as_str().unwrap_or("?"));
            out(json!({"type": "system", "subtype": "task_notification", "tool_use_id": "c8", "task_id": "bg8", "status": "stopped"}));
        }
    }
    if tool {
        out(json!({"type": "assistant", "session_id": session, "message": {"id": "msg-1", "content": [{"type": "tool_use", "name": "Edit", "input": {"file_path": "a.txt"}}], "usage": {"input_tokens": 5, "cache_read_input_tokens": 100}}}));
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
    if prompt.contains("NO_LOGIN") {
        out(json!({"type": "result", "is_error": true, "result": "Not logged in \u{b7} Please run /login", "session_id": session}));
        return wait_eof(jsonl_in);
    }
    if prompt.contains("WRITE_THEN_FAIL") {
        out(json!({"type": "stream_event", "session_id": session, "event": {"type": "content_block_delta", "delta": {"type": "text_delta", "text": prompt}}}));
        out(json!({"type": "result", "is_error": true, "session_id": session}));
        return wait_eof(jsonl_in);
    }
    if limit {
        out(json!({"type": "result", "is_error": true, "result": "Claude usage limit reached. Your limit resets in 2h.", "session_id": session}));
        return wait_eof(jsonl_in);
    }
    if fail {
        out(json!({"type": "result", "is_error": true, "result": "boom", "session_id": session}));
        return wait_eof(jsonl_in);
    }
    out(json!({"type": "assistant", "session_id": session, "message": {"id": "msg-2", "content": [{"type": "text", "text": answer}], "usage": {"input_tokens": 7, "cache_read_input_tokens": 1000, "cache_creation_input_tokens": 10}}}));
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

fn api_call(url: &str, body: Value) -> String {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let r = reqwest::Client::new().post(url).json(&body).send().await.expect("the API");
        let text = r.text().await.unwrap_or_default();
        // OpenAI's comes as a stream; its last event has the whole answer.
        let last = text.lines().filter_map(|l| l.strip_prefix("data: ")).last().unwrap_or(&text);
        let v: Value = serde_json::from_str(last).unwrap_or_default();
        ["/content/0/text", "/response/output/0/content/0/text"].iter().find_map(|p| v.pointer(p)?.as_str()).unwrap_or("").to_string()
    })
}

fn tool_text(v: &Value) -> String {
    if let Some(e) = v.get("error") {
        return format!("rpc error: {e}");
    }
    let text = v.pointer("/result/content/0/text").and_then(|t| t.as_str()).unwrap_or("").to_string();
    if v.pointer("/result/isError").and_then(|b| b.as_bool()) == Some(true) {
        return format!("tool error: {text}");
    }
    text
}

/// Minimal MCP client: initialize, then call one tool (reads the per-task config).
fn mcp_call(config: &str, tool: &str, args: Value) -> Result<Value, String> {
    let cfg: Value = serde_json::from_str(&std::fs::read_to_string(config).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    let srv = &cfg["mcpServers"]["relay"];
    let (url, key) = relay::client::of_config(srv).ok_or("no url or key")?;
    let auth = format!("Bearer {key}");
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| e.to_string())?;
    rt.block_on(async move {
        let c = reqwest::Client::new();
        let post = |body: Value, session: Option<String>| {
            let mut r = c.post(&url).header("authorization", &auth).header("accept", "application/json, text/event-stream").json(&body);
            if let Some(s) = session {
                r = r.header("mcp-session-id", s).header("mcp-protocol-version", "2025-06-18");
            }
            r.send()
        };
        let init = post(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "fake-cli", "version": "1"}}}), None)
            .await
            .map_err(|e| e.to_string())?;
        let session = init.headers().get("mcp-session-id").and_then(|h| h.to_str().ok()).map(String::from);
        let _ = init.text().await;
        let _ = post(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}), session.clone()).await.map(|r| r.text());
        let r = post(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": tool, "arguments": args}}), session)
            .await
            .map_err(|e| e.to_string())?;
        let body = r.text().await.map_err(|e| e.to_string())?;
        for line in body.lines() {
            let l = line.strip_prefix("data:").map(str::trim).unwrap_or(line.trim());
            if let Ok(v) = serde_json::from_str::<Value>(l) {
                if v.get("id") == Some(&json!(2)) {
                    return Ok(v);
                }
            }
        }
        Err(format!("no reply in: {body}"))
    })
}
