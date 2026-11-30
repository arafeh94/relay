//! `[auth] ok` matchers (same rules for every provider) and limit detection.

use anyhow::{Result, bail};
use chrono::{DateTime, Duration, Local, NaiveTime, TimeZone, Utc};
use regex::{Regex, RegexBuilder};

#[derive(Debug, Clone)]
pub enum AuthOk {
    Exit0,
    Regex(Regex),
    Json(String),
    Env(String),
}

impl AuthOk {
    pub fn parse(s: &str) -> Result<AuthOk> {
        let s = s.trim();
        Ok(if s.is_empty() || s == "exit0" {
            AuthOk::Exit0
        } else if let Some(r) = s.strip_prefix("regex:") {
            AuthOk::Regex(RegexBuilder::new(r).case_insensitive(true).build()?)
        } else if let Some(j) = s.strip_prefix("json:") {
            if !j.contains('=') && j.trim().is_empty() {
                bail!("json: matcher needs a path, e.g. json:loggedIn=true");
            }
            AuthOk::Json(j.to_string())
        } else if let Some(e) = s.strip_prefix("env:") {
            AuthOk::Env(e.trim().to_string())
        } else {
            bail!("[auth] ok must be exit0, regex:<re>, json:<path>=<value> or env:<NAME> (got '{s}')")
        })
    }

    /// Decide from a finished auth command.
    pub fn judge(&self, exit_ok: bool, stdout: &str, stderr: &str) -> bool {
        match self {
            AuthOk::Exit0 => exit_ok,
            AuthOk::Regex(r) => r.is_match(stdout) || r.is_match(stderr),
            AuthOk::Json(spec) => {
                let Ok(v) = serde_json::from_str::<serde_json::Value>(stdout.trim()) else {
                    return false;
                };
                crate::fieldpath::FieldSpec::parse(spec).matches(&v)
            }
            AuthOk::Env(_) => false,
        }
    }
}

/// Does any limit pattern match this failure text?
pub fn is_limit(patterns: &[String], text: &str) -> bool {
    patterns.iter().any(|p| {
        RegexBuilder::new(p)
            .case_insensitive(true)
            .build()
            .map(|r| r.is_match(text))
            .unwrap_or(false)
    })
}

/// Parse a reset time with the provider's `[limits] reset` regex (first group).
pub fn parse_reset(reset_re: &str, text: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let re = RegexBuilder::new(reset_re).case_insensitive(true).build().ok()?;
    let caps = re.captures(text)?;
    let s = caps.get(1).map(|m| m.as_str()).unwrap_or(caps.get(0)?.as_str());
    parse_time_text(s.trim(), now)
}

/// Best-effort: RFC 3339, epoch seconds, durations ("2h 5m", "45 minutes"),
/// or a clock time ("3pm", "15:00", "3:30 PM") taken as the next such local time.
pub fn parse_time_text(s: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let s = s.trim().trim_end_matches(['.', ')', ',']);
    if let Ok(t) = DateTime::parse_from_rfc3339(s) {
        return Some(t.with_timezone(&Utc));
    }
    if let Ok(n) = s.parse::<i64>() {
        if n > 1_000_000_000 {
            let secs = if n > 100_000_000_000 { n / 1000 } else { n };
            return Utc.timestamp_opt(secs, 0).single();
        }
    }
    let dur = Regex::new(r"(?i)(\d+(?:\.\d+)?)\s*(d|days?|h|hrs?|hours?|m|mins?|minutes?|s|secs?|seconds?)\b").unwrap();
    let mut total = 0f64;
    let mut any = false;
    for c in dur.captures_iter(s) {
        let n: f64 = c[1].parse().ok()?;
        let unit = c[2].to_ascii_lowercase();
        let mult = match unit.chars().next()? {
            'd' => 86400.0,
            'h' => 3600.0,
            'm' => 60.0,
            _ => 1.0,
        };
        total += n * mult;
        any = true;
    }
    if any && !Regex::new(r"(?i)\d\s*(am|pm)|\d:\d\d").unwrap().is_match(s) {
        return Some(now + Duration::seconds(total as i64));
    }
    let clock = Regex::new(r"(?i)\b(\d{1,2})(?::(\d{2}))?\s*(am|pm)?\b").unwrap();
    let c = clock.captures(s)?;
    let mut h: u32 = c[1].parse().ok()?;
    let m: u32 = c.get(2).map(|x| x.as_str().parse().unwrap_or(0)).unwrap_or(0);
    match c.get(3).map(|x| x.as_str().to_ascii_lowercase()) {
        Some(ap) if ap == "pm" && h < 12 => h += 12,
        Some(ap) if ap == "am" && h == 12 => h = 0,
        None if c.get(2).is_none() => return None, // a bare number is not a time
        _ => {}
    }
    let t = NaiveTime::from_hms_opt(h, m, 0)?;
    let local_now = now.with_timezone(&Local);
    let mut day = local_now.date_naive();
    loop {
        let cand = Local.from_local_datetime(&day.and_time(t)).single()?;
        if cand > local_now {
            return Some(cand.with_timezone(&Utc));
        }
        day = day.succ_opt()?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_matchers() {
        assert!(AuthOk::parse("json:loggedIn=true").unwrap().judge(true, "{\"loggedIn\": true}", ""));
        assert!(!AuthOk::parse("json:loggedIn=true").unwrap().judge(true, "{\"loggedIn\": false}", ""));
        assert!(AuthOk::parse("regex:logged in").unwrap().judge(false, "", "You are Logged In"));
        assert!(AuthOk::parse("").unwrap().judge(true, "", ""));
        assert!(AuthOk::parse("bogus").is_err());
    }

    #[test]
    fn reset_times() {
        let now = Utc::now();
        let t = parse_reset("resets? (?:at|in) (.+)", "Limit hit, resets in 2h 30m", now).unwrap();
        assert_eq!((t - now).num_minutes(), 150);
        let t = parse_reset("resets? (?:at|in) (.+)", "resets at 3pm", now).unwrap();
        assert!(t > now && (t - now).num_hours() <= 24);
        assert!(parse_time_text("2027-01-01T00:00:00Z", now).is_some());
        assert!(parse_time_text("soon", now).is_none());
    }
}
