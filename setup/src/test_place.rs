//! For test.py, in a build with `--features test`: what setup changes outside Relay's own folder goes to a test place.
//! RELAY_SETUP_TEST is that folder and RELAY_SETUP_TEST_KEY its registry key. In the build for people all this is empty.

use std::path::{Path, PathBuf};

pub const ON: bool = cfg!(feature = "test");

fn var(name: &str) -> Option<String> {
    if ON { Some(std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"))) } else { None }
}

pub fn hkcu(key: &str) -> String {
    match var("RELAY_SETUP_TEST_KEY") {
        Some(k) => format!(r"{k}\{key}"),
        None => key.into(),
    }
}

pub fn start_menu() -> Option<PathBuf> {
    var("RELAY_SETUP_TEST").map(|d| Path::new(&d).join("Start Menu"))
}

/// `relay install` writes the registry with reg.exe. Windows looks beside a program first, so the test's own one is found there.
pub fn add_to(unpacked: &Path) {
    if let Some(d) = var("RELAY_SETUP_TEST") {
        std::fs::copy(Path::new(&d).join("reg.exe"), unpacked.join("reg.exe")).expect("the test's reg.exe");
        for f in ["relay.exe", "relayw.exe"] {
            let other = Path::new(&d).join("instead").join(f);
            if other.exists() {
                std::fs::copy(other, unpacked.join(f)).expect("the test's program");
            }
        }
    }
}

pub fn env(c: &mut std::process::Command) {
    if ON {
        c.envs(std::env::vars().filter(|(k, _)| k.starts_with("RELAY_")));
    }
}

pub fn yes() -> Option<bool> {
    if ON { Some(std::env::var("RELAY_SETUP_TEST_YES").is_ok()) } else { None }
}
