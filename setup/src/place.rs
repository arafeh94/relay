//! What both programs need: where Relay is, and a message.

use std::path::PathBuf;

/// Relay's data folder, as `relay` itself finds it (src/paths.rs).
pub fn root() -> PathBuf {
    match std::env::var("RELAY_HOME") {
        Ok(h) if !h.trim().is_empty() => h.into(),
        _ => PathBuf::from(std::env::var("LOCALAPPDATA").unwrap_or_else(|_| ".".into())).join("Relay"),
    }
}

pub fn say(text: &str, problem: bool) {
    use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_ICONINFORMATION, MB_SETFOREGROUND, MessageBoxW};
    let icon = if problem { MB_ICONERROR } else { MB_ICONINFORMATION };
    unsafe { MessageBoxW(None, &windows::core::HSTRING::from(text), windows::core::w!("Relay"), icon | MB_SETFOREGROUND) };
}
