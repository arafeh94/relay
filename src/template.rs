//! Placeholder substitution (`{cwd}`, `{prompt:sh}` ...) and `path_map`.

use anyhow::{Result, bail};
use regex::Regex;
use std::collections::{BTreeMap, HashMap};
use std::sync::LazyLock;

static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{([a-z_]+)(:sh)?\}").unwrap());

/// Placeholders that hold paths on this PC and go through `path_map`.
const PATH_VARS: &[&str] = &["cwd", "prompt_file", "path", "schema_file", "relay_mcp_config", "home"];

#[derive(Debug, Clone, Default)]
pub struct Vars {
    map: HashMap<String, String>,
    path_map: Vec<(String, String)>,
}

impl Vars {
    pub fn new(path_map: &BTreeMap<String, String>) -> Vars {
        let mut pm: Vec<(String, String)> = path_map.iter().map(|(a, b)| (a.clone(), b.clone())).collect();
        pm.sort_by_key(|(a, _)| std::cmp::Reverse(a.len())); // longest prefix first
        let mut map = HashMap::new();
        // The user's home folder on this PC, so provider files never hold a user name.
        if let Some(h) = dirs::home_dir() {
            map.insert("home".to_string(), h.to_string_lossy().into_owned());
        }
        Vars { map, path_map: pm }
    }
    pub fn set(&mut self, k: &str, v: impl Into<String>) -> &mut Self {
        self.map.insert(k.to_string(), v.into());
        self
    }
    pub fn set_opt(&mut self, k: &str, v: Option<impl Into<String>>) -> &mut Self {
        if let Some(v) = v {
            self.map.insert(k.to_string(), v.into());
        }
        self
    }
    pub fn get(&self, k: &str) -> Option<&String> {
        self.map.get(k)
    }

    pub fn map_path(&self, p: &str) -> String {
        for (from, to) in &self.path_map {
            if p.len() >= from.len() && p[..from.len()].eq_ignore_ascii_case(from) {
                let rest = p[from.len()..].replace('\\', "/");
                return format!("{to}{rest}");
            }
        }
        p.to_string()
    }

    /// Substitute every placeholder in `s`. A missing value is an error.
    pub fn subst(&self, s: &str) -> Result<String> {
        let mut out = String::with_capacity(s.len());
        let mut last = 0;
        for c in RE.captures_iter(s) {
            let m = c.get(0).unwrap();
            out.push_str(&s[last..m.start()]);
            let name = &c[1];
            let Some(v) = self.map.get(name) else {
                bail!("no value for {{{name}}}");
            };
            let v = if PATH_VARS.contains(&name) { self.map_path(v) } else { v.clone() };
            if c.get(2).is_some() {
                out.push_str(&sh_quote(&v));
            } else {
                out.push_str(&v);
            }
            last = m.end();
        }
        out.push_str(&s[last..]);
        Ok(out)
    }

    pub fn subst_all(&self, items: &[String]) -> Result<Vec<String>> {
        items.iter().map(|s| self.subst(s)).collect()
    }
}

/// POSIX single-quote escaping for values placed inside a shell string.
pub fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

pub fn has_placeholder(s: &str, name: &str) -> bool {
    RE.captures_iter(s).any(|c| &c[1] == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn substitutes_and_maps_paths() {
        let mut pm = BTreeMap::new();
        pm.insert("C:\\".to_string(), "/mnt/c/".to_string());
        let mut v = Vars::new(&pm);
        v.set("cwd", "c:\\Users\\me\\proj").set("prompt", "it's");
        assert_eq!(v.subst("cd {cwd:sh} && x {prompt:sh}").unwrap(), r"cd '/mnt/c/Users/me/proj' && x 'it'\''s'");
        assert_eq!(v.subst("{prompt}").unwrap(), "it's");
        assert!(v.subst("{model}").is_err());
    }

    #[test]
    fn home_is_always_set() {
        let home = dirs::home_dir().unwrap().to_string_lossy().into_owned();
        assert_eq!(Vars::new(&BTreeMap::new()).subst("{home}/.x").unwrap(), format!("{home}/.x"));
    }
}
