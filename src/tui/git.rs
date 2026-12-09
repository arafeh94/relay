//! A session folder's git state, read with the git CLI: branch, ahead/behind,
//! changed files, branches, log and worktrees. Parsing is kept apart from
//! running git so it can be tested.

use std::path::Path;
use std::process::Command;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Summary {
    pub branch: String,
    pub ahead: u32,
    pub behind: u32,
    pub has_upstream: bool,
    pub changed: u32,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Branch {
    pub name: String,
    pub current: bool,
    pub remote: bool,
    /// "↑3 ↓1", "=" (in step with its upstream) or "" (no upstream)
    pub sync: String,
    pub subject: String,
    pub when: i64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Change {
    /// M, A, D, R, ? (untracked), U (conflict)
    pub kind: char,
    pub path: String,
    pub added: Option<u32>,
    pub removed: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Commit {
    pub hash: String,
    pub when: i64,
    pub author: String,
    pub subject: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Worktree {
    pub path: String,
    pub branch: String,
}

#[derive(Debug, Clone, Default)]
pub struct Detail {
    pub branches: Vec<Branch>,
    pub changes: Vec<Change>,
    pub log: Vec<Commit>,
    pub worktrees: Vec<Worktree>,
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let mut c = Command::new("git");
    c.arg("-C").arg(dir).args(args).env("GIT_OPTIONAL_LOCKS", "0");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(crate::spawn::CREATE_NO_WINDOW);
    }
    let o = c.output().ok()?;
    o.status.success().then(|| String::from_utf8_lossy(&o.stdout).into_owned())
}

/// Run git and return its stdout, or its error message.
pub fn run(dir: &Path, args: &[&str]) -> Result<String, String> {
    let mut c = Command::new("git");
    c.arg("-C").arg(dir).args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(crate::spawn::CREATE_NO_WINDOW);
    }
    let o = c.output().map_err(|e| format!("git: {e}"))?;
    if o.status.success() {
        Ok(String::from_utf8_lossy(&o.stdout).into_owned())
    } else {
        let e = String::from_utf8_lossy(&o.stderr);
        Err(e.lines().find(|l| !l.trim().is_empty()).unwrap_or("git failed").trim().to_string())
    }
}

/// `git status --porcelain=v2 --branch`, or None when `dir` isn't in a repository.
pub fn summary(dir: &Path) -> Option<Summary> {
    git(dir, &["status", "--porcelain=v2", "--branch", "-uall"]).map(|s| parse_status(&s))
}

pub fn parse_status(out: &str) -> Summary {
    let mut s = Summary::default();
    for line in out.lines() {
        if let Some(h) = line.strip_prefix("# branch.head ") {
            s.branch = if h == "(detached)" { "detached".into() } else { h.to_string() };
        } else if let Some(ab) = line.strip_prefix("# branch.ab ") {
            s.has_upstream = true;
            for part in ab.split_whitespace() {
                if let Some(a) = part.strip_prefix('+') {
                    s.ahead = a.parse().unwrap_or(0);
                } else if let Some(b) = part.strip_prefix('-') {
                    s.behind = b.parse().unwrap_or(0);
                }
            }
        } else if !line.starts_with('#') && !line.trim().is_empty() {
            s.changed += 1;
        }
    }
    s
}

pub fn detail(dir: &Path) -> Detail {
    Detail {
        branches: git(
            dir,
            &["for-each-ref", "--sort=-committerdate", "--format=%(HEAD)%09%(refname)%09%(upstream:track,nobracket)%09%(upstream)%09%(committerdate:unix)%09%(subject)", "refs/heads", "refs/remotes"],
        )
        .map(|o| parse_branches(&o))
        .unwrap_or_default(),
        changes: changes(dir),
        log: git(dir, &["log", "-40", "--format=%h%x09%ct%x09%an%x09%s"]).map(|o| parse_log(&o)).unwrap_or_default(),
        worktrees: git(dir, &["worktree", "list", "--porcelain"]).map(|o| parse_worktrees(&o)).unwrap_or_default(),
    }
}

pub fn parse_branches(out: &str) -> Vec<Branch> {
    out.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            if f.len() < 6 {
                return None;
            }
            let full = f[1];
            if full.ends_with("/HEAD") {
                return None;
            }
            let (remote, name) = match (full.strip_prefix("refs/heads/"), full.strip_prefix("refs/remotes/")) {
                (Some(n), _) => (false, n),
                (_, Some(n)) => (true, n),
                _ => return None,
            };
            let mut sync = Vec::new();
            for part in f[2].split(',') {
                let p = part.trim();
                if let Some(n) = p.strip_prefix("ahead ") {
                    sync.push(format!("↑{n}"));
                } else if let Some(n) = p.strip_prefix("behind ") {
                    sync.push(format!("↓{n}"));
                } else if p == "gone" {
                    sync.push("gone".into());
                }
            }
            let sync = if sync.is_empty() && !f[3].is_empty() { "=".to_string() } else { sync.join(" ") };
            Some(Branch { name: name.to_string(), current: f[0] == "*", remote, sync, subject: f[5..].join("\t"), when: f[4].parse().unwrap_or(0) })
        })
        .collect()
}

fn changes(dir: &Path) -> Vec<Change> {
    let Some(st) = git(dir, &["status", "--porcelain=v1", "-uall"]) else { return vec![] };
    let num = git(dir, &["diff", "HEAD", "--numstat"]).unwrap_or_default();
    parse_changes(&st, &num)
}

pub fn parse_changes(status: &str, numstat: &str) -> Vec<Change> {
    let mut nums = std::collections::HashMap::new();
    for l in numstat.lines() {
        let f: Vec<&str> = l.split('\t').collect();
        if f.len() == 3 {
            nums.insert(f[2].replace('/', "\\"), (f[0].parse().ok(), f[1].parse().ok()));
        }
    }
    status
        .lines()
        .filter(|l| l.len() > 3)
        .map(|l| {
            let (x, y) = (l.as_bytes()[0] as char, l.as_bytes()[1] as char);
            let mut path = l[3..].to_string();
            if let Some((_, to)) = path.split_once(" -> ") {
                path = to.to_string();
            }
            let path = path.trim_matches('"').replace('/', "\\");
            let kind = match (x, y) {
                ('?', _) => '?',
                ('U', _) | (_, 'U') | ('A', 'A') | ('D', 'D') => 'U',
                ('R', _) => 'R',
                ('A', _) => 'A',
                ('D', _) | (_, 'D') => 'D',
                _ => 'M',
            };
            let (added, removed) = nums.get(&path).cloned().unwrap_or((None, None));
            Change { kind, path, added, removed }
        })
        .collect()
}

pub fn parse_log(out: &str) -> Vec<Commit> {
    out.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.splitn(4, '\t').collect();
            (f.len() == 4).then(|| Commit { hash: f[0].into(), when: f[1].parse().unwrap_or(0), author: f[2].into(), subject: f[3].into() })
        })
        .collect()
}

pub fn parse_worktrees(out: &str) -> Vec<Worktree> {
    let mut v = Vec::new();
    let mut cur: Option<Worktree> = None;
    for l in out.lines() {
        if let Some(p) = l.strip_prefix("worktree ") {
            if let Some(w) = cur.take() {
                v.push(w);
            }
            cur = Some(Worktree { path: p.replace('/', "\\"), branch: String::new() });
        } else if let Some(b) = l.strip_prefix("branch ") {
            if let Some(w) = cur.as_mut() {
                w.branch = b.trim_start_matches("refs/heads/").to_string();
            }
        } else if l == "detached" {
            if let Some(w) = cur.as_mut() {
                w.branch = "detached".into();
            }
        }
    }
    v.extend(cur);
    v
}

/// `git diff` of one file (against HEAD; untracked files shown whole).
pub fn diff(dir: &Path, c: &Change) -> String {
    if c.kind == '?' {
        return std::fs::read_to_string(dir.join(&c.path)).map(|t| t.lines().map(|l| format!("+{l}\n")).collect()).unwrap_or_default();
    }
    git(dir, &["diff", "HEAD", "--", &c.path.replace('\\', "/")]).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_summary() {
        let out = "# branch.oid abc\n# branch.head relay-cli\n# branch.upstream origin/relay-cli\n# branch.ab +3 -1\n1 .M N... 100644 100644 100644 a b src/main.rs\n? src/new.rs\n";
        assert_eq!(parse_status(out), Summary { branch: "relay-cli".into(), ahead: 3, behind: 1, has_upstream: true, changed: 2 });
        let s = parse_status("# branch.oid abc\n# branch.head (detached)\n");
        assert_eq!((s.branch.as_str(), s.has_upstream, s.changed), ("detached", false, 0));
    }

    #[test]
    fn branches() {
        let out = "*\trefs/heads/relay-cli\tahead 3, behind 1\trefs/remotes/origin/relay-cli\t1700000000\tclient: commands\n \trefs/heads/main\t\trefs/remotes/origin/main\t1699990000\tantigravity: stdin\n \trefs/heads/scratch\t\t\t1699000000\twip\n \trefs/remotes/origin/HEAD\t\t\t1\tx\n \trefs/remotes/origin/main\t\t\t1699990000\tantigravity: stdin\n";
        let b = parse_branches(out);
        assert_eq!(b.len(), 4);
        assert_eq!((b[0].name.as_str(), b[0].current, b[0].sync.as_str()), ("relay-cli", true, "↑3 ↓1"));
        assert_eq!(b[1].sync, "=");
        assert_eq!(b[2].sync, "");
        assert!(b[3].remote && b[3].name == "origin/main");
    }

    #[test]
    fn changes_with_counts() {
        let st = " M src/main.rs\nA  src/client.rs\n?? notes.txt\nR  old.rs -> new.rs\n";
        let num = "210\t3\tsrc/main.rs\n560\t0\tsrc/client.rs\n";
        let c = parse_changes(st, num);
        assert_eq!(c[0], Change { kind: 'M', path: "src\\main.rs".into(), added: Some(210), removed: Some(3) });
        assert_eq!((c[1].kind, c[1].added), ('A', Some(560)));
        assert_eq!((c[2].kind, c[2].added), ('?', None));
        assert_eq!((c[3].kind, c[3].path.as_str()), ('R', "new.rs"));
    }

    #[test]
    fn log_and_worktrees() {
        let l = parse_log("26da0f2\t1700000000\tArafeh\tCLI: relay on PATH\n");
        assert_eq!(l[0].subject, "CLI: relay on PATH");
        let w = parse_worktrees("worktree C:/r\nHEAD abc\nbranch refs/heads/main\n\nworktree C:/r/.claude/worktrees/cli\nHEAD def\nbranch refs/heads/relay-cli\n");
        assert_eq!(w, vec![Worktree { path: "C:\\r".into(), branch: "main".into() }, Worktree { path: "C:\\r\\.claude\\worktrees\\cli".into(), branch: "relay-cli".into() }]);
    }
}
