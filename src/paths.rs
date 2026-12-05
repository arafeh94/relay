//! Data dir layout. `RELAY_HOME` overrides the default `%LOCALAPPDATA%\Relay`
//! (tests use it).

use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct Paths {
    pub root: PathBuf,
}

impl Paths {
    pub fn from_env() -> Paths {
        if let Ok(h) = std::env::var("RELAY_HOME") {
            if !h.trim().is_empty() {
                return Paths { root: PathBuf::from(h) };
            }
        }
        let base = dirs::data_local_dir().unwrap_or_else(|| PathBuf::from("."));
        Paths { root: base.join("Relay") }
    }
    pub fn at(root: impl Into<PathBuf>) -> Paths {
        Paths { root: root.into() }
    }
    pub fn relay_toml(&self) -> PathBuf {
        self.root.join("relay.toml")
    }
    pub fn routes_toml(&self) -> PathBuf {
        self.root.join("routes.toml")
    }
    pub fn providers(&self) -> PathBuf {
        self.root.join("providers")
    }
    pub fn templates(&self) -> PathBuf {
        self.root.join("providers").join("templates")
    }
    /// Helper scripts some starters run (written by `relay install`).
    pub fn scripts(&self) -> PathBuf {
        self.root.join("scripts")
    }
    pub fn db(&self) -> PathBuf {
        self.root.join("relay.db")
    }
    pub fn logs(&self) -> PathBuf {
        self.root.join("logs")
    }
    pub fn tasks(&self) -> PathBuf {
        self.root.join("tasks")
    }
    pub fn task_dir(&self, id: &str) -> PathBuf {
        self.tasks().join(id)
    }
    pub fn worktrees(&self) -> PathBuf {
        self.root.join("worktrees")
    }
    /// Empty folder `ask` runs in when no cwd is given.
    pub fn scratch(&self) -> PathBuf {
        self.root.join("scratch")
    }
    pub fn stdio_key(&self) -> PathBuf {
        self.root.join("stdio.key")
    }
    pub fn ensure(&self) -> std::io::Result<()> {
        for d in [self.root.clone(), self.providers(), self.logs(), self.tasks(), self.worktrees(), self.scratch()] {
            std::fs::create_dir_all(d)?;
        }
        Ok(())
    }
}
