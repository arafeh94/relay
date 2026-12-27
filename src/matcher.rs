//! `[auth] ok` matchers (same rules for every provider) and limit detection.

use anyhow::{Result, bail};
use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, NaiveTime, TimeZone, Utc};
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

/// Said by CLIs whatever their file lists: "You've hit your weekly limit · resets 1am (Asia/Beirut)".
const LIMIT: &str = r"\b(?:hit|reached) your [\w -]{0,40}limit";
const RESET: &str = r"\bresets?\s+(?:at\s+|in\s+|on\s+)?([^.\n\x22]+)";

/// Does any limit pattern match this failure text?
pub fn is_limit(patterns: &[String], text: &str) -> bool {
    patterns.iter().map(String::as_str).chain([LIMIT]).any(|p| {
        RegexBuilder::new(p)
            .case_insensitive(true)
            .build()
            .map(|r| r.is_match(text))
            .unwrap_or(false)
    })
}

/// When the limit ends: by the provider's `[limits] reset` regex, else as they usually say it.
pub fn reset_time(own: Option<&str>, text: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    own.and_then(|r| parse_reset(r, text, now)).or_else(|| parse_reset(RESET, text, now))
}

/// Parse a reset time with a regex (first group).
pub fn parse_reset(reset_re: &str, text: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let re = RegexBuilder::new(reset_re).case_insensitive(true).build().ok()?;
    let caps = re.captures(text)?;
    let s = caps.get(1).map(|m| m.as_str()).unwrap_or(caps.get(0)?.as_str());
    parse_time_text(s.trim(), now)
}

/// Best-effort: RFC 3339, epoch seconds, durations ("2h 5m", "45 minutes"),
/// a clock time ("3pm", "15:00", "3:30 PM") taken as the next such local time, or one on a day ("Dec 29 at 1am").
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
    let day = Regex::new(r"(?i)\b(jan|feb|mar|apr|may|jun|jul|aug|sep|oct|nov|dec)[a-z]*\.?\s+(\d{1,2})(?:st|nd|rd|th)?\b(?:,?\s+(\d{4})\b)?").unwrap();
    if let Some(c) = day.captures(s) {
        let local = now.with_timezone(&Local);
        let month = "janfebmaraprmayjunjulaugsepoctnovdec".find(&c[1].to_ascii_lowercase())? as u32 / 3 + 1;
        let year = c.get(3).map_or(Some(local.year()), |y| y.as_str().parse().ok())?;
        let at = clock_of(&s[c.get(0)?.end()..]).unwrap_or(NaiveTime::MIN);
        let on = |y| NaiveDate::from_ymd_opt(y, month, c[2].parse().ok()?).and_then(|d| Local.from_local_datetime(&d.and_time(at)).earliest());
        let t = on(year)?;
        // Said without a year in December, January is the next one.
        let t = if c.get(3).is_none() && t < local - Duration::days(180) { on(year + 1)? } else { t };
        return Some(t.with_timezone(&Utc));
    }
    // "2h30m" is two of them.
    let apart = Regex::new(r"(?i)([a-z])(\d)").unwrap().replace_all(s, "$1 $2").into_owned();
    let dur = Regex::new(r"(?i)(\d+(?:\.\d+)?)\s*(d|days?|h|hrs?|hours?|m|mins?|minutes?|s|secs?|seconds?)\b").unwrap();
    let mut total = 0f64;
    let mut any = false;
    for c in dur.captures_iter(&apart) {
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
    let t = clock_of(s)?;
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

/// "3pm", "15:00", "3:30 PM".
fn clock_of(s: &str) -> Option<NaiveTime> {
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
    NaiveTime::from_hms_opt(h, m, 0)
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
        assert_eq!((parse_time_text("2h30m", now).unwrap() - now).num_minutes(), 150);
    }

    #[test]
    fn a_weekly_limit_and_when_it_ends() {
        let now = Local.with_ymd_and_hms(2026, 12, 27, 14, 0, 0).unwrap().with_timezone(&Utc);
        let at = |d, h, m| Some(Local.with_ymd_and_hms(2026, 12, d, h, m, 0).unwrap().with_timezone(&Utc));
        let old = Some(r#"resets? (?:at|in) ([^.\n"]+)"#); // as in the files already installed
        for (said, want) in [
            ("You've hit your weekly limit · resets 1am (Asia/Beirut)", at(28, 1, 0)),
            ("You've hit your limit · resets Dec 29 at 3:30pm (Asia/Beirut)", at(29, 15, 30)),
            ("You've hit your session limit · resets 11:59pm", at(27, 23, 59)),
            ("Claude usage limit reached. Your limit resets in 2h.", at(27, 16, 0)),
        ] {
            assert!(is_limit(&["limit reached".into()], said), "{said}");
            assert_eq!(reset_time(old, said, now), want, "{said}");
        }
        let jan = parse_time_text("Jan 2, 9am", now).unwrap().with_timezone(&Local);
        assert_eq!((jan.year(), jan.month(), jan.day()), (2027, 1, 2));
        assert!(!is_limit(&[], "the page rate limits its callers"));
    }
}
