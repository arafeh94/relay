//! Built-in `ollama-api` runner: plain chat against any Ollama-compatible
//! endpoint (`POST {endpoint}/api/chat`, streamed). No tools, so it fits every mode.

use crate::run::{FailKind, Failure, Outcome, RunControl, RunRequest};
use futures::StreamExt;
use serde_json::{Value, json};
use std::time::Instant;

pub fn describe_conn_error(endpoint: &str, e: &reqwest::Error) -> String {
    let host = endpoint.trim_start_matches("http://").trim_start_matches("https://");
    let host = host.split('/').next().unwrap_or(host);
    if e.is_connect() {
        format!("nothing listening on {host} - is the server running?")
    } else if e.is_timeout() {
        format!("{host} did not answer in time")
    } else {
        format!("{host}: {e}")
    }
}

pub async fn run(req: RunRequest, ctl: RunControl) -> Outcome {
    let started = Instant::now();
    let p = req.provider.clone();
    let Some(endpoint) = p.endpoint.clone() else {
        return Outcome::fail(FailKind::Config, format!("{} has no endpoint set", p.name));
    };
    let endpoint = endpoint.trim_end_matches('/').to_string();
    let Some(model) = req.model.clone().or_else(|| p.default_model()) else {
        return Outcome::fail(FailKind::Config, format!("{}: no model given and no [model] default", p.name));
    };
    let mut messages: Vec<Value> = req
        .vars
        .iter()
        .find(|(k, _)| k == "history_json")
        .and_then(|(_, v)| serde_json::from_str(v).ok())
        .unwrap_or_default();
    let mut user = json!({"role": "user", "content": req.prompt});
    let images: Vec<Value> = req
        .extra_blocks
        .iter()
        .filter_map(|b| b.pointer("/source/data").cloned())
        .collect();
    if !images.is_empty() {
        user["images"] = Value::Array(images);
    }
    messages.push(user);
    let mut body = json!({"model": model, "messages": messages, "stream": true});
    if let Some((_, s)) = req.vars.iter().find(|(k, _)| k == "schema_json") {
        if let Ok(v) = serde_json::from_str::<Value>(s) {
            body["format"] = v;
        }
    }
    let client = reqwest::Client::new();
    let send = client.post(format!("{endpoint}/api/chat")).json(&body).send();
    let resp = tokio::select! {
        r = send => r,
        _ = ctl.cancel.cancelled() => return Outcome::fail(FailKind::Cancelled, "cancelled"),
        _ = tokio::time::sleep(req.timeout) => return Outcome::fail(FailKind::Timeout, "timed out"),
    };
    let resp = match resp {
        Ok(r) => r,
        Err(e) => return Outcome::fail(FailKind::Unreachable, describe_conn_error(&endpoint, &e)),
    };
    let status = resp.status();
    if !status.is_success() {
        let text = resp.text().await.unwrap_or_default();
        let msg = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(String::from))
            .unwrap_or(text);
        return Outcome::fail(FailKind::Error, format!("HTTP {status}: {msg}"));
    }
    let mut out = Outcome { model: Some(model.clone()), ..Default::default() };
    let mut stream = resp.bytes_stream();
    let mut buf = Vec::new();
    let used = if p.only_answers { started.elapsed() } else { Default::default() };
    let deadline = tokio::time::sleep(req.timeout.saturating_sub(used));
    tokio::pin!(deadline);
    let mut answer = String::new();
    loop {
        let chunk = tokio::select! {
            c = stream.next() => c,
            _ = &mut deadline => { out.failure = Some(Failure { kind: FailKind::Timeout, message: "timed out".into() }); break; }
            _ = ctl.cancel.cancelled() => { out.failure = Some(Failure { kind: FailKind::Cancelled, message: "cancelled".into() }); break; }
        };
        let Some(chunk) = chunk else { break };
        let chunk = match chunk {
            Ok(c) => c,
            Err(e) => {
                out.failure = Some(Failure { kind: FailKind::Error, message: format!("stream broke: {e}") });
                break;
            }
        };
        buf.extend_from_slice(&chunk);
        while let Some(pos) = buf.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = buf.drain(..=pos).collect();
            let Ok(ev) = serde_json::from_slice::<Value>(&line) else { continue };
            out.any_output = true;
            if let Some(err) = ev.get("error").and_then(|e| e.as_str()) {
                out.failure = Some(Failure { kind: FailKind::Error, message: err.to_string() });
            }
            if let Some(t) = ev.pointer("/message/content").and_then(|t| t.as_str()) {
                if !t.is_empty() {
                    answer.push_str(t);
                    if let Some(l) = &ctl.log {
                        l("text", t);
                    }
                }
            }
            if ev.get("done").and_then(|d| d.as_bool()) == Some(true) {
                out.tokens_in = ev.get("prompt_eval_count").and_then(|v| v.as_u64()).unwrap_or(0);
                out.tokens_out = ev.get("eval_count").and_then(|v| v.as_u64()).unwrap_or(0);
                out.context = Some(out.tokens_in + out.tokens_out);
            }
        }
    }
    out.answer = answer.trim().to_string();
    out.duration_ms = started.elapsed().as_millis() as u64;
    if out.failure.is_none() && out.answer.is_empty() {
        out.failure = Some(Failure { kind: FailKind::Error, message: "empty answer".into() });
    }
    out
}
