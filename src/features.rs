//! Attachments (images and files by path) and structured output (JSON Schema).

use crate::app::Target;
use crate::perms::ModeChoice;
use crate::provider::Provider;
use crate::run::{FailKind, Outcome};
use crate::tools::{Attachment, RelayServer};
use base64::Engine;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const MAX_INLINE: u64 = 256 * 1024;
const MAX_IMAGE: u64 = 20 * 1024 * 1024;
pub const SCHEMA_RETRIES: usize = 2;
/// Claude Code takes a schema'd answer through its StructuredOutput tool. Asked to "answer as JSON", a model often
/// writes the JSON as text first and is then told to call the tool: the whole conversation sent a second time.
pub const STRUCTURED_NOTE: &str =
    "\n\nGive the answer by calling the StructuredOutput tool, once, as your last step. Never write the JSON as text.";

pub struct Prepared {
    pub images: Vec<PathBuf>,
    pub files: Vec<PathBuf>,
    pub schema: Option<Value>,
}

fn media_type(p: &Path) -> Option<&'static str> {
    match p.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

impl Prepared {
    pub fn new(attachments: Vec<Attachment>, schema: Option<Value>) -> Result<Prepared, String> {
        let mut images = vec![];
        let mut files = vec![];
        for a in attachments {
            let p = PathBuf::from(&a.path);
            let md = std::fs::metadata(&p).map_err(|e| format!("attachment {}: {e}", a.path))?;
            if !md.is_file() {
                return Err(format!("attachment {} is not a file", a.path));
            }
            if media_type(&p).is_some() {
                if md.len() > MAX_IMAGE {
                    return Err(format!("image {} is over 20 MB", a.path));
                }
                images.push(p);
            } else {
                files.push(p);
            }
        }
        if let Some(s) = &schema {
            jsonschema::validator_for(s).map_err(|e| format!("schema is not a valid JSON Schema: {e}"))?;
        }
        Ok(Prepared { images, files, schema })
    }

    pub fn none() -> Prepared {
        Prepared { images: vec![], files: vec![], schema: None }
    }

    fn image_mode(p: &Provider) -> Option<&str> {
        if p.is_builtin_runner() {
            return Some("ollama");
        }
        p.attach.as_ref().and_then(|a| a.images.as_deref())
    }

    /// Can this provider take these attachments? (Routes skip it if not.)
    pub fn supports(&self, p: &Provider) -> Result<(), String> {
        if !self.images.is_empty() {
            match Self::image_mode(p) {
                Some("stdin-jsonl") if p.prompt == crate::provider::PromptMode::StdinJsonl => {}
                Some("args") | Some("ollama") => {}
                _ => return Err(format!("images are not supported by {}", p.name)),
            }
        }
        if !self.files.is_empty() {
            if let Some(a) = &p.attach {
                if a.files.as_deref() == Some("args") && a.file_args.is_empty() {
                    return Err(format!("{}: [attach] files = \"args\" but no file_args", p.name));
                }
            }
        }
        Ok(())
    }

    pub fn structured_spec(&self, p: &Provider) -> Option<String> {
        self.schema.as_ref()?;
        p.schema.as_ref().and_then(|s| s.result.clone())
    }

    fn native_schema(&self, p: &Provider) -> bool {
        self.schema.is_some() && (p.is_builtin_runner() || p.schema.as_ref().is_some_and(|s| !s.args.is_empty()))
    }

    /// Adjust prompt, args and vars for this provider. Returns (prompt, stdin blocks).
    pub fn apply(
        &self,
        p: &Provider,
        prompt: &str,
        work: &Path,
        section: &mut Vec<String>,
        vars: &mut Vec<(String, String)>,
    ) -> Result<(String, Vec<Value>), String> {
        let mut prompt = prompt.to_string();
        let mut blocks = vec![];
        let file_mode = p.attach.as_ref().and_then(|a| a.files.as_deref()).unwrap_or("inline");
        for f in &self.files {
            if file_mode == "args" {
                let a = p.attach.as_ref().unwrap();
                for x in &a.file_args {
                    section.push(x.replace("{path}", &f.to_string_lossy()));
                }
                continue;
            }
            let md = std::fs::metadata(f).map_err(|e| e.to_string())?;
            if md.len() > MAX_INLINE {
                return Err(format!("{} is too big to inline ({} KB > 256 KB)", f.display(), md.len() / 1024));
            }
            let bytes = std::fs::read(f).map_err(|e| e.to_string())?;
            let text = String::from_utf8(bytes).map_err(|_| format!("{} is not a text file; only text files can be inlined", f.display()))?;
            prompt.push_str(&format!("\n\n--- file: {} ---\n{}\n--- end of file ---", f.display(), text));
        }
        for img in &self.images {
            match Self::image_mode(p) {
                Some("args") => {
                    let a = p.attach.as_ref().unwrap();
                    let args = if a.image_args.is_empty() { vec!["{path}".to_string()] } else { a.image_args.clone() };
                    for x in args {
                        section.push(x.replace("{path}", &img.to_string_lossy()));
                    }
                }
                _ => {
                    let data = base64::engine::general_purpose::STANDARD.encode(std::fs::read(img).map_err(|e| e.to_string())?);
                    blocks.push(json!({"type": "image", "source": {"type": "base64", "media_type": media_type(img).unwrap_or("image/png"), "data": data}}));
                }
            }
        }
        if let Some(schema) = &self.schema {
            let compact = schema.to_string();
            vars.push(("schema_json".into(), compact.clone()));
            if self.native_schema(p) {
                if let Some(s) = &p.schema {
                    if s.args.iter().any(|a| crate::template::has_placeholder(a, "schema_file")) {
                        // For CLIs that take the schema as a file (Codex --output-schema).
                        let f = work.join("schema.json");
                        std::fs::create_dir_all(work)
                            .and_then(|_| std::fs::write(&f, if s.strict { strict(schema).to_string() } else { compact.clone() }))
                            .map_err(|e| format!("can't write the schema file: {e}"))?;
                        vars.push(("schema_file".into(), f.to_string_lossy().into_owned()));
                    }
                    section.extend(s.args.iter().cloned());
                    if s.args.iter().any(|a| a == "--json-schema") {
                        prompt.push_str(STRUCTURED_NOTE);
                    }
                }
            } else {
                prompt.push_str(&format!(
                    "\n\nReply with only one JSON value that matches this JSON Schema. No prose, no code fences.\nSchema: {compact}"
                ));
            }
        }
        Ok((prompt, blocks))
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

/// The JSON an outcome carries: native structured output, else the answer parsed.
pub fn json_of(o: &Outcome) -> Result<Value, String> {
    if let Some(v) = &o.structured {
        return Ok(v.clone());
    }
    serde_json::from_str(&strip_fences(&o.answer)).map_err(|e| format!("the answer is not JSON ({e})"))
}

/// The answer's JSON, if it matches the schema. An optional property left null counts as left out.
pub fn checked(schema: &Value, o: &Outcome) -> Result<Value, String> {
    let mut v = json_of(o)?;
    drop_nulls(schema, &mut v);
    validate(schema, &v).map(|_| v)
}

fn required(schema: &Value, name: &str) -> bool {
    schema["required"].as_array().is_some_and(|r| r.iter().any(|x| x == name))
}

fn takes_null(schema: &Value) -> bool {
    match &schema["type"] {
        Value::String(t) => t == "null",
        Value::Array(ts) => ts.iter().any(|t| t == "null"),
        _ => true, // it doesn't say: null may mean something
    }
}

fn drop_nulls(schema: &Value, v: &mut Value) {
    match v {
        Value::Object(o) => {
            let Some(props) = schema["properties"].as_object() else { return };
            o.retain(|k, v| !v.is_null() || required(schema, k) || props.get(k).is_none_or(takes_null));
            for (k, v) in o.iter_mut() {
                if let Some(s) = props.get(k) {
                    drop_nulls(s, v);
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|v| drop_nulls(&schema["items"], v)),
        _ => {}
    }
}

/// The schema as OpenAI's strict mode takes it: objects have no other properties and require all of theirs, and one
/// that was optional may be null.
fn strict(schema: &Value) -> Value {
    let mut out = schema.clone();
    if let Some(props) = schema["properties"].as_object() {
        let props = props.iter().map(|(k, s)| {
            let s = strict(s);
            let s = if required(schema, k) || (takes_null(&s) && !s["type"].is_null()) { s } else { json!({"anyOf": [s, {"type": "null"}]}) };
            (k.clone(), s)
        });
        let props: serde_json::Map<String, Value> = props.collect();
        out["required"] = props.keys().cloned().collect();
        out["properties"] = Value::Object(props);
        out["additionalProperties"] = json!(false);
    }
    if schema["items"].is_object() {
        out["items"] = strict(&schema["items"]);
    }
    out
}

pub fn validate(schema: &Value, v: &Value) -> Result<(), String> {
    let val = jsonschema::validator_for(schema).map_err(|e| e.to_string())?;
    let errs: Vec<String> = val.iter_errors(v).map(|e| format!("{} at {}", e, e.instance_path())).take(5).collect();
    if errs.is_empty() { Ok(()) } else { Err(errs.join("; ")) }
}

/// Two counts that may each be unknown.
fn add(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    if a.is_none() && b.is_none() { None } else { Some(a.unwrap_or(0) + b.unwrap_or(0)) }
}

impl RelayServer {
    /// One call; with a schema, validate and retry up to 2 times with the error.
    pub async fn schema_loop(&self, t: &Target, choice: &ModeChoice, prompt: &str, cwd: PathBuf, prep: &Prepared, live: crate::run::Live) -> Outcome {
        let mut out = self.one_shot(t, choice, prompt.to_string(), cwd.clone(), None, prep, live.clone()).await;
        let Some(schema) = &prep.schema else { return out };
        let mut attempt = 0;
        loop {
            if !out.ok() {
                return out;
            }
            let err = match checked(schema, &out) {
                Ok(v) => {
                    out.structured = Some(v.clone());
                    out.answer = v.to_string();
                    return out;
                }
                Err(e) => e,
            };
            if attempt >= SCHEMA_RETRIES {
                let tokens = (out.tokens_in, out.tokens_out);
                let mut f = Outcome::fail(FailKind::Error, format!("schema_invalid after {} retries: {err}", SCHEMA_RETRIES));
                f.tokens_in = tokens.0;
                f.tokens_out = tokens.1;
                f.calls = out.calls;
                f.tokens_cached = out.tokens_cached;
                f.answer = out.answer;
                f.any_output = true;
                f.tool_seen = true; // don't fall back: the provider answered, just badly
                return f;
            }
            attempt += 1;
            let retry = format!(
                "{prompt}\n\nYour previous answer was:\n{}\n\nIt did not match the schema: {err}\nReply again with only the corrected JSON.",
                out.answer.chars().take(4000).collect::<String>()
            );
            let (tin, tout) = (out.tokens_in, out.tokens_out);
            let (calls, cached) = (out.calls, out.tokens_cached);
            out = self.one_shot(t, choice, retry, cwd.clone(), None, prep, live.clone()).await;
            out.tokens_in += tin;
            out.tokens_out += tout;
            out.calls = add(out.calls, calls);
            out.tokens_cached = add(out.tokens_cached, cached);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_strict_schema_asks_for_everything_and_takes_null_for_the_optional() {
        let schema = json!({"type": "object", "properties": {"answer": {"type": "string"}, "next": {"type": "array", "items": {"type": "object", "properties": {"title": {"type": "string"}, "why": {"type": "string"}}, "required": ["title"]}}}, "required": ["answer"]});
        let s = strict(&schema);
        assert_eq!(s["required"], json!(["answer", "next"]));
        assert_eq!(s["additionalProperties"], false);
        assert_eq!(s["properties"]["answer"], json!({"type": "string"}));
        let item = &s["properties"]["next"]["anyOf"][0]["items"];
        assert_eq!((&item["additionalProperties"], &item["required"]), (&json!(false), &json!(["title", "why"])));
        let said = |v: Value| Outcome { answer: v.to_string(), ..Default::default() };
        assert_eq!(checked(&schema, &said(json!({"answer": "a", "next": null}))), Ok(json!({"answer": "a"})));
        assert_eq!(checked(&schema, &said(json!({"answer": "a", "next": [{"title": "t", "why": null}]}))), Ok(json!({"answer": "a", "next": [{"title": "t"}]})));
        assert!(checked(&schema, &said(json!({"answer": null}))).is_err());
    }
}
