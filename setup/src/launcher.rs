//! Relay.exe in the `app` folder: opens Relay's screen in a terminal and ends. The Start menu and My Apps open this one.
//! An update may close it at any time, so it is never the service, which runs from the `bin` folder.
#![windows_subsystem = "windows"]

mod place;

fn main() {
    use std::os::windows::process::CommandExt;
    let relay = place::root().join("bin").join("relay.exe");
    let home = std::env::var("USERPROFILE").unwrap_or_else(|_| ".".into());
    let started = std::process::Command::new(&relay).current_dir(home).creation_flags(0x10 /* CREATE_NEW_CONSOLE */).spawn();
    if let Err(e) = started {
        place::say(&format!("Relay could not be opened.\n\n{}\n{e}\n\nInstall Relay again to repair it.", relay.display()), true);
        std::process::exit(1);
    }
}
