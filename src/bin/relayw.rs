//! relayw.exe: windowless supervisor started at login. Runs `relay.exe serve`
//! with no console window and restarts it if it crashes.
#![windows_subsystem = "windows"]

use std::time::{Duration, Instant};

fn main() {
    let exe = std::env::current_exe().expect("exe path").with_file_name("relay.exe");
    let mut backoff = Duration::from_secs(2);
    loop {
        let started = Instant::now();
        let mut c = std::process::Command::new(&exe);
        c.arg("serve");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let code = match c.status() {
            Ok(s) => s.code().unwrap_or(1),
            Err(_) => 1,
        };
        // 0 = clean stop, 3 = already running: don't restart.
        if code == 0 || code == 3 {
            return;
        }
        if started.elapsed() > Duration::from_secs(300) {
            backoff = Duration::from_secs(2);
        }
        std::thread::sleep(backoff);
        backoff = (backoff * 2).min(Duration::from_secs(60));
    }
}
