//! `cred:<target>` secrets from Windows Credential Manager.
//! `RELAY_SECRETS_FILE` (a JSON object) replaces it, for tests.

use anyhow::{Context, Result, bail};

fn file_store() -> Option<std::path::PathBuf> {
    std::env::var("RELAY_SECRETS_FILE").ok().filter(|s| !s.is_empty()).map(Into::into)
}

pub fn get(target: &str) -> Result<Option<String>> {
    if let Some(f) = file_store() {
        let text = std::fs::read_to_string(&f).unwrap_or_else(|_| "{}".into());
        let v: serde_json::Value = serde_json::from_str(&text)?;
        return Ok(v.get(target).and_then(|x| x.as_str()).map(String::from));
    }
    os::read(target)
}

pub fn set(target: &str, secret: &str) -> Result<()> {
    if let Some(f) = file_store() {
        let text = std::fs::read_to_string(&f).unwrap_or_else(|_| "{}".into());
        let mut v: serde_json::Value = serde_json::from_str(&text)?;
        v[target] = serde_json::Value::String(secret.to_string());
        std::fs::write(&f, serde_json::to_string_pretty(&v)?)?;
        return Ok(());
    }
    os::write(target, secret)
}

/// Resolve an env value: `cred:<target>` reads the secret, anything else is literal.
pub fn resolve(value: &str) -> Result<String> {
    match value.strip_prefix("cred:") {
        Some(t) => get(t)?.with_context(|| {
            format!("secret '{t}' not found in Credential Manager (store it with: relay secret set {t})")
        }),
        None => Ok(value.to_string()),
    }
}

#[cfg(windows)]
mod os {
    use super::*;
    use windows::Win32::Security::Credentials::{
        CRED_FLAGS, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredFree, CredReadW, CredWriteW,
    };
    use windows::core::{HSTRING, PWSTR};

    pub fn read(target: &str) -> Result<Option<String>> {
        let name = HSTRING::from(target);
        let mut out: *mut CREDENTIALW = std::ptr::null_mut();
        unsafe {
            if CredReadW(&name, CRED_TYPE_GENERIC, None, &mut out).is_err() {
                return Ok(None);
            }
            let c = &*out;
            let bytes = std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize);
            let s = String::from_utf8_lossy(bytes).to_string();
            CredFree(out as *const _);
            Ok(Some(s))
        }
    }

    pub fn write(target: &str, secret: &str) -> Result<()> {
        let mut name: Vec<u16> = target.encode_utf16().chain(Some(0)).collect();
        let mut user: Vec<u16> = "relay".encode_utf16().chain(Some(0)).collect();
        let mut blob = secret.as_bytes().to_vec();
        let cred = CREDENTIALW {
            Flags: CRED_FLAGS(0),
            Type: CRED_TYPE_GENERIC,
            TargetName: PWSTR(name.as_mut_ptr()),
            CredentialBlobSize: blob.len() as u32,
            CredentialBlob: blob.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            UserName: PWSTR(user.as_mut_ptr()),
            ..Default::default()
        };
        unsafe { CredWriteW(&cred, 0) }.context("CredWriteW failed")?;
        Ok(())
    }
}

#[cfg(not(windows))]
mod os {
    use super::*;
    pub fn read(_t: &str) -> Result<Option<String>> {
        Ok(None)
    }
    pub fn write(_t: &str, _s: &str) -> Result<()> {
        bail!("Credential Manager is only available on Windows; set RELAY_SECRETS_FILE")
    }
}

#[allow(unused_imports)]
use bail as _;
