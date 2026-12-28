//! Attachments (images and files by path) and structured output (JSON Schema).

use crate::app::Target;
use crate::perms::ModeChoice;
use crate::provider::{Mode, Provider};
use crate::run::{FailKind, Outcome};
use crate::tools::{Attachment, RelayServer};
use base64::Engine;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const MAX_INLINE: u64 = 256 * 1024;
const MAX_IMAGE: u64 = 20 * 1024 * 1024;
/// Pictures sent as data: how many, how big each and all together ([`crate::server::MAX_BODY`] has room for them).
const MAX_SENT: usize = 5;
const MAX_SENT_IMAGE: usize = 5 * 1024 * 1024;
const MAX_SENT_ALL: usize = 10 * 1024 * 1024;
pub const SCHEMA_RETRIES: usize = 2;
/// In mode "answer": whoever counts the questions of a stranger counts one.
const ANSWER_RETRIES: usize = 1;
/// Claude Code takes a schema'd answer through its StructuredOutput tool. Asked to "answer as JSON", a model often
/// writes the JSON as text first and is then told to call the tool: the whole conversation sent a second time.
pub const STRUCTURED_NOTE: &str =
    "\n\nGive the answer by calling the StructuredOutput tool, once, as your last step. Never write the JSON as text.";

pub struct Prepared {
    pub images: Vec<PathBuf>,
    /// Pictures sent as data: file extension, media type, bytes.
    pub sent: Vec<(&'static str, &'static str, Vec<u8>)>,
    pub files: Vec<PathBuf>,
    pub schema: Option<Value>,
    /// What the caller of an ask brings; a task's is kept with it.
    pub own: crate::brought::Own,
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

fn image_block(media: &str, bytes: &[u8]) -> Value {
    json!({"type": "image", "source": {"type": "base64", "media_type": media, "data": base64::engine::general_purpose::STANDARD.encode(bytes)}})
}

/// A picture sent as data, if it is what it says it is.
fn sent_image(data: &str, media: Option<&str>) -> Result<(&'static str, &'static str, Vec<u8>), String> {
    let kinds = [("png", "image/png"), ("jpg", "image/jpeg"), ("gif", "image/gif"), ("webp", "image/webp")];
    let (ext, media) = kinds.into_iter().find(|(_, m)| media == Some(m)).ok_or("an attachment's `data` needs `media_type`: image/png, image/jpeg, image/gif or image/webp")?;
    if data.len() > MAX_SENT_IMAGE.div_ceil(3) * 4 {
        return Err("a picture is over 5 MB".into());
    }
    let bytes = base64::engine::general_purpose::STANDARD.decode(data).map_err(|e| format!("an attachment's `data` is not base64: {e}"))?;
    let is = match ext {
        "png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "jpg" => bytes.starts_with(b"\xff\xd8\xff"),
        "gif" => bytes.starts_with(b"GIF8"),
        _ => bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"),
    };
    if is { Ok((ext, media, bytes)) } else { Err(format!("an attachment's `data` is not {media}")) }
}

impl Prepared {
    pub fn new(attachments: Vec<Attachment>, schema: Option<Value>) -> Result<Prepared, String> {
        let mut images = vec![];
        let mut files = vec![];
        let mut sent = vec![];
        for a in attachments {
            let path = match (a.path, a.data) {
                (Some(p), None) => p,
                (None, Some(d)) => {
                    sent.push(sent_image(&d, a.media_type.as_deref())?);
                    if sent.len() > MAX_SENT || sent.iter().map(|(_, _, b)| b.len()).sum::<usize>() > MAX_SENT_ALL {
                        return Err(format!("too many pictures: at most {MAX_SENT}, and 10 MB together"));
                    }
                    continue;
                }
                _ => return Err("an attachment needs `path`, or `data` and `media_type`".into()),
            };
            let p = PathBuf::from(&path);
            let md = std::fs::metadata(&p).map_err(|e| format!("attachment {path}: {e}"))?;
            if !md.is_file() {
                return Err(format!("attachment {path} is not a file"));
            }
            if media_type(&p).is_some() {
                if md.len() > MAX_IMAGE {
                    return Err(format!("image {path} is over 20 MB"));
                }
                images.push(p);
            } else {
                files.push(p);
            }
        }
        if let Some(s) = &schema {
            jsonschema::validator_for(s).map_err(|e| format!("schema is not a valid JSON Schema: {e}"))?;
        }
        Ok(Prepared { images, sent, files, schema, own: Default::default() })
    }

    pub fn none() -> Prepared {
        Prepared { images: vec![], sent: vec![], files: vec![], schema: None, own: Default::default() }
    }

    fn image_mode(p: &Provider) -> Option<&str> {
        if p.is_builtin_runner() {
            return Some("ollama");
        }
        p.attach.as_ref().and_then(|a| a.images.as_deref())
    }

    /// In mode "answer" a CLI that opens the pictures itself runs in the call's folder: it tells the model their path, and
    /// so that is only a name.
    pub fn in_work(&self, p: &Provider) -> bool {
        p.only_answers && Self::image_mode(p) == Some("args") && !(self.images.is_empty() && self.sent.is_empty())
    }

    /// Can this provider take these attachments? (Routes skip it if not.)
    pub fn supports(&self, p: &Provider) -> Result<(), String> {
        if !self.images.is_empty() || !self.sent.is_empty() {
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
        let by_path = Self::image_mode(p) == Some("args");
        let mut images = self.images.clone();
        for (i, (ext, media, bytes)) in self.sent.iter().enumerate() {
            if by_path {
                // For CLIs that open the picture themselves: a file that goes with the call's folder.
                let f = work.join(format!("picture-{}.{ext}", i + 1));
                std::fs::create_dir_all(work).and_then(|_| std::fs::write(&f, bytes)).map_err(|e| format!("can't write a picture: {e}"))?;
                images.push(f);
            } else {
                blocks.push(image_block(media, bytes));
            }
        }
        if self.in_work(p) {
            for (i, f) in images.iter_mut().enumerate() {
                let name = if f.starts_with(work) {
                    f.file_name().unwrap_or_default().into()
                } else {
                    let name = PathBuf::from(format!("attached-{}", i + 1)).with_extension(f.extension().unwrap_or_default());
                    std::fs::create_dir_all(work).and_then(|_| std::fs::copy(&*f, work.join(&name))).map_err(|e| format!("can't copy a picture: {e}"))?;
                    name
                };
                *f = name;
            }
        }
        for img in &images {
            match Self::image_mode(p) {
                Some("args") => {
                    let a = p.attach.as_ref().unwrap();
                    let args = if a.image_args.is_empty() { vec!["{path}".to_string()] } else { a.image_args.clone() };
                    for x in args {
                        section.push(x.replace("{path}", &img.to_string_lossy()));
                    }
                }
                _ => {
                    blocks.push(image_block(media_type(img).unwrap_or("image/png"), &std::fs::read(img).map_err(|e| e.to_string())?));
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
    /// One call; with a schema, validate and retry up to 2 times (once in mode "answer") with the error.
    pub async fn schema_loop(&self, t: &Target, choice: &ModeChoice, prompt: &str, cwd: PathBuf, prep: &Prepared, live: crate::run::Live) -> Outcome {
        // In mode "answer" the time is for all of it.
        let until = t.provider.only_answers.then(|| tokio::time::Instant::now() + std::time::Duration::from_secs(t.provider.timeout_s));
        let left = || until.map(|u| u.saturating_duration_since(tokio::time::Instant::now()));
        let mut out = self.one_shot(t, choice, prompt.to_string(), cwd.clone(), left(), prep, live.clone()).await;
        let Some(schema) = &prep.schema else { return out };
        let retries = if t.provider.only_answers || choice.mode == Some(Mode::Answer) { ANSWER_RETRIES } else { SCHEMA_RETRIES };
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
            if attempt >= retries {
                let tokens = (out.tokens_in, out.tokens_out);
                let mut f = Outcome::fail(FailKind::Error, format!("schema_invalid after {retries} {}: {err}", if retries == 1 { "retry" } else { "retries" }));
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
            out = self.one_shot(t, choice, retry, cwd.clone(), left(), prep, live.clone()).await;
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
    fn a_picture_sent_as_data_is_checked() {
        let b64 = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
        let png = |n: usize| [b"\x89PNG\r\n\x1a\n".to_vec(), vec![0; n]].concat();
        let at = |data: String, m: Option<&str>| Attachment { data: Some(data), media_type: m.map(String::from), path: None };
        let new = |a: Vec<Attachment>| Prepared::new(a, None).map(|p| p.sent.len());
        assert_eq!(new(vec![at(b64(&png(3)), Some("image/png")), at(b64(b"\xff\xd8\xff\xe0"), Some("image/jpeg"))]), Ok(2));
        for (a, why) in [
            (at(b64(&png(3)), None), "media_type"),
            (at(b64(b"<svg/>"), Some("image/svg+xml")), "media_type"),
            (at(b64(b"text"), Some("image/png")), "is not image/png"),
            (at("%%".into(), Some("image/png")), "not base64"),
            (at(b64(&png(MAX_SENT_IMAGE + 1)), Some("image/png")), "over 5 MB"),
            (Attachment { path: Some("C:/x.png".into()), ..at(b64(&png(3)), Some("image/png")) }, "needs `path`, or"),
            (Attachment::default(), "needs `path`, or"),
        ] {
            assert!(new(vec![a]).unwrap_err().contains(why), "{why}");
        }
        assert!(new(vec![at(b64(&png(3)), Some("image/png")); MAX_SENT + 1]).unwrap_err().contains("too many"));
        assert!(new(vec![at(b64(&png(4 << 20)), Some("image/png")); 3]).unwrap_err().contains("too many"));

        // A CLI that takes pictures as paths gets a file in the call's folder.
        let mut p = Provider { name: "x".into(), attach: Some(Default::default()), ..Default::default() };
        let at_path = p.attach.as_mut().unwrap();
        (at_path.images, at_path.image_args) = (Some("args".into()), vec!["-i".into(), "{path}".into()]);
        let work = std::env::temp_dir().join(format!("relay-sent-{}", uuid::Uuid::new_v4()));
        let mut section = vec![];
        let prep = Prepared::new(vec![at(b64(&png(3)), Some("image/png"))], None).unwrap();
        prep.apply(&p, "x", &work, &mut section, &mut vec![]).unwrap();
        assert_eq!(std::fs::read(&section[1]).unwrap(), png(3));
        let _ = std::fs::remove_dir_all(&work);
    }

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
