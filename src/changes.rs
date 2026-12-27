//! `task_changes`: snapshot a folder before and after a turn and compare.
//! In git: a tree written through a temporary index, so untracked (not
//! ignored) files count too. Outside git: a capped file list (size + mtime).

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Outside git: a home or temp folder has far more, and listing them says nothing about the task.
const MAX_FILES: usize = 3_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Snapshot {
    Git { root: String, tree: String },
    Files { root: String, files: BTreeMap<String, (u64, i64)>, capped: bool },
}

impl Snapshot {
    /// Read from `repo` when the worktree it was taken in is gone.
    pub fn at_home(&mut self, repo: &Path) {
        if let Snapshot::Git { root, .. } = self {
            if !Path::new(root).exists() {
                *root = repo.to_string_lossy().into();
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct Changes {
    pub added: Vec<String>,
    pub modified: Vec<String>,
    pub deleted: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diff: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Asked for: how each file changed, and the git trees both sides of it can be read from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files: Option<Files>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Files {
    pub root: String,
    pub before: String,
    pub after: String,
    /// `[path, lines added, lines removed]`; null for a binary file.
    pub lines: Vec<(String, Option<u64>, Option<u64>)>,
}

/// None: the folder isn't a git repo's.
pub fn files(before: &Snapshot, after: &Snapshot) -> Result<Option<Files>> {
    let (Snapshot::Git { root, tree: a }, Snapshot::Git { tree: b, .. }) = (before, after) else { return Ok(None) };
    let out = git(Path::new(root), &["-c", "core.quotePath=false", "diff", "--numstat", "--no-renames", "-z", a, b])?;
    let lines = out.split('\0').filter_map(|l| {
        let mut it = l.splitn(3, '\t');
        let (add, del, path) = (it.next()?, it.next()?, it.next()?);
        Some((path.to_string(), add.trim().parse().ok(), del.parse().ok()))
    });
    Ok(Some(Files { root: root.clone(), before: a.clone(), after: b.clone(), lines: lines.collect() }))
}

pub fn git(dir: &Path, args: &[&str]) -> Result<String> {
    git_env(dir, args, &[])
}

pub fn git_env(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Result<String> {
    let mut c = Command::new("git");
    c.args(args).current_dir(dir);
    for (k, v) in env {
        c.env(k, v);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(crate::spawn::CREATE_NO_WINDOW);
    }
    let out = c.output().context("running git")?;
    if !out.status.success() {
        bail!("git {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

pub fn git_root(dir: &Path) -> Option<PathBuf> {
    git(dir, &["rev-parse", "--show-toplevel"]).ok().map(|s| PathBuf::from(s.trim()))
}

pub fn git_tree(root: &Path) -> Result<String> {
    let idx = std::env::temp_dir().join(format!("relay-index-{}", uuid::Uuid::new_v4().simple()));
    let idx_s = idx.to_string_lossy().to_string();
    let env = [("GIT_INDEX_FILE", idx_s.as_str())];
    let write = || git_env(root, &["add", "-A", "."], &env).and_then(|_| git_env(root, &["write-tree"], &env));
    // A copy of the repo's own index knows each file's size and time: only what changed is read.
    let mut r = copy_index(root, &idx).and_then(|_| write());
    if r.is_err() {
        // None yet, or one git won't take: from HEAD's, reading every file.
        let _ = std::fs::remove_file(&idx);
        let _ = git_env(root, &["read-tree", "HEAD"], &env);
        r = write();
    }
    let _ = std::fs::remove_file(&idx);
    Ok(r?.trim().to_string())
}

/// With its time: git trusts an entry only when the index is newer than the file.
fn copy_index(root: &Path, to: &Path) -> Result<()> {
    let from = root.join(git(root, &["rev-parse", "--git-path", "index"])?.trim());
    let time = std::fs::metadata(&from)?.modified()?;
    std::fs::copy(&from, to)?;
    std::fs::OpenOptions::new().write(true).open(to)?.set_modified(time)?;
    Ok(())
}

fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, (u64, i64)>) -> bool {
    let Ok(rd) = std::fs::read_dir(dir) else { return false };
    for e in rd.flatten() {
        if out.len() >= MAX_FILES {
            return true;
        }
        let p = e.path();
        let Ok(md) = e.metadata() else { continue };
        if md.is_dir() {
            if e.file_name() == ".git" {
                continue;
            }
            if walk(root, &p, out) {
                return true;
            }
        } else {
            let rel = p.strip_prefix(root).unwrap_or(&p).to_string_lossy().replace('\\', "/");
            let mtime = md
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            out.insert(rel, (md.len(), mtime));
        }
    }
    false
}

pub fn snapshot(dir: &Path) -> Result<Snapshot> {
    if let Some(root) = git_root(dir) {
        let tree = git_tree(&root)?;
        return Ok(Snapshot::Git { root: root.to_string_lossy().into(), tree });
    }
    let mut files = BTreeMap::new();
    let capped = walk(dir, dir, &mut files);
    Ok(Snapshot::Files { root: dir.to_string_lossy().into(), files, capped })
}

pub fn compare(before: &Snapshot, after: &Snapshot, want_diff: bool) -> Result<Changes> {
    match (before, after) {
        (Snapshot::Git { root, tree: a }, Snapshot::Git { tree: b, .. }) => {
            let root = Path::new(root);
            let mut ch = Changes::default();
            for line in git(root, &["-c", "core.quotePath=false", "diff", "--name-status", "--no-renames", a, b])?.lines() {
                let mut it = line.splitn(2, '\t');
                let (st, path) = (it.next().unwrap_or(""), it.next().unwrap_or("").to_string());
                match st.chars().next() {
                    Some('A') => ch.added.push(path),
                    Some('D') => ch.deleted.push(path),
                    _ => ch.modified.push(path),
                }
            }
            if want_diff {
                let d = git(root, &["diff", "--no-renames", a, b])?;
                let mut end = d.len().min(200_000);
                while !d.is_char_boundary(end) {
                    end -= 1;
                }
                ch.diff = Some(if end < d.len() { format!("{}\n... (diff truncated)", &d[..end]) } else { d });
            }
            Ok(ch)
        }
        (Snapshot::Files { files: a, capped: c1, .. }, Snapshot::Files { files: b, capped: c2, .. }) => {
            let mut ch = Changes::default();
            for (k, v) in b {
                match a.get(k) {
                    None => ch.added.push(k.clone()),
                    Some(old) if old != v => ch.modified.push(k.clone()),
                    _ => {}
                }
            }
            for k in a.keys() {
                if !b.contains_key(k) {
                    ch.deleted.push(k.clone());
                }
            }
            let mut notes = vec![];
            if *c1 || *c2 {
                notes.push(format!("file list capped at {MAX_FILES} files"));
            }
            if want_diff {
                notes.push("no diff outside git (file list only)".into());
            }
            if !notes.is_empty() {
                ch.note = Some(notes.join("; "));
            }
            Ok(ch)
        }
        _ => bail!("snapshots are of different kinds (the folder became or stopped being a git repo)"),
    }
}

// ---------- worktrees ----------

pub struct Worktree {
    pub path: PathBuf,
    pub branch: String,
    pub base_branch: String,
    pub repo: PathBuf,
}

/// `git worktree add <dir> -b relay/<id>` off the current HEAD. The task runs
/// in the same sub-folder of the worktree as `cwd` is in the repo.
pub fn worktree_add(cwd: &Path, dest: &Path, id: &str) -> Result<(Worktree, PathBuf)> {
    let Some(root) = git_root(cwd) else {
        bail!("isolate needs cwd in a git repo: {} is not", cwd.display());
    };
    if git(&root, &["rev-parse", "--verify", "-q", "HEAD"]).is_err() {
        bail!("isolate needs a repo with at least one commit");
    }
    let base_branch = git(&root, &["rev-parse", "--abbrev-ref", "HEAD"])?.trim().to_string();
    let branch = format!("relay/{id}");
    let dest_s = dest.to_string_lossy().to_string();
    git(&root, &["worktree", "add", &dest_s, "-b", &branch])?;
    let run_dir = run_dir(&root, cwd, dest);
    Ok((Worktree { path: dest.to_path_buf(), branch, base_branch, repo: root }, run_dir))
}

/// The sub-folder of the worktree at `dest` that `cwd` is of the repo at `root`.
pub fn run_dir(root: &Path, cwd: &Path, dest: &Path) -> PathBuf {
    let canon_root = std::fs::canonicalize(root).unwrap_or(root.to_path_buf());
    let canon_cwd = std::fs::canonicalize(cwd).unwrap_or(cwd.to_path_buf());
    let rel = canon_cwd.strip_prefix(&canon_root).map(Path::to_path_buf).unwrap_or_default();
    let dir = dest.join(rel);
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Commit the worktree's changes and merge its branch into the base branch.
/// Never forces: fails on conflicts, a dirty main tree, or another branch checked out.
pub fn worktree_merge(repo: &Path, wt: &Path, branch: &str, base: &str, id: &str) -> Result<String> {
    if wt.exists() {
        // Commits made anywhere else would be missed here, and gone with the folder.
        let on = git(wt, &["rev-parse", "--abbrev-ref", "HEAD"])?.trim().to_string();
        // On a branch of its own that has all of ours: ours just moves along.
        let ahead = on != branch && git(wt, &["merge-base", "--is-ancestor", branch, "HEAD"]).is_ok();
        if ahead {
            git(wt, &["switch", "-C", branch])?;
        } else if on != branch {
            let at = git(wt, &["rev-parse", "--short", "HEAD"])?.trim().to_string();
            bail!(
                "the task left its branch: {} is on {} at {at}, which doesn't have all of {branch}. Merge the two there, \
                 then merge the task again: nothing was changed",
                wt.display(),
                if on == "HEAD" { "no branch".to_string() } else { format!("'{on}'") }
            );
        }
        git(wt, &["add", "-A"])?;
        if !git(wt, &["status", "--porcelain"])?.trim().is_empty() {
            git(wt, &["-c", "user.name=Relay", "-c", "user.email=relay@localhost", "commit", "-q", "-m", &format!("relay task {id}")])?;
        }
    }
    let current = git(repo, &["rev-parse", "--abbrev-ref", "HEAD"])?.trim().to_string();
    if current != base {
        bail!("the repo has '{current}' checked out, not '{base}'; switch to {base} and merge again");
    }
    let dirty: Vec<String> = git(repo, &["status", "--porcelain", "--untracked-files=no"])?.lines().map(String::from).collect();
    if !dirty.is_empty() {
        bail!("the repo has uncommitted changes; commit or stash them first:\n{}", dirty.join("\n"));
    }
    let ahead = git(repo, &["rev-list", "--count", &format!("{base}..{branch}")])?.trim().to_string();
    if ahead == "0" {
        return Ok(format!("nothing to merge: {branch} has no new commits"));
    }
    match git(repo, &["-c", "user.name=Relay", "-c", "user.email=relay@localhost", "merge", "--no-ff", "--no-edit", branch]) {
        Ok(_) => Ok(format!("merged {branch} into {base} ({ahead} commit(s))")),
        Err(e) => {
            let _ = git(repo, &["merge", "--abort"]);
            bail!("merge conflict, nothing changed (merge aborted): {e}")
        }
    }
}

pub fn worktree_discard(repo: &Path, wt: &Path, branch: Option<&str>) -> Result<()> {
    let wt_s = wt.to_string_lossy().to_string();
    if wt.exists() {
        if let Err(e) = git(repo, &["worktree", "remove", "--force", &wt_s]) {
            // A program holds a file in it: git may have let go of the folder already, so asking it again can't work.
            if wt.exists() {
                std::fs::remove_dir_all(wt).with_context(|| format!("{e}; close what uses {wt_s} and try again"))?;
            }
            let _ = git(repo, &["worktree", "prune"]);
        }
    } else {
        let _ = git(repo, &["worktree", "prune"]);
    }
    if let Some(b) = branch {
        let _ = git(repo, &["branch", "-D", b]);
    }
    Ok(())
}
