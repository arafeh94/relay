//! The shell commands the asked model runs itself, once they take long enough for its CLI to follow them as tasks of
//! their own (Claude Code, after about three seconds): each can be stopped alone, and the model goes on without it.

use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Default)]
pub struct Commands {
    /// Asked for, by the tool call: the step it was told as.
    asked: HashMap<String, String>,
    running: HashSet<String>,
}

impl Commands {
    /// What this event says about the commands, as `{"command": id, "state": ...}`: "running" with its `step` (the same
    /// words as the step before it), `stop` (what its CLI calls it) and `log` (the file its output goes to while it runs,
    /// when there is one), then "done", "failed" or "stopped". An agent's commands are the agent's: it is stopped whole.
    pub fn on_event(
        &mut self,
        ev: &Value,
        session: Option<&str>,
        stoppable: bool,
    ) -> Option<Value> {
        if !stoppable {
            return None;
        }
        let s = |k: &str| ev.get(k).and_then(Value::as_str);
        match (s("type"), s("subtype")) {
            (Some("assistant"), _) if ev.get("parent_tool_use_id").is_none_or(Value::is_null) => {
                for b in ev
                    .pointer("/message/content")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let shell = b["type"] == "tool_use"
                        && matches!(b["name"].as_str(), Some("Bash" | "PowerShell"));
                    if let (true, Some(id), Some(step)) = (
                        shell,
                        b["id"].as_str(),
                        crate::run::step_line(b["name"].as_str().unwrap_or(""), &b["input"]),
                    ) {
                        self.asked.insert(id.into(), step);
                    }
                }
                None
            }
            (Some("system"), Some("task_started")) => {
                let (id, task) = (s("tool_use_id")?, s("task_id")?);
                let step = self.asked.get(id)?;
                self.running.insert(id.into());
                let log = session.and_then(|x| log_of(&std::env::temp_dir(), x, task));
                Some(
                    json!({"command": id, "state": "running", "step": step, "stop": task, "log": log}),
                )
            }
            (Some("system"), Some("task_notification")) => {
                let id = s("tool_use_id").filter(|id| self.running.contains(*id))?;
                self.running.remove(id);
                self.asked.remove(id);
                let state = match s("status") {
                    Some("completed") => "done",
                    Some("stopped" | "killed") => "stopped",
                    _ => "failed",
                };
                Some(json!({"command": id, "state": state}))
            }
            // One that was over before it was followed.
            (Some("user"), _) => {
                for b in ev
                    .pointer("/message/content")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    if let Some(id) = b["tool_use_id"]
                        .as_str()
                        .filter(|id| !self.running.contains(*id))
                    {
                        self.asked.remove(id);
                    }
                }
                None
            }
            _ => None,
        }
    }
}

/// Claude Code writes a command's output to `<temp>/claude/<folder>/<session>/tasks/<task>.output` while it runs.
fn log_of(temp: &Path, session: &str, task: &str) -> Option<PathBuf> {
    let plain = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    };
    if !plain(session) || !plain(task) {
        return None;
    }
    let folders = std::fs::read_dir(temp.join("claude")).ok()?;
    folders
        .flatten()
        .map(|f| {
            f.path()
                .join(session)
                .join("tasks")
                .join(format!("{task}.output"))
        })
        .find(|f| f.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(s: &str) -> Value {
        serde_json::from_str(s).unwrap()
    }

    const ASKED: &str = r#"{"type":"assistant","parent_tool_use_id":null,"message":{"content":[{"type":"tool_use","id":"c1","name":"Bash","input":{"command":"sleep 90"}}]}}"#;
    const STARTED: &str = r#"{"type":"system","subtype":"task_started","task_type":"local_bash","task_id":"b1","tool_use_id":"c1"}"#;

    #[test]
    fn a_long_command_is_followed_from_its_start_to_its_end() {
        for (status, state) in [
            ("completed", "done"),
            ("stopped", "stopped"),
            ("killed", "stopped"),
            ("failed", "failed"),
        ] {
            let mut c = Commands::default();
            assert_eq!(c.on_event(&ev(ASKED), None, true), None);
            assert_eq!(
                c.on_event(&ev(STARTED), None, true),
                Some(
                    json!({"command": "c1", "state": "running", "step": "Running sleep 90", "stop": "b1", "log": null})
                )
            );
            // Moved to the background: its call has a result, and it runs on.
            assert_eq!(c.on_event(&ev(r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"c1"}]}}"#), None, true), None);
            let end = format!(
                r#"{{"type":"system","subtype":"task_notification","tool_use_id":"c1","task_id":"b1","status":"{status}"}}"#
            );
            assert_eq!(
                c.on_event(&ev(&end), None, true),
                Some(json!({"command": "c1", "state": state}))
            );
            assert_eq!(c.on_event(&ev(&end), None, true), None, "once");
        }
    }

    #[test]
    fn only_the_models_own_commands_that_can_be_stopped() {
        let mut c = Commands::default();
        c.on_event(&ev(&ASKED.replace("null", r#""a1""#)), None, true);
        assert_eq!(c.on_event(&ev(STARTED), None, true), None, "an agent's");
        c.on_event(&ev(&ASKED.replace("Bash", "Agent")), None, true);
        assert_eq!(c.on_event(&ev(STARTED), None, true), None, "not a command");
        c.on_event(&ev(ASKED), None, false);
        assert_eq!(
            c.on_event(&ev(STARTED), None, false),
            None,
            "its CLI doesn't hear us"
        );
    }

    #[test]
    fn its_output_file_is_found_by_session_and_task() {
        let temp = std::env::temp_dir().join(format!("relay-commands-{}", uuid::Uuid::new_v4()));
        let dir = temp.join("claude").join("abc").join("s-1").join("tasks");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("b1.output"), "").unwrap();
        assert_eq!(log_of(&temp, "s-1", "b1"), Some(dir.join("b1.output")));
        assert_eq!(log_of(&temp, "s-1", "b2"), None);
        assert_eq!(log_of(&temp, "..", "b1"), None);
        let _ = std::fs::remove_dir_all(&temp);
    }
}
