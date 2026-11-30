//! Field paths used by provider files: `a.b`, `list[]`, `path=value`,
//! `filter=value:path`. See the design doc, section 3.

use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
enum Seg {
    Key(String),
    Each(String), // `name[]`; an empty name means the current value is the array
}

#[derive(Debug, Clone, PartialEq)]
struct Path(Vec<Seg>);

impl Path {
    fn parse(s: &str) -> Path {
        let mut segs = Vec::new();
        for part in s.trim().split('.') {
            if part.is_empty() {
                continue;
            }
            if let Some(name) = part.strip_suffix("[]") {
                segs.push(Seg::Each(name.to_string()));
            } else {
                segs.push(Seg::Key(part.to_string()));
            }
        }
        Path(segs)
    }

    fn values<'a>(&self, v: &'a Value) -> Vec<&'a Value> {
        let mut cur = vec![v];
        for seg in &self.0 {
            let mut next = Vec::new();
            for c in cur {
                match seg {
                    Seg::Key(k) => {
                        if let Some(x) = c.get(k.as_str()) {
                            next.push(x);
                        }
                    }
                    Seg::Each(k) => {
                        let arr = if k.is_empty() { Some(c) } else { c.get(k.as_str()) };
                        if let Some(Value::Array(items)) = arr {
                            next.extend(items.iter());
                        }
                    }
                }
            }
            cur = next;
        }
        cur.into_iter().filter(|x| !x.is_null()).collect()
    }
}

/// One field spec: an optional `path=value` filter and an optional path.
#[derive(Debug, Clone, PartialEq)]
pub struct FieldSpec {
    filter: Option<(Path, String)>,
    path: Option<Path>,
}

pub fn render(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0).unwrap_or(true),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

impl FieldSpec {
    pub fn parse(s: &str) -> FieldSpec {
        let s = s.trim();
        if let Some(eq) = s.find('=') {
            let rest = &s[eq + 1..];
            let fpath = Path::parse(&s[..eq]);
            if let Some(c) = rest.find(':') {
                return FieldSpec {
                    filter: Some((fpath, rest[..c].to_string())),
                    path: Some(Path::parse(&rest[c + 1..])),
                };
            }
            return FieldSpec { filter: Some((fpath, rest.to_string())), path: None };
        }
        FieldSpec { filter: None, path: Some(Path::parse(s)) }
    }

    fn filter_ok(&self, ev: &Value) -> bool {
        match &self.filter {
            None => true,
            Some((p, want)) => p.values(ev).iter().any(|x| render(x) == *want),
        }
    }

    /// Values this spec picks out of one event.
    pub fn extract<'a>(&self, ev: &'a Value) -> Vec<&'a Value> {
        if !self.filter_ok(ev) {
            return Vec::new();
        }
        match &self.path {
            Some(p) => p.values(ev),
            None => Vec::new(),
        }
    }

    /// True when the event matches: the filter holds and the path (if any) is truthy.
    pub fn matches(&self, ev: &Value) -> bool {
        if !self.filter_ok(ev) {
            return false;
        }
        match &self.path {
            None => true,
            Some(p) => p.values(ev).into_iter().any(truthy),
        }
    }
}

/// Specs from a config value that may be one string or a list.
pub fn specs(list: &[String]) -> Vec<FieldSpec> {
    list.iter().map(|s| FieldSpec::parse(s)).collect()
}

pub fn any_match(specs: &[FieldSpec], ev: &Value) -> bool {
    specs.iter().any(|s| s.matches(ev))
}

/// Strings picked out by any spec, in order.
pub fn strings(specs: &[FieldSpec], ev: &Value) -> Vec<String> {
    specs
        .iter()
        .flat_map(|s| s.extract(ev))
        .filter(|v| !matches!(v, Value::Object(_) | Value::Array(_)))
        .map(render)
        .filter(|s| !s.is_empty())
        .collect()
}

/// Sum of numbers picked out by the specs; None when none matched.
pub fn sum(specs: &[FieldSpec], ev: &Value) -> Option<u64> {
    let mut found = false;
    let mut total = 0u64;
    for s in specs {
        for v in s.extract(ev) {
            if let Some(n) = v.as_u64().or_else(|| v.as_f64().map(|f| f as u64)) {
                total += n;
                found = true;
            }
        }
    }
    found.then_some(total)
}

/// Apply a `json:<spec>` path to a whole document (used by models, auth, usage).
pub fn json_values(doc: &Value, spec: &str) -> Vec<Value> {
    FieldSpec::parse(spec).extract(doc).into_iter().cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn nested_array_match() {
        let ev = json!({"type":"assistant","message":{"content":[{"type":"text"},{"type":"tool_use","name":"Edit"}]}});
        assert!(FieldSpec::parse("message.content[].type=tool_use").matches(&ev));
        assert!(!FieldSpec::parse("type=tool_use").matches(&ev));
    }

    #[test]
    fn filter_then_path() {
        let ev = json!({"type":"text","part":{"text":"pong"}});
        let s = FieldSpec::parse("type=text:part.text");
        assert_eq!(strings(&[s.clone()], &ev), vec!["pong"]);
        let other = json!({"type":"step","part":{"text":"no"}});
        assert!(strings(&[s], &other).is_empty());
    }

    #[test]
    fn sums_lists() {
        let ev = json!({"usage":{"input_tokens":3,"cache_read_input_tokens":10}});
        let sp = specs(&["usage.input_tokens".into(), "usage.cache_read_input_tokens".into(), "usage.cache_creation_input_tokens".into()]);
        assert_eq!(sum(&sp, &ev), Some(13));
        assert_eq!(sum(&sp, &json!({})), None);
    }

    #[test]
    fn bool_and_json_docs() {
        assert!(FieldSpec::parse("loggedIn=true").matches(&json!({"loggedIn":true})));
        assert!(!FieldSpec::parse("loggedIn=true").matches(&json!({"loggedIn":false})));
        assert!(FieldSpec::parse("is_error").matches(&json!({"is_error":true})));
        let doc = json!({"models":[{"name":"a"},{"name":"b"}]});
        assert_eq!(json_values(&doc, "models[].name"), vec![json!("a"), json!("b")]);
        let top = json!(["x","y"]);
        assert_eq!(json_values(&top, "[]"), vec![json!("x"), json!("y")]);
    }
}
