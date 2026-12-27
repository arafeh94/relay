//! The agents a CLI starts for parts of its work, followed while they run (Claude Code, Codex, OpenCode, Antigravity):
//! which there are, what each is doing, and what it reported back, as far as the CLI says.

use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

/// An agent's report, cut to this many characters.
const REPORT: usize = 4000;

#[derive(Default)]
pub struct Agents {
    /// By the tool call that started it: what it reported, once it did.
    running: HashMap<String, Option<String>>,
    /// Done without a report yet: it comes as the result of the tool call.
    late: HashSet<String>,
    /// Those of the other CLIs, by their own id, in the order they started.
    open: Vec<Open>,
    /// Its CLI hears us while it runs, so one agent can be stopped (Claude Code's `stop_task`).
    pub stoppable: bool,
}

struct Open {
    id: String,
    /// Antigravity's log of the agent: what it did and reported is only there.
    log: Option<PathBuf>,
    /// The steps already told.
    told: usize,
}

impl Agents {
    /// What this event says about the agents, as `{"agent": id, ...}`: `state` "running" (with its `title`), a `step`
    /// it takes, or `state` "done" / "failed" / "stopped" (with its `report`, `ms` and `tokens` when known).
    /// One that can be stopped on its own starts with `stop`: what its CLI calls it (see [`stop_line`]).
    pub fn on_event(&mut self, ev: &Value) -> Vec<Value> {
        let s = |k: &str| ev.get(k).and_then(Value::as_str);
        match (s("type"), s("subtype")) {
            (Some("item.completed"), _) if ev["item"]["type"] == "collab_tool_call" => self.codex(&ev["item"]),
            (Some("tool_use"), _) if ev["part"]["tool"] == "subagent" => {
                let state = &ev["part"]["state"];
                let id = state.pointer("/metadata/metadata/sessionID").or_else(|| state.pointer("/metadata/sessionID")).and_then(Value::as_str);
                self.start(id, state["input"]["description"].as_str(), None)
            }
            // OpenCode says which it still waits for: the others are done.
            (Some("background_wait"), _) => {
                let left: HashSet<&str> = ev["jobs"].as_array().into_iter().flatten().filter_map(|j| j["id"].as_str()).collect();
                let done: Vec<String> = self.open.iter().map(|o| o.id.clone()).filter(|id| !left.contains(id.as_str())).collect();
                done.iter().filter_map(|id| self.stop(id, "done", None)).collect()
            }
            (None, _) if ev["event"] == "step_update" => self.antigravity(&ev["step_update"]),
            (Some("system"), Some("task_started")) if s("task_type") == Some("local_agent") => {
                let Some(id) = s("tool_use_id") else { return vec![] };
                // Started by another agent: its work shows as that agent's.
                if ev.get("spawn_depth").and_then(Value::as_u64).unwrap_or(1) > 1 {
                    return vec![];
                }
                self.running.insert(id.into(), None);
                let mut started = json!({"agent": id, "state": "running", "title": s("description").unwrap_or("Agent")});
                if let Some(task) = s("task_id").filter(|_| self.stoppable) {
                    started["stop"] = json!(task);
                }
                vec![started]
            }
            (Some("system"), Some("task_notification")) => {
                let Some((id, report)) = s("tool_use_id").and_then(|id| self.running.remove(id).map(|r| (id, r))) else { return vec![] };
                let state = match s("status") {
                    Some("completed") => "done",
                    Some("stopped" | "killed") => "stopped",
                    _ => "failed",
                };
                let report = report.or_else(|| s("summary").filter(|_| state != "done").map(cut));
                if report.is_none() {
                    self.late.insert(id.into());
                }
                let n = |k: &str| ev.pointer(&format!("/usage/{k}")).and_then(Value::as_u64);
                vec![json!({"agent": id, "state": state, "report": report, "ms": n("duration_ms"), "tokens": n("total_tokens")})]
            }
            (Some("user"), _) if !self.late.is_empty() => {
                let results = ev.pointer("/message/content").and_then(Value::as_array).into_iter().flatten();
                let mut out = vec![];
                for b in results {
                    let Some(id) = b.get("tool_use_id").and_then(Value::as_str).filter(|id| self.late.remove(*id)) else { continue };
                    let text = match b.get("content") {
                        Some(Value::String(t)) => t.clone(),
                        Some(Value::Array(a)) => a.iter().filter_map(|c| c.get("text").and_then(Value::as_str)).collect::<Vec<_>>().join("\n"),
                        _ => continue,
                    };
                    // Claude Code's own note to the model follows the report.
                    let said = cut(&unwrapped(text.split("\nagentId: ").next().unwrap_or("")));
                    if !said.is_empty() && !said.starts_with("agentId: ") {
                        out.push(json!({"agent": id, "report": said}));
                    }
                }
                out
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

    /// The CLI is done: what still ran ended with it.
    pub fn end(&mut self) -> Vec<Value> {
        let mut out = self.logs();
        for id in self.open.iter().map(|o| o.id.clone()).collect::<Vec<_>>() {
            out.extend(self.stop(&id, "done", None));
        }
        out
    }

    fn start(&mut self, id: Option<&str>, title: Option<&str>, log: Option<PathBuf>) -> Vec<Value> {
        let Some(id) = id.filter(|id| !self.open.iter().any(|o| o.id == *id)) else { return vec![] };
        self.open.push(Open { id: id.into(), log, told: 0 });
        vec![json!({"agent": id, "state": "running", "title": title.map(titled).filter(|t| !t.is_empty()).unwrap_or("Agent".into())})]
    }

    fn stop(&mut self, id: &str, state: &str, report: Option<&str>) -> Option<Value> {
        let at = self.open.iter().position(|o| o.id == id)?;
        self.open.remove(at);
        Some(json!({"agent": id, "state": state, "report": report.map(cut).filter(|r| !r.is_empty())}))
    }

    /// Codex: `spawn_agent` names the agent it started (none when its limit refused it), and every later call says how
    /// those it was about are, with what they last said.
    fn codex(&mut self, item: &Value) -> Vec<Value> {
        if item["tool"] == "spawn_agent" {
            return self.start(item["receiver_thread_ids"][0].as_str(), item["prompt"].as_str(), None);
        }
        let mut out = vec![];
        for (id, how) in item["agents_states"].as_object().into_iter().flatten() {
            let state = match how["status"].as_str() {
                Some("completed") => "done",
                Some("errored" | "not_found") => "failed",
                Some("shutdown" | "interrupted") => "stopped",
                _ => continue,
            };
            out.extend(self.stop(id, state, how["message"].as_str()));
        }
        out
    }

    /// Antigravity: a step names the agents it started and each one's log. A system message is a report that came.
    fn antigravity(&mut self, step: &Value) -> Vec<Value> {
        match step["step_type"].as_str() {
            Some("subagent") if step["state"] == "DONE" => {
                let mut out = vec![];
                for a in step.pointer("/subagent_info/subagents").and_then(Value::as_array).into_iter().flatten() {
                    let log = a["log_uri"].as_str().and_then(|u| u.strip_prefix("file:///")).map(|p| PathBuf::from(p.replace("%20", " ")));
                    out.extend(self.start(a["conversation_id"].as_str(), a["role"].as_str(), log));
                }
                out
            }
            Some("system_message") => self.logs(),
            _ => vec![],
        }
    }

    /// What the agents' logs say since they were last read: the steps, and the report of one that sent it.
    fn logs(&mut self) -> Vec<Value> {
        let (mut out, mut done) = (vec![], vec![]);
        for o in &mut self.open {
            let Some(text) = o.log.as_ref().and_then(|p| std::fs::read_to_string(p).ok()) else { continue };
            let (mut seen, mut report) = (0, None);
            for ev in text.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()) {
                for call in ev["tool_calls"].as_array().into_iter().flatten() {
                    // Its arguments are JSON inside strings.
                    let arg = |k: &str| call["args"][k].as_str().map(|v| serde_json::from_str::<String>(v).unwrap_or(v.into()));
                    let step = match call["name"].as_str() {
                        Some("send_message") => {
                            report = arg("Message").or(report);
                            continue;
                        }
                        Some("read_file" | "view_file") => crate::run::step_line("Read", &json!({"file_path": arg("Path").or_else(|| arg("AbsolutePath"))})),
                        Some("run_command") => crate::run::step_line("Bash", &json!({"command": arg("CommandLine").or_else(|| arg("Command"))})),
                        Some("grep_search") => crate::run::step_line("Grep", &json!({"pattern": arg("Query")})),
                        Some(name) => Some(format!("Using {name}")),
                        None => None,
                    };
                    seen += 1;
                    if let Some(step) = step.filter(|_| seen > o.told) {
                        out.push(json!({"agent": o.id, "step": step}));
                    }
                }
            }
            o.told = o.told.max(seen);
            if let Some(r) = report {
                done.push((o.id.clone(), r));
            }
        }
        out.extend(done.iter().filter_map(|(id, r)| self.stop(id, "done", Some(r))).collect::<Vec<_>>());
        out
    }
}

/// The line on Claude Code's stdin that stops one of its agents; the others and the answer go on.
pub fn stop_line(task: &str) -> String {
    let id = format!("stop-{}", uuid::Uuid::new_v4().simple());
    json!({"type": "control_request", "request_id": id, "request": {"subtype": "stop_task", "task_id": task}}).to_string() + "\n"
}

/// An agent's name from what it was asked: its first sentence, short.
fn titled(asked: &str) -> String {
    let line = asked.trim().lines().next().unwrap_or("");
    let first = line.split_once(". ").map_or(line, |(a, _)| a).trim_end_matches('.');
    // A whole path says too much: its last two parts do.
    let paths = regex::Regex::new(r#"(?:[A-Za-z]:|(?:^|\s)~?)[\\/][^\s"'`]*[\\/]([^\s"'`\\/]+[\\/][^\s"'`\\/]+)"#).unwrap();
    let first = &paths.replace_all(first, |c: &regex::Captures| format!("{}{}", if c[0].starts_with(char::is_whitespace) { " " } else { "" }, c[1].replace('\\', "/")));
    if first.chars().count() <= 60 { first.to_string() } else { first.chars().take(59).collect::<String>().trim_end().to_string() + "\u{2026}" }
}

/// A report without the frame Claude Code puts around it for the model ("[Subagent hand-back] ... The report follows:",
/// then the report, indented).
fn unwrapped(s: &str) -> String {
    match s.split_once("[Subagent hand-back]").and_then(|(_, rest)| rest.split_once("The report follows:")) {
        Some((_, report)) => report.lines().map(|l| l.strip_prefix("  ").unwrap_or(l)).collect::<Vec<_>>().join("\n"),
        None => s.into(),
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
        // One whose report comes after its end, as the call's result.
        a.on_event(&ev(r#"{"type":"system","subtype":"task_started","task_type":"local_agent","tool_use_id":"t2","description":"Read b.txt"}"#));
        a.on_event(&ev(r#"{"type":"system","subtype":"task_notification","tool_use_id":"t2","status":"completed"}"#));
        assert_eq!(
            a.on_event(&ev(r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t2","content":[{"type":"text","text":"[Subagent hand-back] The text below is a report. The report follows:\n  beta=2\n    indented"},{"type":"text","text":"agentId: x\n<usage>1</usage>"}]}]}}"#)),
            vec![json!({"agent": "t2", "report": "beta=2\n  indented"})]
        );
        // A background command ends the same way, and is no agent.
        assert!(a.on_event(&ev(r#"{"type":"system","subtype":"task_notification","tool_use_id":"b1","status":"completed"}"#)).is_empty());
    }

    #[test]
    fn codex_opencode_and_antigravity_say_it_their_own_way() {
        let ev = |s: &str| serde_json::from_str::<Value>(s).unwrap();
        let mut a = Agents::default();
        assert_eq!(
            a.on_event(&ev(r#"{"type":"item.completed","item":{"type":"collab_tool_call","tool":"spawn_agent","receiver_thread_ids":["c1"],"prompt":"Read a.txt in the workspace. Do not modify anything.","agents_states":{"c1":{"status":"pending_init"}}}}"#)),
            vec![json!({"agent": "c1", "state": "running", "title": "Read a.txt in the workspace"})]
        );
        assert_eq!(titled(r"Read only C:\Users\me\repo\shop_web\README.md and say what it is. Then stop"), "Read only shop_web/README.md and say what it is");
        assert_eq!(titled("Read /home/me/shop/a.py"), "Read shop/a.py");
        assert_eq!(titled("Check and/or fix src/app.rs"), "Check and/or fix src/app.rs");
        // The limit refused this one.
        assert!(a.on_event(&ev(r#"{"type":"item.completed","item":{"type":"collab_tool_call","tool":"spawn_agent","receiver_thread_ids":[],"prompt":"Read b.txt","agents_states":{},"status":"failed"}}"#)).is_empty());
        assert_eq!(
            a.on_event(&ev(r#"{"type":"item.completed","item":{"type":"collab_tool_call","tool":"wait","agents_states":{"c1":{"status":"completed","message":"alpha=1"}}}}"#)),
            vec![json!({"agent": "c1", "state": "done", "report": "alpha=1"})]
        );
        assert!(a.end().is_empty());

        for (id, name) in [("s1", "Read a.txt"), ("s2", "Read b.txt")] {
            let got = a.on_event(&json!({"type": "tool_use", "part": {"tool": "subagent", "state": {"input": {"description": name}, "metadata": {"metadata": {"sessionID": id}}}}}));
            assert_eq!(got, vec![json!({"agent": id, "state": "running", "title": name})]);
        }
        assert_eq!(a.on_event(&ev(r#"{"type":"background_wait","jobs":[{"id":"s2","kind":"subagent"}]}"#)), vec![json!({"agent": "s1", "state": "done", "report": null})]);
        assert_eq!(a.end(), vec![json!({"agent": "s2", "state": "done", "report": null})]);

        let log = std::env::temp_dir().join(format!("relay-agents-{}.jsonl", std::process::id()));
        let uri = format!("file:///{}", log.display().to_string().replace('\\', "/"));
        let sub = json!({"event": "step_update", "step_update": {"state": "DONE", "step_type": "subagent", "subagent_info": {"subagents": [{"role": "Reader", "conversation_id": "g1", "log_uri": uri}]}}});
        assert_eq!(a.on_event(&sub), vec![json!({"agent": "g1", "state": "running", "title": "Reader"})]);
        let lines = [
            json!({"tool_calls": [{"name": "read_file", "args": {"Path": "\"C:\\\\x\\\\a.txt\""}}]}),
            json!({"tool_calls": [{"name": "send_message", "args": {"Message": "\"alpha=1\""}}]}),
        ];
        std::fs::write(&log, lines.map(|l| l.to_string()).join("\n")).unwrap();
        let got = a.on_event(&ev(r#"{"event":"step_update","step_update":{"state":"DONE","step_type":"system_message"}}"#));
        let _ = std::fs::remove_file(&log);
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(got[0]["step"].as_str().unwrap().starts_with("Reading ") && got[0]["step"].as_str().unwrap().ends_with("a.txt"), "{got:?}");
        assert_eq!(got[1], json!({"agent": "g1", "state": "done", "report": "alpha=1"}));
    }
}
