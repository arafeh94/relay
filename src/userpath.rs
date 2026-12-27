//! The user PATH (HKCU\Environment\Path): `relay install` adds `<data>\bin` so
//! typing `relay` works in any new terminal; `relay uninstall` takes it out.
//!
//! Read and written with reg.exe (as autostart is), which keeps the value's type
//! and leaves `%VAR%` entries unexpanded.

use anyhow::{Context, Result, bail};
use std::path::Path;

const ENV_KEY: &str = r"HKCU\Environment";

fn norm(entry: &str) -> String {
    entry.trim().trim_matches('"').trim_end_matches(['\\', '/']).to_lowercase()
}

/// Is `dir` one of the `;`-separated entries of `value` (case and trailing slash ignored)?
pub fn contains(value: &str, dir: &str) -> bool {
    let d = norm(dir);
    value.split(';').any(|e| !e.trim().is_empty() && norm(e) == d)
}

/// `value` with `dir` appended, or `None` if it's already there.
pub fn with_dir(value: &str, dir: &str) -> Option<String> {
    if contains(value, dir) {
        return None;
    }
    let base = value.trim_end_matches(';');
    Some(if base.trim().is_empty() { dir.to_string() } else { format!("{base};{dir}") })
}

/// `value` without `dir`, or `None` if it wasn't there.
pub fn without_dir(value: &str, dir: &str) -> Option<String> {
    if !contains(value, dir) {
        return None;
    }
    let d = norm(dir);
    Some(value.split(';').filter(|e| e.trim().is_empty() || norm(e) != d).collect::<Vec<_>>().join(";").trim_end_matches(';').to_string())
}

/// Parse `reg query HKCU\Environment /v Path` output into (type, value).
pub fn parse_query(out: &str) -> Option<(String, String)> {
    for line in out.lines() {
        let t = line.trim_start();
        let Some(rest) = t.strip_prefix("Path").or_else(|| t.strip_prefix("PATH")) else { continue };
        let rest = rest.trim_start();
        let Some(ty) = rest.split_whitespace().next().filter(|w| w.starts_with("REG_")) else { continue };
        let value = rest[ty.len()..].trim_start_matches([' ', '\t']).to_string();
        return Some((ty.to_string(), value));
    }
    None
}

fn read() -> Result<Option<(String, String)>> {
    let out = std::process::Command::new("reg").args(["query", ENV_KEY, "/v", "Path"]).output().context("reg.exe")?;
    if !out.status.success() {
        return Ok(None); // no user PATH yet
    }
    Ok(parse_query(&String::from_utf8_lossy(&out.stdout)))
}

/// The folders on PATH as a terminal opened now has it: what was installed since Relay started may be in a new one.
pub fn now() -> Vec<std::path::PathBuf> {
    if !cfg!(windows) {
        return vec![];
    }
    let mut out = vec![];
    for key in [r"HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\Environment", ENV_KEY] {
        let mut cmd = std::process::Command::new("reg");
        cmd.args(["query", key, "/v", "Path"]);
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut cmd, crate::spawn::CREATE_NO_WINDOW);
        let Some((_, value)) = cmd.output().ok().and_then(|o| parse_query(&String::from_utf8_lossy(&o.stdout))) else { continue };
        out.extend(value.split(';').map(|e| expanded(e.trim().trim_matches('"'))).filter(|e| !e.is_empty()).map(std::path::PathBuf::from));
    }
    out
}

/// `%NAME%` replaced by the environment's value; one that isn't set stays.
fn expanded(entry: &str) -> String {
    let mut parts = entry.split('%');
    let mut out = parts.next().unwrap_or("").to_string();
    while let Some(name) = parts.next() {
        match (std::env::var(name), parts.next()) {
            (Ok(v), Some(rest)) => out += &(v + rest),
            (Err(_), Some(rest)) => out += &format!("%{name}%{rest}"),
            (_, None) => out += &format!("%{name}"),
        }
    }
    out
}

fn write(ty: &str, value: &str) -> Result<()> {
    let out = std::process::Command::new("reg")
        .args(["add", ENV_KEY, "/v", "Path", "/t", ty, "/d", value, "/f"])
        .output()
        .context("reg.exe")?;
    if !out.status.success() {
        bail!("reg add failed: {}", String::from_utf8_lossy(&out.stderr));
    }
    broadcast();
    Ok(())
}

/// Tell Explorer (and so every terminal started after this) that the environment changed.
fn broadcast() {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE};
        let name: Vec<u16> = "Environment\0".encode_utf16().collect();
        let _ = SendMessageTimeoutW(HWND_BROADCAST, WM_SETTINGCHANGE, WPARAM(0), LPARAM(name.as_ptr() as isize), SMTO_ABORTIFHUNG, 3000, None);
    }
}

/// Add `dir` to the user PATH. Returns a line for the install report.
pub fn add(dir: &Path) -> Result<String> {
    let d = dir.display().to_string();
    let (ty, value) = read()?.unwrap_or_else(|| ("REG_EXPAND_SZ".into(), String::new()));
    match with_dir(&value, &d) {
        None => Ok(format!("PATH: {d} (already there)")),
        Some(v) => {
            write(&ty, &v)?;
            Ok(format!("PATH: added {d} (open a new terminal, then type `relay`)"))
        }
    }
}

/// Take `dir` out of the user PATH (uninstall). Returns whether it was there.
pub fn remove(dir: &Path) -> Result<bool> {
    let Some((ty, value)) = read()? else { return Ok(false) };
    match without_dir(&value, &dir.display().to_string()) {
        None => Ok(false),
        Some(v) => {
            write(&ty, &v)?;
            Ok(true)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_are_expanded() {
        let root = std::env::var("PATH").unwrap();
        assert_eq!(expanded(r"%PATH%\x"), format!(r"{root}\x"));
        assert_eq!(expanded(r"C:\a;%NOT_SET_9%\b"), r"C:\a;%NOT_SET_9%\b");
        assert_eq!(expanded("50%"), "50%");
    }

    const BIN: &str = r"C:\Users\A\AppData\Local\Relay\bin";

    #[test]
    fn adds_once() {
        assert_eq!(with_dir(r"C:\x;%USERPROFILE%\y", BIN).unwrap(), format!(r"C:\x;%USERPROFILE%\y;{BIN}"));
        assert_eq!(with_dir(r"C:\x;", BIN).unwrap(), format!(r"C:\x;{BIN}"));
        assert_eq!(with_dir("", BIN).unwrap(), BIN);
        assert!(with_dir(&format!(r"C:\x;{}\", BIN.to_uppercase()), BIN).is_none());
        assert!(with_dir(&format!("\"{BIN}\";C:\\x"), BIN).is_none());
    }

    #[test]
    fn removes_only_ours() {
        let v = format!(r"C:\x;{BIN};%USERPROFILE%\y");
        assert_eq!(without_dir(&v, BIN).unwrap(), r"C:\x;%USERPROFILE%\y");
        assert_eq!(without_dir(&format!(r"C:\x;{BIN}"), BIN).unwrap(), r"C:\x");
        assert!(without_dir(r"C:\x;C:\Relay\binx", BIN).is_none());
    }

    #[test]
    fn parses_reg_query() {
        let out = "\r\nHKEY_CURRENT_USER\\Environment\r\n    Path    REG_EXPAND_SZ    C:\\x;%USERPROFILE%\\My Tools\\bin;\r\n\r\n";
        let (ty, v) = parse_query(out).unwrap();
        assert_eq!(ty, "REG_EXPAND_SZ");
        assert_eq!(v, "C:\\x;%USERPROFILE%\\My Tools\\bin;");
        assert!(parse_query("ERROR: nothing").is_none());
    }
}
