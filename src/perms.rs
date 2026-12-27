//! Permission modes (design section 5).

use crate::provider::{Mode, Provider};

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct ModeChoice {
    /// The mode that will run; None = the CLI's own behaviour (no permission system).
    pub mode: Option<Mode>,
    pub args: Vec<String>,
}

/// Pick the effective mode and its CLI args.
/// - No mode requested: the provider's `auto`, else `allow` (capped by `max`);
///   a provider with no permission system just runs.
/// - A requested mode: min(requested, max), then the next stricter flag the
///   provider has; never a looser one.
/// - "answer" is a command of its own (`[answer]`), with no other mode in its place.
pub fn resolve(p: &Provider, requested: Option<Mode>) -> Result<ModeChoice, String> {
    if requested == Some(Mode::Answer) {
        return if p.can_answer() { Ok(ModeChoice { mode: requested, args: vec![] }) } else { Err(format!("no_answer_mode: {} has no [answer] section", p.name)) };
    }
    if p.is_builtin_runner() {
        // No tools: every mode is satisfied.
        return Ok(ModeChoice { mode: requested, args: vec![] });
    }
    let Some(perm) = &p.permissions else {
        return match requested {
            Some(Mode::Readonly) => Err(format!("no_readonly_mode: {}", p.name)),
            Some(m) => Err(format!("no_{}_mode: {} has no [permissions] section", m.as_str(), p.name)),
            None => Ok(ModeChoice { mode: None, args: vec![] }),
        };
    };
    let max = perm.max.unwrap_or(Mode::Auto);
    let target = match requested {
        Some(m) => m.min(max),
        None => {
            let want = if perm.auto.is_some() { Mode::Auto } else { Mode::Allow };
            want.min(max)
        }
    };
    for m in Mode::ALL.iter().rev().filter(|m| **m <= target) {
        if let Some(args) = perm.flag(*m) {
            return Ok(ModeChoice { mode: Some(*m), args: args.clone() });
        }
    }
    match requested {
        Some(Mode::Readonly) | None if target == Mode::Readonly => Err(format!("no_readonly_mode: {}", p.name)),
        Some(m) => Err(format!("no_{}_mode: {} has no flag for {} or anything stricter", m.as_str(), p.name, m.as_str())),
        None => Ok(ModeChoice { mode: None, args: vec![] }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::PermSec;

    fn prov(perm: Option<PermSec>) -> Provider {
        Provider { name: "p".into(), run: vec!["x".into()], permissions: perm, ..Default::default() }
    }
    fn v(s: &str) -> Option<Vec<String>> {
        Some(vec![s.to_string()])
    }

    #[test]
    fn default_prefers_auto_then_allow() {
        let p = prov(Some(PermSec { max: Some(Mode::Auto), readonly: v("ro"), ask: v("ask"), auto: v("auto"), allow: v("allow") }));
        assert_eq!(resolve(&p, None).unwrap().args, vec!["auto"]);
        let p = prov(Some(PermSec { max: Some(Mode::Allow), readonly: v("ro"), ask: None, auto: None, allow: v("allow") }));
        assert_eq!(resolve(&p, None).unwrap().args, vec!["allow"]);
        let p = prov(None);
        assert_eq!(resolve(&p, None).unwrap(), ModeChoice { mode: None, args: vec![] });
    }

    #[test]
    fn requested_is_capped_and_never_looser() {
        let p = prov(Some(PermSec { max: Some(Mode::Auto), readonly: None, ask: v("ask"), auto: v("auto"), allow: v("allow") }));
        assert_eq!(resolve(&p, Some(Mode::Allow)).unwrap().mode, Some(Mode::Auto));
        assert!(resolve(&p, Some(Mode::Readonly)).unwrap_err().starts_with("no_readonly_mode"));
        let p = prov(Some(PermSec { max: Some(Mode::Allow), readonly: v("ro"), ask: None, auto: v("auto"), allow: v("allow") }));
        assert_eq!(resolve(&p, Some(Mode::Ask)).unwrap().mode, Some(Mode::Readonly));
    }

    #[test]
    fn answer_is_never_another_mode() {
        let mut p = prov(Some(PermSec { max: Some(Mode::Allow), readonly: v("ro"), ask: v("ask"), auto: v("auto"), allow: v("allow") }));
        assert!(resolve(&p, Some(Mode::Answer)).unwrap_err().starts_with("no_answer_mode: p"));
        assert!(resolve(&prov(None), Some(Mode::Answer)).is_err());
        p.answer = Some(crate::provider::AnswerSec { run: vec!["x".into()], ..Default::default() });
        assert_eq!(resolve(&p, Some(Mode::Answer)).unwrap(), ModeChoice { mode: Some(Mode::Answer), args: vec![] });
        // The other modes are as they were, also where one is missing.
        assert_eq!(resolve(&p, None).unwrap().args, vec!["auto"]);
        p.permissions.as_mut().unwrap().readonly = None;
        assert!(resolve(&p, Some(Mode::Readonly)).unwrap_err().starts_with("no_readonly_mode"));
    }

    #[test]
    fn builtin_runner_fits_every_mode() {
        let p = Provider { name: "o".into(), runner: Some("ollama-api".into()), ..Default::default() };
        assert!(resolve(&p, Some(Mode::Readonly)).is_ok());
        assert!(resolve(&p, Some(Mode::Answer)).is_ok());
    }
}
