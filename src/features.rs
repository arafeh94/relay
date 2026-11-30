//! Attachments and structured output (filled in R3).

use crate::app::Target;
use crate::perms::ModeChoice;
use crate::provider::Provider;
use crate::run::Outcome;
use crate::tools::{Attachment, RelayServer};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub struct Prepared {
    pub attachments: Vec<Attachment>,
    pub schema: Option<Value>,
}

impl Prepared {
    pub fn new(attachments: Vec<Attachment>, schema: Option<Value>) -> Result<Prepared, String> {
        if !attachments.is_empty() || schema.is_some() {
            return Err("attachments and schema arrive in R3".into());
        }
        Ok(Prepared { attachments, schema })
    }
    pub fn none() -> Prepared {
        Prepared { attachments: vec![], schema: None }
    }
    pub fn supports(&self, _p: &Provider) -> Result<(), String> {
        Ok(())
    }
    /// Adjust prompt/args/vars for this provider; returns (prompt, extra stdin blocks).
    pub fn apply(
        &self,
        _p: &Provider,
        prompt: &str,
        _work: &Path,
        _section: &mut Vec<String>,
        _vars: &mut Vec<(String, String)>,
    ) -> Result<(String, Vec<Value>), String> {
        Ok((prompt.to_string(), vec![]))
    }
}

pub fn strip_fences(s: &str) -> String {
    let t = s.trim();
    if let Some(rest) = t.strip_prefix("```") {
        let rest = rest.split_once('\n').map(|(_, r)| r).unwrap_or(rest);
        return rest.trim_end().trim_end_matches("```").trim().to_string();
    }
    t.to_string()
}

impl RelayServer {
    pub async fn schema_loop(&self, t: &Target, choice: &ModeChoice, prompt: &str, cwd: PathBuf, prep: &Prepared) -> Outcome {
        self.one_shot(t, choice, prompt.to_string(), cwd, None, prep).await
    }
}
