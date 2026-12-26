//! The agents a CLI starts for parts of its work, followed while they run (Claude Code's stream-json): which there are,
//! what each is doing, and what it reported back.

use serde_json::{Value, json};
use std::collections::HashMap;

/// An agent's report, cut to this many characters.
const REPORT: usize = 4000;

#[derive(Default)]
pub struct Agents {
    /// By the tool call that started it: what it reported, once it did.
    running: HashMap<String, Option<String>>,
}

impl Agents {
    /// What this event says about the agents, as `{"agent": id, ...}`: `state` "running" (with its `title`), a `step`
    /// it takes, or `state` "done" / "failed" / "stopped" (with its `report`, `ms` and `tokens` when known).
    pub fn on_event(&mut self, ev: &Value) -> Vec<Value> {
        let s = |k: &str| ev.get(k).and_then(Value::as_str);
        match (s("type"), s("subtype")) {
            (Some("system"), Some("task_started")) if s("task_type") == Some("local_agent") => {
                let Some(id) = s("tool_use_id") else { return vec![] };
                // Started by another agent: its work shows as that agent's.
                if ev.get("spawn_depth").and_then(Value::as_u64).unwrap_or(1) > 1 {
                    return vec![];
                }
                self.running.insert(id.into(), None);
                vec![json!({"agent": id, "state": "running", "title": s("description").unwrap_or("Agent")})]
            }
            (Some("system"), Some("task_notification")) => {
                let Some((id, report)) = s("tool_use_id").and_then(|id| self.running.remove(id).map(|r| (id, r))) else { return vec![] };
                let state = match s("status") {
                    Some("completed") => "done",
                    Some("stopped" | "killed") => "stopped",
                    _ => "failed",
                };
                let report = report.or_else(|| s("summary").filter(|_| state != "done").map(cut));
                let n = |k: &str| ev.pointer(&format!("/usage/{k}")).and_then(Value::as_u64);
                vec![json!({"agent": id, "state": state, "report": report, "ms": n("duration_ms"), "tokens": n("total_tokens")})]
            }
            (Some("assistant"), _) => {
                let Some(id) = s("parent_tool_use_id").filter(|id| self.running.contains_key(*id)) else { return vec![] };
                for b in ev.pointer("/message/content").and_then(Value::as_array).into_iter().flatten() {
                    // Its report: handed back with a tool, else the last thing it says.
                    let said = match b.get("type").and_then(Value::as_str) {
                        Some("tool_use") if b["name"] == "SubagentHandback" => b.pointer("/input/message").and_then(Value::as_str),
                        Some("text") => b.get("text").and_then(Value::as_str).filter(|t| !t.trim().is_empty()),
                        _ => None,
                    };
                    if let Some(t) = said {
                        self.running.insert(id.into(), Some(cut(t)));
                    }
                }
                crate::run::steps(ev).into_iter().map(|step| json!({"agent": id, "step": step})).collect()
            }
            _ => vec![],
        }
    }
}

fn cut(s: &str) -> String {
    let s = s.trim();
    if s.chars().count() <= REPORT { s.into() } else { s.chars().take(REPORT).collect::<String>() + "\u{2026}" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_agent_is_followed_from_start_to_report() {
        let mut a = Agents::default();
        let ev = |s: &str| serde_json::from_str::<Value>(s).unwrap();
        // One refused by the limit never started: only its call was seen.
        assert!(a.on_event(&ev(r#"{"type":"assistant","parent_tool_use_id":null,"message":{"content":[{"type":"tool_use","id":"t9","name":"Agent","input":{}}]}}"#)).is_empty());
        assert_eq!(
            a.on_event(&ev(r#"{"type":"system","subtype":"task_started","task_type":"local_agent","tool_use_id":"t1","description":"Read a.txt","spawn_depth":1}"#)),
            vec![json!({"agent": "t1", "state": "running", "title": "Read a.txt"})]
        );
        assert_eq!(
            a.on_event(&ev(r#"{"type":"assistant","parent_tool_use_id":"t1","message":{"content":[{"type":"tool_use","name":"Bash","input":{"command":"git log"}}]}}"#)),
            vec![json!({"agent": "t1", "step": "Running git log"})]
        );
        assert!(a.on_event(&ev(r#"{"type":"assistant","parent_tool_use_id":"t1","message":{"content":[{"type":"tool_use","name":"SubagentHandback","input":{"message":"alpha=1"}}]}}"#)).is_empty());
        assert_eq!(
            a.on_event(&ev(r#"{"type":"system","subtype":"task_notification","tool_use_id":"t1","status":"completed","summary":"x","usage":{"total_tokens":70,"duration_ms":900}}"#)),
            vec![json!({"agent": "t1", "state": "done", "report": "alpha=1", "ms": 900, "tokens": 70})]
        );
        // A background command ends the same way, and is no agent.
        assert!(a.on_event(&ev(r#"{"type":"system","subtype":"task_notification","tool_use_id":"b1","status":"completed"}"#)).is_empty());
    }
}
