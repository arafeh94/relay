//! Drawing the screen (layout from Designs\relay-cli\Relay CLI.figcraft).

use super::md::{self, width};
use super::theme::*;
use super::*;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph};

const SIDEBAR: u16 = 26;
/// The small sidebar: a rail of session tiles.
const RAIL: u16 = 7;

fn trunc(s: &str, w: usize) -> String {
    if width(s) <= w {
        return s.to_string();
    }
    let mut out = String::new();
    for ch in s.chars() {
        if width(&out) + 2 > w {
            break;
        }
        out.push(ch);
    }
    out + "…"
}

fn pad(s: &str, w: usize) -> String {
    let t = trunc(s, w);
    let n = w.saturating_sub(width(&t));
    t + &" ".repeat(n)
}

fn folder_name(p: &str) -> String {
    p.trim_end_matches(['\\', '/']).rsplit(['\\', '/']).next().unwrap_or(p).to_string()
}

fn age_of(created: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(created).map(|d| crate::client::age((chrono::Utc::now() - d.with_timezone(&chrono::Utc)).num_seconds())).unwrap_or_default()
}

fn band(f: &mut Frame, r: Rect) {
    f.buffer_mut().set_style(r, Style::default().bg(SURFACE));
}

/// Git spans for a folder: "⎇ branch ↑1 ~4" (or "no git").
fn git_spans(app: &App, cwd: &str, strong: bool) -> Vec<Span<'static>> {
    match app.git.get(cwd) {
        Some(Some(g)) => {
            let mut v = vec![Span::styled(format!("{GIT} "), fg(DIM)), Span::styled(g.branch.clone(), if strong { fg(ACCENT) } else { fg(MUTED) })];
            if g.ahead > 0 {
                v.push(Span::styled(format!(" ↑{}", g.ahead), fg(MUTED)));
            }
            if g.behind > 0 {
                v.push(Span::styled(format!(" ↓{}", g.behind), fg(MUTED)));
            }
            if g.changed > 0 {
                v.push(Span::styled(format!(" ~{}", g.changed), fg(WARN)));
            }
            v
        }
        Some(None) => vec![Span::styled("no git", fg(DIM))],
        None => vec![],
    }
}

pub fn draw(f: &mut Frame, app: &mut App) {
    app.hits.clear();
    app.panels.clear();
    let area = f.area();
    let side = match app.sidebar {
        SidebarSize::Extended if area.width >= 80 => SIDEBAR,
        SidebarSize::Small if area.width >= 40 => RAIL,
        _ => 0,
    };
    let [sb, gap, main] = Layout::horizontal([Constraint::Length(side), Constraint::Length(if side > 0 { 2 } else { 1 }), Constraint::Min(20)]).areas(area);
    if side > 0 {
        if side == RAIL {
            rail(f, app, sb);
        } else {
            sidebar(f, app, sb);
        }
        app.panels.push(sb);
        let x = gap.x;
        for y in gap.y..gap.y + gap.height {
            f.buffer_mut().set_string(x, y, "│", fg(BORDER));
        }
    }
    let main = Rect { width: main.width.saturating_sub(1), ..main };
    main_area(f, app, main);
    app.panels.push(main);
    selection(f, app);
}

/// Resolve a word/line pick, copy when asked, then paint the selection.
fn selection(f: &mut Frame, app: &mut App) {
    let Some(mut sel) = app.sel else { return };
    sel.resolve(f.buffer_mut());
    if sel.copy {
        sel.copy = false;
        let text = sel.text(f.buffer_mut());
        if text.trim().is_empty() {
            app.sel = None;
            return;
        }
        let ok = match &mut app.copied {
            Some(v) => {
                v.push(text.clone());
                true
            }
            None => super::select::copy(&text),
        };
        if ok {
            let n = text.chars().count();
            app.info(&format!("copied {n} character{}", if n == 1 { "" } else { "s" }));
        } else {
            app.error("couldn't copy to the clipboard");
        }
        app.dirty = true;
    }
    sel.highlight(f.buffer_mut());
    app.sel = Some(sel);
}

// ---------- sidebar ----------

fn sidebar(f: &mut Frame, app: &mut App, r: Rect) {
    let w = r.width as usize;
    let shown = app.shown();
    let n = shown.iter().filter(|&&i| app.sessions[i].state != "draft").count();
    let (name, other, to) = match app.list {
        List::Sessions => ("Sessions", "[headless]", List::Headless),
        List::Headless => ("Headless", "[sessions]", List::Sessions),
    };
    f.render_widget(Paragraph::new(Line::from(vec![Span::styled(name, bold(TEXT)), Span::styled(format!("  {n}"), fg(DIM))])), Rect { height: 1, ..r });
    let sw = width(other) as u16;
    let switch_r = Rect { x: r.x + r.width.saturating_sub(sw + 1), y: r.y, width: sw.min(r.width), height: 1 };
    f.render_widget(Paragraph::new(Span::styled(other, fg(ACCENT))), switch_r);
    app.hits.push((switch_r, Hit::List(to)));

    // rows: one line a session (two for the selected one), "Older" before the first one past 12 hours
    enum Row {
        Older,
        Session(usize),
    }
    let old = |c: &str| chrono::DateTime::parse_from_rfc3339(c).is_ok_and(|d| chrono::Utc::now() - d.with_timezone(&chrono::Utc) > chrono::Duration::hours(12));
    let mut rows = Vec::new();
    let mut older = false;
    for (k, &i) in shown.iter().enumerate() {
        let s = &app.sessions[i];
        if !older && s.state != "draft" && old(&s.created) {
            older = true;
            if k > 0 {
                rows.push(Row::Older);
            }
        }
        rows.push(Row::Session(i));
    }
    let has_git = |s: &Session| matches!(app.git.get(&s.cwd), Some(Some(_)));
    let height = |row: &Row| match row {
        Row::Session(i) if app.sessions[*i].uid == app.selected || has_git(&app.sessions[*i]) => 2u16,
        _ => 1,
    };
    let list = Rect { x: r.x, y: r.y + 2, width: r.width, height: r.height.saturating_sub(2 + 4) };
    // scroll so the selected session shows
    let sel_row = rows.iter().position(|row| matches!(row, Row::Session(i) if app.sessions[*i].uid == app.selected)).unwrap_or(0);
    let mut first = 0;
    while first < sel_row && rows[first..=sel_row].iter().map(height).sum::<u16>() > list.height {
        first += 1;
    }
    let mut y = list.y;
    for row in &rows[first..] {
        let h = height(row);
        if y + h > list.y + list.height {
            break;
        }
        match row {
            Row::Older => f.buffer_mut().set_string(r.x, y, "Older", fg(DIM)),
            Row::Session(i) => {
                let s = &app.sessions[*i];
                let item = Rect { x: r.x, y, width: r.width.saturating_sub(1), height: h };
                let selected = s.uid == app.selected;
                if selected {
                    band(f, item);
                }
                let (icon, col) = state_icon(&s.state);
                let age = if s.state == "draft" { String::new() } else { age_of(&s.created) };
                let title_w = w.saturating_sub(3 + 1 + width(&age) + 1);
                let tstyle = if selected { bold(TEXT) } else { fg(TEXT) };
                let l1 = vec![Span::raw(" "), Span::styled(format!("{icon} "), fg(col)), Span::styled(pad(&s.title, title_w), tstyle), Span::styled(format!(" {age}"), fg(DIM))];
                f.render_widget(Paragraph::new(Line::from(l1)), Rect { height: 1, ..item });
                if h == 2 {
                    let mut l2 = vec![Span::raw("   ")];
                    if let Some(by) = s.caller.as_deref().filter(|_| app.list == List::Headless) {
                        l2.push(Span::styled("by ", fg(DIM)));
                        l2.push(Span::styled(trunc(by, 10), fg(MUTED)));
                        l2.push(Span::raw("  "));
                    }
                    l2.extend([Span::styled(trunc(&folder_name(&s.cwd), 10), fg(MUTED)), Span::raw("  ")]);
                    if let Some(Some(_)) = app.git.get(&s.cwd) {
                        l2.extend(git_spans(app, &s.cwd, selected));
                    }
                    f.render_widget(Paragraph::new(Line::from(l2)), Rect { y: y + 1, height: 1, ..item });
                }
                if selected {
                    // the accent bar goes over the text's first column
                    for dy in 0..h {
                        f.buffer_mut().set_string(r.x, y + dy, "▌", fg(ACCENT).bg(SURFACE));
                    }
                }
                app.hits.push((item, Hit::Session(s.uid)));
            }
        }
        y += h;
    }
    let y = r.y + r.height.saturating_sub(3);
    let hint = |a: &str, b: &str| Line::from(vec![Span::styled(a.to_string(), fg(TEXT)), Span::styled(b.to_string(), fg(DIM))]);
    f.render_widget(Paragraph::new(hint("ctrl+t", " sessions/headless")), Rect { y, height: 1, ..r });
    f.render_widget(Paragraph::new(Line::from(vec![Span::styled("click", fg(TEXT)), Span::styled(" · ", fg(DIM)), Span::styled("alt+↑↓", fg(TEXT)), Span::styled(" switch", fg(DIM))])), Rect { y: y + 1, height: 1, ..r });
    f.render_widget(Paragraph::new(hint("ctrl+b", " sidebar size")), Rect { y: y + 2, height: 1, ..r });
}

/// Two letters for a session tile: the first letters of its title's first two words.
pub fn initials(title: &str) -> String {
    let words: Vec<&str> = title.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let out: String = match words.as_slice() {
        [] => "··".into(),
        [w] => w.chars().take(2).collect(),
        [a, b, ..] => a.chars().take(1).chain(b.chars().take(1)).collect(),
    };
    out.to_uppercase()
}

/// The small sidebar: S/H on top, a one-line chip per session (its initials),
/// a mark beside it when running / waiting / failed, + for a new one.
fn rail(f: &mut Frame, app: &mut App, r: Rect) {
    let x = r.x + 1;
    let (s_style, h_style) = match app.list {
        List::Sessions => (bold(ACCENT), fg(MUTED)),
        List::Headless => (fg(MUTED), bold(ACCENT)),
    };
    f.buffer_mut().set_string(x, r.y, "S", s_style);
    f.buffer_mut().set_string(x + 2, r.y, "H", h_style);
    app.hits.push((Rect { x, y: r.y, width: 1, height: 1 }, Hit::List(List::Sessions)));
    app.hits.push((Rect { x: x + 2, y: r.y, width: 1, height: 1 }, Hit::List(List::Headless)));

    let shown = app.shown();
    let plus = app.list == List::Sessions;
    let top = r.y + 2;
    let fits = (r.height.saturating_sub(2) / 2) as usize;
    let room = fits.saturating_sub(plus as usize).max(1);
    let sel = shown.iter().position(|&i| app.sessions[i].uid == app.selected).unwrap_or(0);
    let first = sel.saturating_sub(room - 1);
    let mut y = top;
    for &i in shown.iter().skip(first).take(room) {
        if y >= r.y + r.height {
            break;
        }
        let s = &app.sessions[i];
        let selected = s.uid == app.selected;
        let label = if s.state == "draft" && s.task_id.is_none() && s.items.is_empty() { "··".to_string() } else { initials(&s.title) };
        let style = if selected { Style::default().fg(ratatui::style::Color::Rgb(0x16, 0x18, 0x1D)).bg(ACCENT).add_modifier(Modifier::BOLD) } else { fg(MUTED).bg(SURFACE) };
        f.buffer_mut().set_string(x, y, format!(" {} ", pad(&label, 2)), style);
        let mark = match s.state.as_str() {
            "queued" | "running" => Some(("●", WARN)),
            "needs_input" => Some(("?", ACCENT)),
            "failed" => Some(("✗", ERR)),
            _ => None,
        };
        if let Some((m, c)) = mark {
            f.buffer_mut().set_string(x + 4, y, m, fg(c));
        }
        app.hits.push((Rect { x, y, width: 4, height: 1 }, Hit::Session(s.uid)));
        y += 2;
    }
    if plus && y < r.y + r.height {
        f.buffer_mut().set_string(x, y, " +  ", fg(ACCENT));
        app.hits.push((Rect { x, y, width: 4, height: 1 }, Hit::NewSession));
    }
}

// ---------- main column ----------

fn main_area(f: &mut Frame, app: &mut App, r: Rect) {
    let s = app.session().clone();
    let menu = app.menu();
    let input_lines = input_lines(app, r.width.saturating_sub(4) as usize);
    let input_h = input_lines.len().clamp(1, 6) as u16 + 2;
    // the menu ends with a hint when other /commands go to the session's CLI
    let hint = !menu.is_empty();
    let menu_h = menu.len() as u16 + hint as u16;
    let confirm_h = if app.confirm_delete == Some(s.uid) { 3 } else { 0 };
    let [head, body, confirm, prompt, menu_r, foot] = Layout::vertical([
        Constraint::Length(3),
        Constraint::Min(3),
        Constraint::Length(confirm_h),
        Constraint::Length(input_h),
        Constraint::Length(menu_h),
        Constraint::Length(1),
    ])
    .areas(r);

    // header
    let title = if s.state == "draft" && s.resume.is_none() { "New session".to_string() } else { s.title.clone() };
    f.render_widget(Paragraph::new(Span::styled(trunc(&title, head.width as usize), bold(TEXT))), Rect { height: 1, ..head });
    let mut l2 = vec![Span::styled(trunc(&s.cwd, (head.width as usize).saturating_sub(30)), fg(MUTED)), Span::raw("   ")];
    l2.extend(git_spans(app, &s.cwd, true).into_iter().map(|sp| if sp.content == s_branch(app, &s.cwd) { Span { style: sp.style.add_modifier(Modifier::BOLD), ..sp } } else { sp }));
    if s.isolate && s.task_id.is_none() {
        l2.push(Span::styled("   + new worktree", fg(ACCENT)));
    }
    f.render_widget(Paragraph::new(Line::from(l2)), Rect { y: head.y + 1, height: 1, ..head });
    f.render_widget(Paragraph::new(Span::styled("─".repeat(head.width as usize), fg(BORDER))), Rect { y: head.y + 2, height: 1, ..head });

    // body
    app.chat_area = body;
    match &app.overlay {
        Overlay::None if s.state == "draft" && s.items.is_empty() && s.resume.is_none() => welcome(f, app, body),
        Overlay::None => chat(f, app, body),
        _ => overlay(f, app, body),
    }

    // ctrl+d asked: delete it for good?
    if confirm_h > 0 {
        let block = Block::default().borders(Borders::ALL).border_type(BorderType::Rounded).border_style(fg(ERR));
        let inner = block.inner(confirm);
        f.render_widget(block, confirm);
        let keys_w = 30u16;
        let title = trunc(&s.title, (inner.width as usize).saturating_sub(keys_w as usize + 44).max(8));
        let l = Line::from(vec![
            Span::styled(" Delete ", bold(ERR)),
            Span::styled(format!("\"{title}\""), bold(TEXT)),
            Span::styled("? ", bold(ERR)),
            Span::styled("Erased for every app, for good.", fg(MUTED)),
        ]);
        f.render_widget(Paragraph::new(l), inner);
        let kr = Rect { x: inner.x + inner.width.saturating_sub(keys_w), width: keys_w.min(inner.width), ..inner };
        f.render_widget(Paragraph::new(keys(&[("ctrl+d", "delete"), ("esc", "keep it")])), kr);
    }

    // prompt
    let block = Block::default().borders(Borders::ALL).border_type(BorderType::Rounded).border_style(fg(if s.state == "needs_input" { ACCENT } else { BORDER }));
    let inner = block.inner(prompt);
    f.render_widget(block, prompt);
    let shown = input_lines.len().min(6);
    let skip = input_lines.len() - shown;
    f.render_widget(Paragraph::new(input_lines[skip..].to_vec()), inner);
    if matches!(app.overlay, Overlay::None) || matches!(app.overlay, Overlay::Help) {
        let (cx, cy) = cursor_pos(app, inner.width.saturating_sub(2) as usize);
        let cy = cy.saturating_sub(skip);
        f.set_cursor_position(Position { x: inner.x + 2 + cx as u16, y: inner.y + cy as u16 });
    }

    // command menu
    for (i, c) in menu.iter().enumerate() {
        let row = Rect { y: menu_r.y + i as u16, height: 1, ..menu_r };
        let sel = i == app.menu_sel.min(menu.len() - 1);
        if sel {
            band(f, row);
        }
        let l = Line::from(vec![Span::raw(" "), Span::styled(pad(c.name, 12), if sel { bold(ACCENT) } else { fg(TEXT) }), Span::styled(c.about, if sel { fg(TEXT) } else { fg(MUTED) })]);
        f.render_widget(Paragraph::new(l), row);
    }
    if hint {
        let (p, _) = app.shown_provider(&s);
        let takes = app.providers.iter().any(|x| x.name == p && x.slash);
        let text = if takes { format!(" any other /command goes to the session's CLI ({p} here)") } else { format!(" {p} doesn't take slash commands: /clear starts a fresh session here") };
        let row = Rect { y: menu_r.y + menu.len() as u16, height: 1, ..menu_r };
        f.render_widget(Paragraph::new(Span::styled(text, fg(DIM))), row);
    }

    // footer
    let (p, m) = app.shown_provider(&s);
    let ready = app.providers.iter().find(|x| x.name == p).map(|x| x.ready).unwrap_or(true);
    let mut left = vec![Span::raw(" "), Span::styled("● ", fg(if ready { OK } else { DIM })), Span::styled(p, fg(TEXT))];
    if !m.is_empty() {
        left.push(Span::styled(" · ", fg(DIM)));
        left.push(Span::styled(m, fg(MUTED)));
    }
    if let Some(mode) = &s.mode {
        left.push(Span::styled(format!(" · {mode}"), fg(MUTED)));
    }
    let g = git_spans(app, &s.cwd, false);
    if !g.is_empty() {
        left.push(Span::raw("   "));
        left.extend(g);
    }
    let right: Vec<Span> = if let Some((msg, err, _)) = &app.status {
        vec![Span::styled(msg.clone(), fg(if *err { ERR } else { MUTED }))]
    } else if menu.is_empty() {
        let running = app.sessions.iter().filter(|x| x.active()).count();
        let waiting = app.sessions.iter().filter(|x| x.state == "needs_input").count();
        let mut v = vec![];
        if running > 0 {
            v.push(Span::styled(format!("{running} running"), fg(WARN)));
        }
        if waiting > 0 {
            v.push(Span::styled(format!("{}{waiting} waiting", if running > 0 { " · " } else { "" }), fg(ACCENT)));
        }
        v.push(Span::styled(format!("{}? shortcuts", if v.is_empty() { "" } else { "  ·  " }), fg(DIM)));
        v
    } else {
        vec![Span::styled("↑↓ select · tab complete · esc close", fg(DIM))]
    };
    let rw: usize = right.iter().map(|x| width(&x.content)).sum();
    f.render_widget(Paragraph::new(Line::from(left)), Rect { width: foot.width.saturating_sub(rw as u16 + 2), ..foot });
    f.render_widget(Paragraph::new(Line::from(right)), Rect { x: foot.x + foot.width.saturating_sub(rw as u16), width: rw as u16, ..foot });
}

fn s_branch(app: &App, cwd: &str) -> String {
    app.git.get(cwd).and_then(|g| g.as_ref()).map(|g| g.branch.clone()).unwrap_or_default()
}

fn placeholder(app: &App) -> &'static str {
    let s = app.session();
    let headless = !app.is_mine(s);
    match s.state.as_str() {
        "queued" | "running" | "done" | "failed" | "cancelled" if headless => "Reply to this headless session, or / for commands",
        "needs_input" => "Answer: y, n, a or your own words",
        "draft" if s.resume.is_some() => "Message to continue this session",
        "draft" => "Ask anything, or / for commands",
        "queued" | "running" => "Reply (sent when this turn ends), or esc esc to stop",
        _ => "Reply, or / for commands",
    }
}

fn input_lines(app: &App, w: usize) -> Vec<Line<'static>> {
    let lead = vec![Span::styled("> ", bold(ACCENT))];
    let cont = vec![Span::raw("  ")];
    if app.input.is_empty() {
        return vec![Line::from(vec![Span::styled("> ", bold(ACCENT)), Span::styled(placeholder(app), fg(DIM))])];
    }
    let mut out = Vec::new();
    for (i, l) in app.input.split('\n').enumerate() {
        out.extend(md::wrap(&[(l.to_string(), fg(TEXT))], w + 2, if i == 0 { &lead } else { &cont }, &cont));
    }
    out
}

/// Cursor (column, row) inside the input, matching `input_lines`' wrapping.
fn cursor_pos(app: &App, w: usize) -> (usize, usize) {
    let w = w.max(4);
    let (mut col, mut row) = (0usize, 0usize);
    for (i, ch) in app.input.chars().enumerate() {
        if i == app.cursor {
            break;
        }
        if ch == '\n' {
            row += 1;
            col = 0;
            continue;
        }
        let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if col + cw > w {
            row += 1;
            col = 0;
        }
        col += cw;
    }
    (col, row)
}

// ---------- body ----------

fn welcome(f: &mut Frame, app: &App, r: Rect) {
    let s = app.session();
    let (p, m) = app.shown_provider(s);
    let bw = (r.width as usize).min(64);
    let block = Block::default().borders(Borders::ALL).border_type(BorderType::Rounded).border_style(fg(ACCENT));
    let br = Rect { x: r.x, y: r.y, width: bw as u16, height: 8.min(r.height) };
    let inner = block.inner(br);
    f.render_widget(block, br);
    let lines = vec![
        Line::from(vec![Span::styled(" ◆ ", fg(ACCENT)), Span::styled("Relay", bold(TEXT)), Span::styled(format!("  v{}", app.version), fg(MUTED))]),
        Line::from(""),
        Line::from(Span::styled(" Any agent CLI on this PC, one prompt.", fg(MUTED))),
        Line::from(""),
        Line::from(vec![Span::styled(" provider  ", fg(DIM)), Span::styled(p, fg(TEXT)), Span::styled("  ·  model  ", fg(DIM)), Span::styled(if m.is_empty() { "default".into() } else { m }, fg(TEXT))]),
        Line::from(vec![Span::styled(" folder    ", fg(DIM)), Span::styled(trunc(&s.cwd, bw.saturating_sub(14)), fg(TEXT))]),
    ];
    f.render_widget(Paragraph::new(lines), inner);
    let tips = vec![
        Line::from(""),
        Line::from(Span::styled("Tips", bold(MUTED))),
        Line::from(vec![Span::styled("  /new      ", fg(ACCENT)), Span::styled(pad(" new session in another folder", 40), fg(MUTED)), Span::styled("/git ", fg(ACCENT)), Span::styled(" branches and changes", fg(MUTED))]),
        Line::from(vec![Span::styled("  /provider ", fg(ACCENT)), Span::styled(pad(" switch provider or model", 40), fg(MUTED)), Span::styled("/tasks", fg(ACCENT)), Span::styled(" every task", fg(MUTED))]),
        Line::from(vec![Span::styled("  /resume   ", fg(ACCENT)), Span::styled(pad(" continue a session from a terminal", 40), fg(MUTED)), Span::styled("ctrl+c", fg(ACCENT)), Span::styled(" twice to quit", fg(MUTED))]),
        Line::from(""),
        Line::from({
            let mut v = vec![Span::styled("Providers  ", fg(DIM))];
            for pr in app.providers.iter().take(8) {
                v.push(Span::styled(if pr.ready { "● " } else { "○ " }, fg(if pr.ready { OK } else { DIM })));
                v.push(Span::styled(format!("{}  ", pr.name), fg(if pr.ready { OK } else { DIM })));
            }
            v
        }),
    ];
    let tr = Rect { y: r.y + br.height, height: r.height.saturating_sub(br.height), ..r };
    f.render_widget(Paragraph::new(tips), tr);
}

fn chat_lines(app: &App, s: &Session, w: usize) -> Vec<Line<'static>> {
    let mut out: Vec<Line<'static>> = Vec::new();
    if !app.is_mine(s) {
        let by = s.caller.clone().unwrap_or_else(|| "another app".into());
        out.push(Line::from(vec![Span::styled("headless", fg(WARN)), Span::styled(format!(" · started by {by} through Relay · you can read it and reply here"), fg(DIM))]));
    }
    let mut prev_tool = false;
    for it in &s.items {
        let is_tool = matches!(it, Item::Tool { .. });
        if !out.is_empty() && !(is_tool && prev_tool) {
            out.push(Line::from(""));
        }
        prev_tool = is_tool;
        match it {
            Item::User(t) => out.extend(md::wrap(&[(t.clone(), fg(MUTED))], w, &[Span::styled("> ", fg(DIM))], &[Span::raw("  ")])),
            Item::Queued(t) => out.extend(md::wrap(&[(format!("{t}  (queued)"), fg(DIM))], w, &[Span::styled("> ", fg(DIM))], &[Span::raw("  ")])),
            Item::Tool { name, arg } => out.push(Line::from(vec![Span::styled("● ", fg(ACCENT)), Span::styled(name.clone(), bold(TEXT)), Span::styled(format!(" {}", trunc(arg, w.saturating_sub(name.len() + 3))), fg(MUTED))])),
            Item::Answer(t) => out.extend(md::answer(t, w, Span::styled("● ", fg(TEXT)))),
            Item::Note(t) => out.push(Line::from(Span::styled(format!("  {t}"), fg(DIM)))),
            Item::Divider(t) => {
                let side = w.saturating_sub(width(t) + 2) / 2;
                out.push(Line::from(vec![Span::styled("─".repeat(side), fg(BORDER)), Span::styled(format!(" {t} "), fg(DIM)), Span::styled("─".repeat(side), fg(BORDER))]));
            }
            Item::Error(t) => out.extend(md::wrap(&[(t.clone(), fg(ERR))], w, &[Span::styled("✗ ", fg(ERR))], &[Span::raw("  ")])),
        }
    }
    if let Some(q) = &s.question {
        out.push(Line::from(""));
        out.extend(md::wrap(&[(q.clone(), fg(TEXT))], w, &[Span::styled("? ", bold(ACCENT))], &[Span::raw("  ")]));
        out.push(Line::from(Span::styled("  y allow · n deny · a allow for this session · or type a reply", fg(DIM))));
    } else if s.active() {
        out.push(Line::from(""));
        let secs = s.turn_started.map(|t| t.elapsed().as_secs()).unwrap_or(0);
        let star = ["✻", "✶", "✳", "✢"][(app.spin / 3) % 4];
        let prov = s.provider.clone().or_else(|| app.default_provider.clone()).unwrap_or_else(|| "the provider".into());
        let what = if s.state == "queued" {
            match s.queue_pos {
                Some(1) => format!("Next in line for {prov}"),
                Some(n) if n > 1 => format!("#{n} in line for {prov}"),
                _ => format!("Starting {prov}"),
            }
        } else { s.last_tool.clone().map(|t| trunc(&t, w.saturating_sub(30))).unwrap_or_else(|| "Working".into()) };
        out.push(Line::from(vec![Span::styled(format!("{star} "), fg(WARN)), Span::styled(format!("{what}…"), fg(TEXT)), Span::styled(format!("  ({} · esc esc to stop)", crate::client::duration(secs as i64)), fg(DIM))]));
    } else if let Some(fo) = &s.footer {
        out.push(Line::from(Span::styled(format!("  {fo}"), fg(DIM))));
    }
    if s.loading {
        out.push(Line::from(Span::styled("  loading…", fg(DIM))));
    }
    out
}

fn chat(f: &mut Frame, app: &mut App, r: Rect) {
    let s = app.session().clone();
    let lines = chat_lines(app, &s, r.width as usize);
    let h = r.height as usize;
    let max_scroll = lines.len().saturating_sub(h);
    let scroll = s.scroll.min(max_scroll);
    if scroll != s.scroll {
        app.session_mut().scroll = scroll;
    }
    let start = lines.len().saturating_sub(h + scroll);
    let end = (start + h).min(lines.len());
    f.render_widget(Paragraph::new(lines[start..end].to_vec()), r);
    if scroll > 0 {
        let note = format!(" ↓ {scroll} more ");
        let nw = width(&note) as u16;
        let nr = Rect { x: r.x + r.width.saturating_sub(nw), y: r.y + r.height.saturating_sub(1), width: nw.min(r.width), height: 1.min(r.height) };
        f.buffer_mut().set_string(nr.x, nr.y, note, fg(ACCENT).bg(SURFACE));
        app.hits.push((nr, Hit::End));
    }
}

// ---------- overlays ----------

fn boxed(f: &mut Frame, r: Rect, rows: u16) -> Rect {
    let br = Rect { height: (rows + 2).min(r.height), ..r };
    let b = Block::default().borders(Borders::ALL).border_type(BorderType::Rounded).border_style(fg(BORDER));
    let inner = b.inner(br);
    f.render_widget(b, br);
    Rect { x: inner.x + 1, width: inner.width.saturating_sub(2), ..inner }
}

fn keys(pairs: &[(&str, &str)]) -> Line<'static> {
    let mut v = Vec::new();
    for (i, (k, what)) in pairs.iter().enumerate() {
        if i > 0 {
            v.push(Span::styled("  ·  ", fg(DIM)));
        }
        v.push(Span::styled(k.to_string(), fg(TEXT)));
        v.push(Span::styled(format!(" {what}"), fg(DIM)));
    }
    Line::from(v)
}

fn row_line(f: &mut Frame, r: Rect, y: u16, sel: bool, spans: Vec<Span<'static>>) {
    if y >= r.y + r.height {
        return;
    }
    let row = Rect { x: r.x.saturating_sub(1), y, width: r.width + 2, height: 1 };
    if sel {
        band(f, row);
    }
    let mut v = vec![Span::styled(if sel { "❯ " } else { "  " }, bold(ACCENT))];
    v.extend(spans);
    f.render_widget(Paragraph::new(Line::from(v)), Rect { y, height: 1, ..r });
}

fn overlay(f: &mut Frame, app: &App, r: Rect) {
    match &app.overlay {
        Overlay::None => {}
        Overlay::Help => help(f, r),
        Overlay::Provider(v) => provider(f, app, v, r),
        Overlay::Tasks(t) => tasks(f, t, r),
        Overlay::Git(g) => git_view(f, app, g, r),
        Overlay::New(n) => new_session(f, app, n, r),
    }
}

fn help(f: &mut Frame, r: Rect) {
    let mut lines = vec![Line::from(Span::styled("Commands", bold(TEXT)))];
    for c in COMMANDS {
        lines.push(Line::from(vec![Span::styled(pad(c.name, 12), fg(ACCENT)), Span::styled(c.about, fg(MUTED))]));
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled("Shortcuts", bold(TEXT))));
    for (k, what) in [
        ("click, alt+↑↓", "switch session"),
        ("ctrl+n", "new session"),
        ("ctrl+g", "git"),
        ("ctrl+b", "sidebar: extended, small, hidden"),
        ("ctrl+t", "your sessions or headless ones"),
        ("ctrl+d", "delete the session in Relay (asks first)"),
        ("esc esc", "stop the running turn"),
        ("shift+enter", "new line"),
        ("pgup pgdn, wheel", "scroll"),
        ("drag", "select text, copied when you let go"),
        ("double, triple click", "copy a word, a line"),
        ("↑ (empty prompt)", "earlier messages"),
        ("ctrl+c ctrl+c", "quit (sessions keep running)"),
    ] {
        lines.push(Line::from(vec![Span::styled(pad(k, 22), fg(TEXT)), Span::styled(what, fg(MUTED))]));
    }
    lines.push(Line::from(""));
    lines.push(keys(&[("any key", "close")]));
    let inner = boxed(f, r, lines.len() as u16);
    f.render_widget(Paragraph::new(lines), inner);
}

fn provider(f: &mut Frame, app: &App, v: &ProviderView, r: Rect) {
    let n = app.providers.len() as u16;
    let inner = boxed(f, r, n + 11);
    let w = inner.width as usize;
    let (title, about) = match &v.apps {
        None => ("Provider and model", "Who answers in new sessions (and in this one while it's new)."),
        Some(_) => ("Model for apps", "Who answers apps on this PC that ask through Relay."),
    };
    f.render_widget(Paragraph::new(Span::styled(title, bold(TEXT))), Rect { height: 1, ..inner });
    f.render_widget(Paragraph::new(Span::styled(about, fg(MUTED))), Rect { y: inner.y + 1, height: 1, ..inner });
    let nw = app.providers.iter().map(|p| width(&p.name)).max().unwrap_or(8).min(24) + 2;
    for (i, p) in app.providers.iter().enumerate() {
        let sel = i == v.sel;
        let c = if p.ready { TEXT } else { DIM };
        let desc_w = w.saturating_sub(nw + 2 + 26 + 14).max(10);
        row_line(
            f,
            inner,
            inner.y + 3 + i as u16,
            sel,
            vec![
                Span::styled(pad(&p.name, nw), if sel { bold(ACCENT) } else { fg(c) }),
                Span::styled(pad(&p.description, desc_w), fg(if p.ready { MUTED } else { DIM })),
                Span::styled(pad(p.default_model.as_deref().unwrap_or("—"), 26), fg(c)),
                Span::styled(if p.ready { "● " } else { "○ " }, fg(if p.ready { OK } else { DIM })),
                Span::styled(p.state.clone(), fg(if p.ready { OK } else { DIM })),
            ],
        );
    }
    let y = inner.y + 4 + n;
    if let Some(p) = app.providers.get(v.sel) {
        f.render_widget(Paragraph::new(Span::styled(format!("Model for {}", p.name), bold(TEXT))), Rect { y, height: 1, ..inner });
        let models = app.models.get(&p.name).cloned().unwrap_or_default();
        let line = model_row(&models, v.model, w);
        f.render_widget(Paragraph::new(line), Rect { y: y + 1, height: 1, ..inner });
        if v.apps.is_some() && !p.answers {
            f.render_widget(Paragraph::new(Span::styled(crate::apps::NO_ANSWER, fg(MUTED))), Rect { y: y + 2, height: 1, ..inner });
        }
    }
    if let Some(t) = &v.test {
        f.render_widget(Paragraph::new(Span::styled(t.clone(), fg(MUTED))), Rect { y: y + 3, height: 1, ..inner });
    }
    f.render_widget(Paragraph::new(keys(&[("↑↓", "provider"), ("←→", "model"), ("enter", "use"), ("t", "test provider"), ("esc", "cancel")])), Rect { y: y + 5, height: 1, ..inner });
}

/// "● sonnet  ○ opus  ○ haiku", scrolled so the chosen one shows.
fn model_row(models: &[String], sel: usize, w: usize) -> Line<'static> {
    if models.is_empty() {
        return Line::from(Span::styled("  loading models… (or the provider's default)", fg(DIM)));
    }
    let mut start = 0;
    loop {
        let used: usize = models[start..=sel.min(models.len() - 1)].iter().map(|m| width(m) + 5).sum();
        if used <= w || start >= sel {
            break;
        }
        start += 1;
    }
    let mut v = vec![];
    if start > 0 {
        v.push(Span::styled("… ", fg(DIM)));
    }
    let mut used = 0;
    for (i, m) in models.iter().enumerate().skip(start) {
        if used + width(m) + 5 > w {
            v.push(Span::styled("…", fg(DIM)));
            break;
        }
        if i == sel {
            v.push(Span::styled("● ", fg(ACCENT)));
            v.push(Span::styled(m.clone(), bold(TEXT).bg(SURFACE)));
        } else {
            v.push(Span::styled("○ ", fg(DIM)));
            v.push(Span::styled(m.clone(), fg(MUTED)));
        }
        v.push(Span::raw("   "));
        used += width(m) + 5;
    }
    Line::from(v)
}

fn tasks(f: &mut Frame, t: &TasksView, r: Rect) {
    let rows = (t.rows.len() as u16).min(r.height.saturating_sub(12));
    let inner = boxed(f, r, rows + 6 + t.tail.len() as u16);
    let w = inner.width as usize;
    let count = |st: &str| t.rows.iter().filter(|x| x["state"] == st).count();
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("Tasks", bold(TEXT)),
            Span::styled(format!("   {} running · {} done · {} failed", count("running") + count("queued"), count("done"), count("failed")), fg(MUTED)),
        ])),
        Rect { height: 1, ..inner },
    );
    let tw = w.saturating_sub(2 + 14 + 14 + 14 + 6);
    f.render_widget(Paragraph::new(Span::styled(format!("  {}{}{}{}{:>6}", pad("ID", 14), pad("PROVIDER", 14), pad("TASK", tw), pad("STATUS", 14), "AGE"), fg(DIM))), Rect { y: inner.y + 2, height: 1, ..inner });
    let first = t.sel.saturating_sub(rows.saturating_sub(1) as usize);
    for (k, x) in t.rows.iter().enumerate().skip(first).take(rows as usize) {
        let st = x["state"].as_str().unwrap_or("");
        let (icon, col) = state_icon(st);
        let sel = k == t.sel;
        row_line(
            f,
            inner,
            inner.y + 3 + (k - first) as u16,
            sel,
            vec![
                Span::styled(pad(x["task_id"].as_str().unwrap_or(""), 14), fg(MUTED)),
                Span::styled(pad(x["provider"].as_str().unwrap_or(""), 14), fg(TEXT)),
                Span::styled(pad(&crate::client::one_line(x["prompt"].as_str().unwrap_or(""), 200), tw), fg(TEXT)),
                Span::styled(format!("{icon} "), fg(col)),
                Span::styled(pad(&st.replace('_', " "), 12), fg(col)),
                Span::styled(format!("{:>6}", age_of(x["created"].as_str().unwrap_or(""))), fg(MUTED)),
            ],
        );
    }
    let mut y = inner.y + 4 + rows;
    for l in &t.tail {
        f.render_widget(Paragraph::new(Span::styled(format!("  {}", trunc(l, w.saturating_sub(2))), fg(MUTED))), Rect { y, height: 1, ..inner });
        y += 1;
    }
    f.render_widget(Paragraph::new(keys(&[("enter", "open"), ("c", "cancel"), ("↑↓", "select"), ("esc", "close")])), Rect { y: y + 1, height: 1, ..inner });
}

fn git_view(f: &mut Frame, app: &App, g: &GitView, r: Rect) {
    let inner = boxed(f, r, r.height.saturating_sub(2));
    let w = inner.width as usize;
    if let Some((title, lines, top)) = &g.diff {
        f.render_widget(Paragraph::new(Line::from(vec![Span::styled("Diff", bold(TEXT)), Span::styled(format!("  {title}"), fg(MUTED))])), Rect { height: 1, ..inner });
        let h = inner.height.saturating_sub(4) as usize;
        let shown: Vec<Line> = lines
            .iter()
            .skip(*top)
            .take(h)
            .map(|l| {
                let c = if l.starts_with("+++") || l.starts_with("---") { MUTED } else if l.starts_with('+') { OK } else if l.starts_with('-') { ERR } else if l.starts_with("@@") { ACCENT } else { TEXT };
                Line::from(Span::styled(trunc(l, w), fg(c)))
            })
            .collect();
        f.render_widget(Paragraph::new(shown), Rect { y: inner.y + 2, height: h as u16, ..inner });
        f.render_widget(Paragraph::new(keys(&[("↑↓ pgup pgdn", "scroll"), ("esc", "back")])), Rect { y: inner.y + inner.height.saturating_sub(1), height: 1, ..inner });
        return;
    }
    f.render_widget(Paragraph::new(Line::from(vec![Span::styled("Git", bold(TEXT)), Span::styled(format!("  {}", trunc(&g.cwd, w.saturating_sub(6))), fg(MUTED))])), Rect { height: 1, ..inner });
    let d = g.detail.clone().unwrap_or_default();
    let tabs = [
        (GitTab::Branches, "Branches".to_string(), String::new()),
        (GitTab::Changes, "Changes".into(), if d.changes.is_empty() { String::new() } else { format!(" {}", d.changes.len()) }),
        (GitTab::Log, "Log".into(), String::new()),
        (GitTab::Worktrees, "Worktrees".into(), if d.worktrees.len() > 1 { format!(" {}", d.worktrees.len()) } else { String::new() }),
    ];
    let mut x = inner.x;
    for (tab, name, count) in tabs {
        let label = format!(" {name}{count} ");
        let lw = width(&label) as u16;
        let rr = Rect { x, y: inner.y + 2, width: lw, height: 1 };
        if tab == g.tab {
            band(f, rr);
            f.render_widget(Paragraph::new(Span::styled(label, bold(ACCENT))), rr);
        } else {
            f.render_widget(Paragraph::new(Line::from(vec![Span::styled(format!(" {name}"), fg(MUTED)), Span::styled(format!("{count} "), fg(if tab == GitTab::Changes { WARN } else { DIM }))])), rr);
        }
        x += lw + 2;
    }
    let list = Rect { y: inner.y + 4, height: inner.height.saturating_sub(6), ..inner };
    let h = list.height as usize;
    if g.detail.is_none() {
        f.render_widget(Paragraph::new(Span::styled("  reading git…", fg(DIM))), Rect { height: 1, ..list });
    }
    let first = g.sel.saturating_sub(h.saturating_sub(2));
    let yrow = |k: usize| list.y + 1 + (k - first) as u16;
    let ago = |t: i64| crate::client::age(chrono::Utc::now().timestamp() - t);
    match g.tab {
        GitTab::Branches => {
            let bw = 28usize;
            let sw = w.saturating_sub(2 + 2 + bw + 10 + 6);
            f.render_widget(Paragraph::new(Span::styled(format!("    {}{}{}{:>6}", pad("BRANCH", bw), pad("SYNC", 10), pad("LAST COMMIT", sw), "WHEN"), fg(DIM))), Rect { height: 1, ..list });
            for (k, b) in d.branches.iter().enumerate().skip(first).take(h.saturating_sub(1)) {
                let sel = k == g.sel;
                let label = if b.name.starts_with("relay/") { format!("{}  (task)", b.name) } else { b.name.clone() };
                let c = if b.current { ACCENT } else if b.remote { MUTED } else { TEXT };
                row_line(
                    f,
                    list,
                    yrow(k),
                    sel,
                    vec![
                        Span::styled(if b.current { "* " } else { "  " }, fg(OK)),
                        Span::styled(pad(&label, bw), if b.current { bold(c) } else { fg(c) }),
                        Span::styled(pad(&b.sync, 10), fg(MUTED)),
                        Span::styled(pad(&b.subject, sw), fg(if sel { TEXT } else { MUTED })),
                        Span::styled(format!("{:>6}", ago(b.when)), fg(DIM)),
                    ],
                );
            }
        }
        GitTab::Changes => {
            if d.changes.is_empty() && g.detail.is_some() {
                f.render_widget(Paragraph::new(Span::styled("  nothing changed", fg(DIM))), Rect { y: list.y + 1, height: 1, ..list });
            }
            let branch = s_branch(app, &g.cwd);
            f.render_widget(Paragraph::new(Span::styled(format!("Changes on {branch}"), bold(TEXT))), Rect { height: 1, ..list });
            for (k, c) in d.changes.iter().enumerate().skip(first).take(h.saturating_sub(1)) {
                let col = match c.kind {
                    'A' | '?' => OK,
                    'D' | 'U' => ERR,
                    _ => WARN,
                };
                let nums = match (c.added, c.removed) {
                    (Some(a), Some(0)) => format!("+{a}"),
                    (Some(a), Some(d)) => format!("+{a} −{d}"),
                    _ => String::new(),
                };
                row_line(f, list, yrow(k), k == g.sel, vec![Span::styled(format!("{} ", c.kind), bold(col)), Span::styled(pad(&c.path, w.saturating_sub(20)), fg(TEXT)), Span::styled(nums, fg(MUTED))]);
            }
        }
        GitTab::Log => {
            for (k, c) in d.log.iter().enumerate().skip(first).take(h.saturating_sub(1)) {
                row_line(
                    f,
                    list,
                    yrow(k),
                    k == g.sel,
                    vec![
                        Span::styled(format!("{} ", c.hash), fg(ACCENT)),
                        Span::styled(pad(&c.subject, w.saturating_sub(40)), fg(TEXT)),
                        Span::styled(pad(&c.author, 16), fg(MUTED)),
                        Span::styled(format!("{:>6}", ago(c.when)), fg(DIM)),
                    ],
                );
            }
        }
        GitTab::Worktrees => {
            for (k, wt) in d.worktrees.iter().enumerate().skip(first).take(h.saturating_sub(1)) {
                let here = wt.path.eq_ignore_ascii_case(g.cwd.trim_end_matches('\\'));
                row_line(
                    f,
                    list,
                    yrow(k),
                    k == g.sel,
                    vec![Span::styled(pad(&wt.path, w.saturating_sub(30)), fg(if here { ACCENT } else { TEXT })), Span::styled(format!("{GIT} "), fg(DIM)), Span::styled(wt.branch.clone(), fg(MUTED))],
                );
            }
        }
    }
    let foot = Rect { y: inner.y + inner.height.saturating_sub(1), height: 1, ..inner };
    if let Some(name) = &g.new_branch {
        f.render_widget(Paragraph::new(Line::from(vec![Span::styled("New branch from here: ", bold(TEXT)), Span::styled(format!("{name}▌"), fg(ACCENT)), Span::styled("   enter create · esc cancel", fg(DIM))])), foot);
        return;
    }
    let k = match g.tab {
        GitTab::Branches => keys(&[("enter", "switch"), ("n", "new branch"), ("tab", "next tab"), ("r", "refresh"), ("esc", "close")]),
        GitTab::Changes => keys(&[("enter", "diff"), ("n", "new branch"), ("tab", "next tab"), ("r", "refresh"), ("esc", "close")]),
        GitTab::Log => keys(&[("tab", "next tab"), ("r", "refresh"), ("esc", "close")]),
        GitTab::Worktrees => keys(&[("enter", "new session there"), ("tab", "next tab"), ("esc", "close")]),
    };
    f.render_widget(Paragraph::new(k), foot);
}

fn new_session(f: &mut Frame, app: &App, n: &NewView, r: Rect) {
    let w = r.width as usize;
    let label = |t: &str, focus: bool| Span::styled(t.to_string(), bold(if focus { ACCENT } else { TEXT }));
    let mut y = r.y;
    let line = |f: &mut Frame, l: Line<'static>, y: &mut u16| {
        if *y < r.y + r.height {
            f.render_widget(Paragraph::new(l), Rect { y: *y, height: 1, ..r });
        }
        *y += 1;
    };
    line(f, Line::from(vec![Span::styled("New session", bold(TEXT)), Span::styled("   each session works in its own folder", fg(MUTED))]), &mut y);
    y += 1;
    line(f, Line::from(label("Folder", n.focus == NewFocus::Folder)), &mut y);
    let ib = Rect { y, height: 3.min(r.height.saturating_sub(y - r.y)), ..r };
    let b = Block::default().borders(Borders::ALL).border_type(BorderType::Rounded).border_style(fg(if n.focus == NewFocus::Folder { ACCENT } else { BORDER }));
    let inner = b.inner(ib);
    f.render_widget(b, ib);
    f.render_widget(Paragraph::new(Line::from(vec![Span::raw(" "), Span::styled(n.folder.clone(), fg(TEXT)), Span::styled(if n.focus == NewFocus::Folder { "▌" } else { "" }, fg(TEXT))])), inner);
    y += 3;
    let rows: Vec<String> = n.sugg.clone();
    for (i, s) in rows.iter().enumerate() {
        let sel = i == n.sel && n.focus == NewFocus::Folder;
        let mut sp = vec![Span::styled(pad(s, w.saturating_sub(30)), if sel { bold(TEXT) } else { fg(MUTED) }), Span::raw("  ")];
        sp.extend(git_spans(app, s, sel));
        if y < r.y + r.height {
            row_line(f, r, y, sel, sp);
        }
        y += 1;
    }
    let base_git = n.sugg.first().and_then(|s| app.git.get(s).cloned().flatten());
    let wt_sel = n.sel == n.sugg.len() && n.focus == NewFocus::Folder;
    let wt = match &base_git {
        Some(g) => vec![Span::styled(format!("+ new git worktree from {}", g.branch), fg(ACCENT)), Span::styled("  (its own branch, merge it back when done)", fg(DIM))],
        None => vec![Span::styled("+ new git worktree", fg(DIM)), Span::styled("  (needs a git folder)", fg(DIM))],
    };
    if y < r.y + r.height {
        row_line(f, r, y, wt_sel, wt);
    }
    y += 2;
    line(f, Line::from(label("Provider", n.focus == NewFocus::Provider)), &mut y);
    let mut pv = vec![Span::raw("  ")];
    let mut used = 2;
    let start = n.provider.saturating_sub(3);
    for (i, p) in app.providers.iter().enumerate().skip(start) {
        let t = format!("{}   ", p.name);
        if used + width(&t) + 2 > w {
            pv.push(Span::styled("…", fg(DIM)));
            break;
        }
        if i == n.provider {
            pv.push(Span::styled("● ", fg(ACCENT)));
            pv.push(Span::styled(p.name.clone(), bold(TEXT).bg(SURFACE)));
            pv.push(Span::raw("   "));
        } else {
            pv.push(Span::styled("○ ", fg(DIM)));
            pv.push(Span::styled(t.clone(), fg(if p.ready { MUTED } else { DIM })));
        }
        used += width(&t) + 2;
    }
    line(f, Line::from(pv), &mut y);
    let pname = app.providers.get(n.provider).map(|p| p.name.clone()).unwrap_or_default();
    let models = app.models.get(&pname).cloned().unwrap_or_default();
    let model = models.get(n.model).cloned().or(app.providers.get(n.provider).and_then(|p| p.default_model.clone())).unwrap_or_else(|| "default".into());
    y += 1;
    line(
        f,
        Line::from(vec![
            label("Model  ", n.focus == NewFocus::Provider),
            Span::styled(model, fg(TEXT)),
            Span::styled(if n.focus == NewFocus::Provider { "  ↑↓" } else { "" }, fg(DIM)),
            Span::raw("     "),
            label("Mode  ", n.focus == NewFocus::Mode),
            Span::styled(MODES[n.mode], fg(TEXT)),
            Span::styled(if n.focus == NewFocus::Mode { "  ←→" } else { "" }, fg(DIM)),
        ]),
        &mut y,
    );
    y += 1;
    line(f, Line::from(vec![label("Resume instead", n.focus == NewFocus::Resume), Span::styled("  sessions found in this folder:", fg(MUTED))]), &mut y);
    if n.resumable.is_empty() {
        let p = app.providers.get(n.provider);
        let why = if p.is_some_and(|p| !p.sessions) { "this provider doesn't list its sessions" } else { "none" };
        line(f, Line::from(Span::styled(format!("  {why}"), fg(DIM))), &mut y);
    }
    for (i, s) in n.resumable.iter().enumerate().take(5) {
        let sel = i == n.resume_sel && n.focus == NewFocus::Resume;
        let title = s["title"].as_str().or(s["first_prompt"].as_str()).unwrap_or("");
        let when = s["last_activity"].as_str().map(age_of).unwrap_or_default();
        if y < r.y + r.height {
            row_line(f, r, y, sel, vec![Span::styled(format!("{when:>4}   "), fg(DIM)), Span::styled(trunc(&crate::client::one_line(title, 200), w.saturating_sub(12)), fg(if sel { TEXT } else { MUTED }))]);
        }
        y += 1;
    }
    y += 1;
    line(f, keys(&[("enter", "start"), ("tab", "next field"), ("↑↓", "pick"), ("esc", "cancel")]), &mut y);
}
