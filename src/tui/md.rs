//! Turning text into terminal lines: wrapping, a small markdown subset (code
//! blocks, `code`, **bold**, headings), and tool steps read from a task's raw
//! CLI events.

use super::theme::*;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use serde_json::Value;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub fn width(s: &str) -> usize {
    UnicodeWidthStr::width(s)
}

/// Wrap styled text to `max` columns. `first` starts the first line, `cont`
/// every following one (both count toward the width).
pub fn wrap(segs: &[(String, Style)], max: usize, first: &[Span<'static>], cont: &[Span<'static>]) -> Vec<Line<'static>> {
    let pw = |p: &[Span<'static>]| p.iter().map(|s| width(&s.content)).sum::<usize>();
    let mut lines = Vec::new();
    let mut cur: Vec<Span<'static>> = first.to_vec();
    let mut used = pw(first);
    let mut avail = max.max(pw(first) + 4);
    // Words keep their style; spaces between them may break.
    let mut words: Vec<(String, Style)> = Vec::new();
    for (text, st) in segs {
        let mut w = String::new();
        for ch in text.chars() {
            if ch == ' ' {
                if !w.is_empty() {
                    words.push((std::mem::take(&mut w), *st));
                }
                words.push((" ".into(), *st));
            } else {
                w.push(ch);
            }
        }
        if !w.is_empty() {
            words.push((w, *st));
        }
    }
    for (w, st) in words {
        let ww = width(&w);
        if w == " " {
            if used < avail {
                cur.push(Span::styled(" ", st));
                used += 1;
            }
            continue;
        }
        if used + ww > avail && used > pw(if lines.is_empty() { first } else { cont }) {
            // trailing spaces off, then a new line
            while cur.last().is_some_and(|s| s.content == " ") {
                cur.pop();
            }
            lines.push(Line::from(std::mem::take(&mut cur)));
            cur = cont.to_vec();
            used = pw(cont);
            avail = max.max(used + 4);
        }
        if used + ww > avail {
            // a word longer than the line: cut it
            let mut part = String::new();
            for ch in w.chars() {
                let cw = ch.width().unwrap_or(0);
                if used + width(&part) + cw > avail {
                    cur.push(Span::styled(std::mem::take(&mut part), st));
                    lines.push(Line::from(std::mem::take(&mut cur)));
                    cur = cont.to_vec();
                    used = pw(cont);
                }
                part.push(ch);
            }
            used += width(&part);
            cur.push(Span::styled(part, st));
        } else {
            used += ww;
            cur.push(Span::styled(w, st));
        }
    }
    lines.push(Line::from(cur));
    lines
}

/// `code` and **bold** inside one line of prose.
pub fn inline(text: &str, base: Style) -> Vec<(String, Style)> {
    let mut out = Vec::new();
    let mut buf = String::new();
    let (mut code, mut bold) = (false, false);
    let mut chars = text.chars().peekable();
    let style = |code: bool, bold: bool| {
        let mut s = if code { base.fg(ACCENT) } else { base };
        if bold {
            s = s.add_modifier(Modifier::BOLD);
        }
        s
    };
    while let Some(c) = chars.next() {
        if c == '`' {
            out.push((std::mem::take(&mut buf), style(code, bold)));
            code = !code;
        } else if c == '*' && chars.peek() == Some(&'*') && !code {
            chars.next();
            out.push((std::mem::take(&mut buf), style(code, bold)));
            bold = !bold;
        } else {
            buf.push(c);
        }
    }
    out.push((buf, style(code, bold)));
    out.retain(|(t, _)| !t.is_empty());
    out
}

/// An answer as lines: a "● " marker on the first line, text indented under it,
/// code blocks on a darker band.
pub fn answer(text: &str, max: usize, marker: Span<'static>) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    let mut in_code = false;
    let mut first = true;
    let indent = vec![Span::raw("  ")];
    for raw in text.trim_end().lines() {
        let lead: Vec<Span<'static>> = if first { vec![marker.clone()] } else { indent.clone() };
        if raw.trim_start().starts_with("```") {
            in_code = !in_code;
            if in_code && !first {
                // a blank band line opens the block
            }
            if first {
                out.push(Line::from(lead));
                first = false;
            }
            continue;
        }
        first = false;
        if in_code {
            let code = raw.replace('\t', "    ");
            let st = Style::default().fg(TEXT).bg(CODE_BG);
            let mut l = lead;
            l.push(Span::styled(" ", st));
            let room = max.saturating_sub(4);
            let shown: String = if width(&code) > room { code.chars().take(room.saturating_sub(1)).collect::<String>() + "…" } else { code.clone() };
            let pad = room.saturating_sub(width(&shown));
            l.push(Span::styled(format!("{shown}{} ", " ".repeat(pad)), st));
            out.push(Line::from(l));
            continue;
        }
        let t = raw.trim_end();
        if t.is_empty() {
            out.push(Line::from(lead));
            continue;
        }
        let (body, st) = match t.trim_start().strip_prefix('#') {
            Some(h) => (h.trim_start_matches('#').trim().to_string(), Style::default().fg(TEXT).add_modifier(Modifier::BOLD)),
            None => (t.to_string(), Style::default().fg(TEXT)),
        };
        // keep a list item's text aligned under its bullet
        let bullet = body.trim_start().starts_with("- ") || body.trim_start().starts_with("* ");
        let lead_ws = body.len() - body.trim_start().len();
        let mut cont = indent.clone();
        if bullet {
            cont.push(Span::raw(" ".repeat(lead_ws + 2)));
        }
        out.extend(wrap(&inline(&body, st), max, &lead, &cont));
    }
    if out.is_empty() {
        out.push(Line::from(vec![marker]));
    }
    out
}

// ---------- tool steps from raw CLI events ----------

#[derive(Debug, Clone, PartialEq)]
pub struct ToolStep {
    pub id: Option<String>,
    pub name: String,
    pub arg: String,
    /// What an edit changes: ('-' | '+' | ' ', line).
    pub diff: Vec<(char, String)>,
}

fn first_line(s: &str, max: usize) -> String {
    let l = s.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    if l.chars().count() > max { format!("{}…", l.chars().take(max - 1).collect::<String>()) } else { l.to_string() }
}

fn arg_of(input: &Value, cwd: &str) -> String {
    let v = match input {
        Value::String(s) => serde_json::from_str::<Value>(s).unwrap_or(Value::String(s.clone())),
        v => v.clone(),
    };
    if let Value::String(s) = &v {
        return first_line(s, 70);
    }
    for k in ["file_path", "filePath", "path", "command", "cmd", "pattern", "url", "query", "description", "prompt"] {
        if let Some(s) = v.get(k).and_then(|x| x.as_str()) {
            let s = s.replace('/', "\\");
            let cwdb = cwd.trim_end_matches('\\').to_lowercase();
            let rel = if !cwdb.is_empty() && s.to_lowercase().starts_with(&(cwdb.clone() + "\\")) { s[cwdb.len() + 1..].to_string() } else { s };
            return first_line(&rel, 70);
        }
        if let Some(a) = v.get(k).and_then(|x| x.as_array()) {
            return first_line(&a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(" "), 70);
        }
    }
    String::new()
}

/// The lines an edit takes out and puts in, with one unchanged line around them.
pub fn edit_diff(old: &str, new: &str) -> Vec<(char, String)> {
    let (a, b): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    let head = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let room = a.len().min(b.len()) - head;
    let tail = a.iter().rev().zip(b.iter().rev()).take(room).take_while(|(x, y)| x == y).count();
    let mut out = Vec::new();
    let mut add = |c: char, l: &[&str]| out.extend(l.iter().map(|x| (c, x.replace('\t', "    "))));
    add(' ', &a[head.saturating_sub(1)..head]);
    add('-', &a[head..a.len() - tail]);
    add('+', &b[head..b.len() - tail]);
    add(' ', &a[a.len() - tail..(a.len() - tail + 1).min(a.len())]);
    out
}

fn diff_of(input: &Value) -> Vec<(char, String)> {
    let pair = |v: &Value| Some(edit_diff(v["old_string"].as_str().or(v["oldString"].as_str())?, v["new_string"].as_str().or(v["newString"].as_str())?));
    match input["edits"].as_array() {
        Some(l) => l.iter().filter_map(pair).flatten().collect(),
        None => pair(input).unwrap_or_default(),
    }
}

fn title(name: &str) -> String {
    let n = name.rsplit("__").next().unwrap_or(name);
    let mut c = n.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

/// Tool calls in one raw event line (Claude, OpenCode, Codex and similar shapes).
pub fn tool_steps(line: &str, cwd: &str) -> Vec<ToolStep> {
    let Ok(v) = serde_json::from_str::<Value>(line) else { return vec![] };
    let mut out = Vec::new();
    walk(&v, cwd, &mut out, 0);
    out
}

fn walk(v: &Value, cwd: &str, out: &mut Vec<ToolStep>, depth: usize) {
    if depth > 8 {
        return;
    }
    match v {
        Value::Object(m) => {
            let ty = m.get("type").and_then(|t| t.as_str()).unwrap_or("");
            let id = ["id", "callID", "call_id", "tool_use_id"].iter().find_map(|k| m.get(*k).and_then(|x| x.as_str())).map(String::from);
            if ty == "tool_use" || ty == "function_call" {
                if let Some(name) = m.get("name").and_then(|n| n.as_str()) {
                    let input = m.get("input").or(m.get("arguments")).cloned().unwrap_or(Value::Null);
                    out.push(ToolStep { id, name: title(name), arg: arg_of(&input, cwd), diff: diff_of(&input) });
                    return;
                }
            }
            if ty == "command_execution" {
                if let Some(c) = m.get("command").and_then(|c| c.as_str()) {
                    out.push(ToolStep { id, name: "Bash".into(), arg: first_line(c, 70), diff: vec![] });
                    return;
                }
            }
            if let (Some(tool), Some(state)) = (m.get("tool").and_then(|t| t.as_str()), m.get("state")) {
                let input = state.get("input").cloned().unwrap_or(Value::Null);
                out.push(ToolStep { id, name: title(tool), arg: arg_of(&input, cwd), diff: diff_of(&input) });
                return;
            }
            for x in m.values() {
                walk(x, cwd, out, depth + 1);
            }
        }
        Value::Array(a) => a.iter().for_each(|x| walk(x, cwd, out, depth + 1)),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(lines: &[Line]) -> Vec<String> {
        lines.iter().map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect()).collect()
    }

    #[test]
    fn wraps_at_spaces() {
        let segs = vec![("one two three four".to_string(), Style::default())];
        let l = wrap(&segs, 11, &[Span::raw("● ")], &[Span::raw("  ")]);
        assert_eq!(text(&l), vec!["● one two", "  three", "  four"]);
        let long = vec![("abcdefghijklmnop".to_string(), Style::default())];
        assert_eq!(text(&wrap(&long, 8, &[], &[])), vec!["abcdefgh", "ijklmnop"]);
    }

    #[test]
    fn inline_code_and_bold() {
        let s = inline("use `--wait` or **force**", Style::default());
        let t: Vec<&str> = s.iter().map(|(t, _)| t.as_str()).collect();
        assert_eq!(t, vec!["use ", "--wait", " or ", "force"]);
        assert_eq!(s[1].1.fg, Some(ACCENT));
        assert!(s[3].1.add_modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn answer_with_code_block() {
        let l = answer("Look:\n```rust\nlet x = 1;\n```\ndone", 30, Span::raw("● "));
        let t = text(&l);
        assert_eq!(t[0], "● Look:");
        assert!(t[1].starts_with("   let x = 1;"), "{t:?}");
        assert_eq!(t[2], "  done");
    }

    #[test]
    fn edits_show_what_changed() {
        let d = edit_diff("a\nb\nc\nd", "a\nx\ny\nc\nd");
        assert_eq!(d, [(' ', "a"), ('-', "b"), ('+', "x"), ('+', "y"), (' ', "c")].map(|(c, l)| (c, l.to_string())));
        assert_eq!(edit_diff("same", "same").iter().filter(|(c, _)| *c != ' ').count(), 0);
        assert_eq!(edit_diff("a\na", "a"), [(' ', "a"), ('-', "a")].map(|(c, l)| (c, l.to_string())));
        assert_eq!(edit_diff("", "n"), [('+', "n".to_string())]);
        let c = r#"{"type":"tool_use","id":"e","name":"Edit","input":{"file_path":"a.rs","old_string":"x","new_string":"y"}}"#;
        assert_eq!(tool_steps(c, "")[0].diff, [('-', "x".to_string()), ('+', "y".to_string())]);
    }

    #[test]
    fn claude_and_opencode_tools() {
        let c = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"hi"},{"type":"tool_use","id":"t1","name":"Read","input":{"file_path":"C:\\r\\src\\main.rs"}}]}}"#;
        assert_eq!(tool_steps(c, "C:\\r"), vec![ToolStep { id: Some("t1".into()), name: "Read".into(), arg: "src\\main.rs".into(), diff: vec![] }]);
        let o = r#"{"type":"tool_use","part":{"type":"tool","callID":"c9","tool":"bash","state":{"status":"completed","input":{"command":"cargo test"}}}}"#;
        assert_eq!(tool_steps(o, ""), vec![ToolStep { id: Some("c9".into()), name: "Bash".into(), arg: "cargo test".into(), diff: vec![] }]);
        let x = r#"{"type":"item.started","item":{"id":"i1","type":"command_execution","command":"git status"}}"#;
        assert_eq!(tool_steps(x, "")[0].arg, "git status");
        assert!(tool_steps("not json", "").is_empty());
        let mcp = r#"{"type":"tool_use","id":"m","name":"mcp__relay__ask","input":{"prompt":"hi"}}"#;
        assert_eq!(tool_steps(mcp, "")[0].name, "Ask");
    }
}
