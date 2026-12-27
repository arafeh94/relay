//! A named agent's own copy of the folder, so that several can edit at the same time: a git worktree of the folder as it
//! is now, uncommitted work included, on no branch. When its part is done, what it changed is merged into the folder,
//! one agent at a time. Nothing is committed in the person's repo, and nothing is ever dropped: what clashes with
//! somebody else's change stays in the copy.

use crate::changes::{git, git_env, git_root, git_tree, run_dir};
use anyhow::{Context, Result, bail};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;

/// The repo's hooks aren't for these.
const NO_HOOKS: &str = "core.hooksPath=relay-no-hooks";

/// What became of an agent's changes.
#[derive(Debug, PartialEq)]
pub enum Brought {
    /// It changed nothing.
    Nothing,
    /// These files, in the folder now.
    In(Vec<String>),
    /// Others changed the same lines of these files. The copy has both versions, marked.
    Clash(Vec<String>),
}

/// The state its changes count from, beside the copy.
fn base_file(copy: &Path) -> PathBuf {
    copy.with_extension("base")
}

fn base_of(copy: &Path) -> Result<String> {
    Ok(std::fs::read_to_string(base_file(copy)).with_context(|| format!("{} has no base", copy.display()))?.trim().to_string())
}

fn tree(repo: &Path, commit: &str) -> Result<String> {
    Ok(git(repo, &["rev-parse", &format!("{commit}^{{tree}}")])?.trim().to_string())
}

fn commit(root: &Path, tree: &str, parent: Option<&str>) -> Result<String> {
    let mut args = vec!["-c", "user.name=Relay", "-c", "user.email=relay@localhost", "commit-tree", tree, "-m", "relay"];
    if let Some(p) = parent {
        args.extend(["-p", p]);
    }
    Ok(git(root, &args)?.trim().to_string())
}

/// The folder as it is now, as a commit on no branch.
fn now(dir: &Path) -> Result<String> {
    let root = git_root(dir).context("not in a git repo")?;
    let head = git(&root, &["rev-parse", "--verify", "-q", "HEAD"]).ok();
    commit(&root, &git_tree(&root)?, head.as_deref().map(str::trim))
}

/// Makes the copy at `dest`. The sub-folder of it to work in, which is where `folder` is in its repo.
pub fn make(folder: &Path, dest: &Path) -> Result<PathBuf> {
    let root = git_root(folder).context("not in a git repo")?;
    let base = now(&root)?;
    git(&root, &["-c", NO_HOOKS, "worktree", "add", "--detach", &dest.to_string_lossy(), &base])?;
    std::fs::write(base_file(dest), &base)?;
    Ok(run_dir(&root, folder, dest))
}

/// Has it changes that aren't in the folder?
pub fn pending(copy: &Path) -> Result<bool> {
    Ok(git_tree(copy)? != tree(copy, &base_of(copy)?)?)
}

fn set(copy: &Path, commit: &str, base: &str) -> Result<()> {
    git(copy, &["-c", NO_HOOKS, "reset", "-q", "--hard", commit])?;
    git(copy, &["clean", "-fdq"])?;
    std::fs::write(base_file(copy), base)?;
    Ok(())
}

/// Before its next part: the folder as it is now. Changes of its own that aren't there yet stay, and it goes on from them.
pub fn refresh(copy: &Path, folder: &Path) -> Result<()> {
    if pending(copy)? {
        return Ok(());
    }
    let base = now(folder)?;
    set(copy, &base, &base)
}

/// `git` with input, its exit code and its raw output.
fn plumb(dir: &Path, args: &[&str], index: Option<&Path>, input: &[u8]) -> Result<(i32, String, String)> {
    let mut c = Command::new("git");
    c.args(args).current_dir(dir).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Some(i) = index {
        c.env("GIT_INDEX_FILE", i);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(crate::spawn::CREATE_NO_WINDOW);
    }
    let mut ch = c.spawn().context("running git")?;
    let _ = ch.stdin.take().map(|mut s| s.write_all(input));
    let out = ch.wait_with_output()?;
    Ok((out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into(), String::from_utf8_lossy(&out.stderr).trim().into()))
}

/// The files that differ, with whether each still exists in `b`.
fn differing(root: &Path, a: &str, b: &str) -> Result<Vec<(String, bool)>> {
    let out = git(root, &["diff", "--no-renames", "--name-status", "-z", a, b])?;
    let mut it = out.split('\0').filter(|s| !s.is_empty());
    let mut files = vec![];
    while let (Some(state), Some(path)) = (it.next(), it.next()) {
        files.push((path.to_string(), state != "D"));
    }
    Ok(files)
}

/// Writes what changes from commit `a` to tree `b` into the folder; its index stays as it is.
fn write(root: &Path, a: &str, b: &str) -> Result<Vec<String>> {
    let files = differing(root, a, b)?;
    let idx = std::env::temp_dir().join(format!("relay-index-{}", uuid::Uuid::new_v4().simple()));
    let r = (|| {
        git_env(root, &["read-tree", b], &[("GIT_INDEX_FILE", &idx.to_string_lossy())])?;
        // First what goes: a file may become a folder.
        for (f, _) in files.iter().filter(|(_, there)| !there) {
            let p = root.join(f);
            if let Err(e) = std::fs::remove_file(&p) {
                if p.exists() {
                    bail!("can't delete {f}: {e}");
                }
            }
        }
        let list: String = files.iter().filter(|(_, there)| *there).map(|(f, _)| format!("{f}\0")).collect();
        let (code, _, err) = plumb(root, &["checkout-index", "-f", "-z", "--stdin"], Some(&idx), list.as_bytes())?;
        if code != 0 {
            bail!("can't write the changed files: {err}");
        }
        Ok(())
    })();
    let _ = std::fs::remove_file(&idx);
    r?;
    Ok(files.into_iter().map(|(f, _)| f).collect())
}

fn marked(copy: &Path, file: &str) -> bool {
    let text = std::fs::read(copy.join(file)).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
    text.lines().any(|l| l.starts_with("<<<<<<< ")) && text.lines().any(|l| l.starts_with(">>>>>>> "))
}

/// One at a time: each merges into what the one before it left.
static ONE: Mutex<()> = Mutex::new(());

/// Merges what changed in the copy into the folder. `clashed`: the files of its last clash, which must be resolved by now.
pub fn bring(copy: &Path, folder: &Path, clashed: &[String]) -> Result<Brought> {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let root = git_root(folder).context("not in a git repo")?;
    let base = base_of(copy)?;
    let still: Vec<String> = clashed.iter().filter(|f| marked(copy, f)).cloned().collect();
    if !still.is_empty() {
        return Ok(Brought::Clash(still));
    }
    let mine = git_tree(copy)?;
    if mine == tree(copy, &base)? {
        return Ok(Brought::Nothing);
    }
    let mine = commit(&root, &mine, Some(&base))?;
    let theirs = now(&root)?;
    let args = ["merge-tree", "--write-tree", "--name-only", "--no-messages", "-z", &format!("--merge-base={base}"), &theirs, &mine];
    let (code, out, err) = plumb(&root, &args, None, b"")?;
    let mut parts = out.split('\0').filter(|s| !s.trim().is_empty());
    let merged = parts.next().unwrap_or("").trim().to_string();
    match code {
        0 => {
            let files = write(&root, &theirs, &merged)?;
            let base = now(&root)?;
            set(copy, &base, &base)?;
            Ok(Brought::In(files))
        }
        1 => {
            let files = parts.map(String::from).collect();
            set(copy, &commit(&root, &merged, Some(&theirs))?, &theirs)?;
            Ok(Brought::Clash(files))
        }
        _ => bail!("git can't merge it: {err}"),
    }
}

/// The files changed in the copy that aren't in the folder.
pub fn changed(copy: &Path) -> Vec<String> {
    let r = (|| -> Result<_> { differing(copy, &base_of(copy)?, &git_tree(copy)?) })();
    r.unwrap_or_default().into_iter().map(|(f, _)| f).collect()
}

pub fn remove(repo: &Path, copy: &Path) -> Result<()> {
    crate::changes::worktree_discard(repo, copy, None)?;
    let _ = std::fs::remove_file(base_file(copy));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo() -> (PathBuf, PathBuf) {
        let top = std::env::temp_dir().join(format!("relay-copies-{}", uuid::Uuid::new_v4().simple()));
        let r = top.join("repo");
        std::fs::create_dir_all(r.join("sub")).unwrap();
        for a in [&["init", "-q", "-b", "main"][..], &["config", "user.name", "t"], &["config", "user.email", "t@t"], &["config", "core.autocrlf", "true"]] {
            git(&r, a).unwrap();
        }
        w(&r, ".gitignore", "bin\r\n");
        w(&r, "a.txt", "1\r\n2\r\n3\r\n4\r\n5\r\n6\r\n7\r\n8\r\n");
        w(&r, "sub/old.txt", "x\r\n");
        git(&r, &["add", "."]).unwrap();
        git(&r, &["commit", "-qm", "init"]).unwrap();
        (top, r)
    }
    fn w(d: &Path, f: &str, t: &str) {
        std::fs::write(d.join(f), t).unwrap();
    }
    fn r(d: &Path, f: &str) -> String {
        std::fs::read_to_string(d.join(f)).unwrap()
    }

    #[test]
    fn two_copies_come_together_with_the_persons_own_work() {
        let (top, repo) = repo();
        // Not committed yet, and theirs: both copies have it, and it stays.
        w(&repo, "a.txt", "1\r\nPERSON\r\n3\r\n4\r\n5\r\n6\r\n7\r\n8\r\n");
        w(&repo, "note.txt", "mine\r\n");
        git(&repo, &["add", "note.txt"]).unwrap();
        let (one, two) = (top.join("one"), top.join("two"));
        assert_eq!(make(&repo.join("sub"), &one).unwrap(), one.join("sub"));
        make(&repo, &two).unwrap();
        assert!(r(&one, "a.txt").contains("PERSON") && one.join("note.txt").exists());
        w(&one, "a.txt", &r(&one, "a.txt").replace('4', "ONE"));
        w(&two, "a.txt", &r(&two, "a.txt").replace('8', "TWO"));
        w(&two, "new é.txt", "new\r\n");
        std::fs::remove_file(two.join("sub/old.txt")).unwrap();
        std::fs::create_dir(two.join("bin")).unwrap();
        w(&two, "bin/x", "built");
        assert_eq!(bring(&one, &repo, &[]).unwrap(), Brought::In(vec!["a.txt".into()]));
        let Brought::In(mut files) = bring(&two, &repo, &[]).unwrap() else { panic!() };
        files.sort();
        assert_eq!(files, ["a.txt", "new é.txt", "sub/old.txt"]);
        assert_eq!(r(&repo, "a.txt"), "1\r\nPERSON\r\n3\r\nONE\r\n5\r\n6\r\n7\r\nTWO\r\n");
        assert!(!repo.join("sub/old.txt").exists() && !repo.join("bin").exists());
        assert_eq!(git(&repo, &["diff", "--cached", "--name-only"]).unwrap().trim(), "note.txt", "their index is as it was");
        assert_eq!(git(&repo, &["rev-list", "--count", "HEAD"]).unwrap().trim(), "1", "nothing is committed");
        assert_eq!(bring(&two, &repo, &[]).unwrap(), Brought::Nothing);
        refresh(&one, &repo).unwrap();
        assert!(r(&one, "a.txt").contains("TWO"));
        for c in [&one, &two] {
            remove(&repo, c).unwrap();
        }
        assert_eq!(git(&repo, &["worktree", "list"]).unwrap().lines().count(), 1);
    }

    #[test]
    fn a_clash_stays_in_the_copy_until_it_is_resolved() {
        let (top, repo) = repo();
        let one = top.join("one");
        make(&repo, &one).unwrap();
        w(&one, "a.txt", &r(&one, "a.txt").replace('4', "ONE"));
        w(&one, "b.txt", "b\r\n");
        w(&repo, "a.txt", &r(&repo, "a.txt").replace('4', "OTHER"));
        let clash = vec!["a.txt".to_string()];
        assert_eq!(bring(&one, &repo, &[]).unwrap(), Brought::Clash(clash.clone()));
        assert!(!r(&repo, "a.txt").contains("<<<<") && !repo.join("b.txt").exists(), "the folder is untouched");
        assert!(r(&one, "a.txt").contains("ONE") && r(&one, "a.txt").contains("OTHER"));
        assert_eq!(bring(&one, &repo, &clash).unwrap(), Brought::Clash(clash.clone()));
        refresh(&one, &repo).unwrap();
        assert!(pending(&one).unwrap() && changed(&one).len() == 2, "a later part goes on from it");
        w(&one, "a.txt", "1\r\n2\r\n3\r\nBOTH\r\n5\r\n6\r\n7\r\n8\r\n");
        assert!(matches!(bring(&one, &repo, &clash).unwrap(), Brought::In(f) if f.len() == 2));
        assert!(r(&repo, "a.txt").contains("BOTH") && repo.join("b.txt").exists() && !pending(&one).unwrap());
    }
}
