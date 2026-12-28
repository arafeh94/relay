//! Drawing the screen (Designs\relay-cli\Relay CLI.figcraft, page "Side by
//! side · all states"): the open chat large, up to three others live beside
//! it, the keys on the last line. The history and the tools take the large pane.

use super::md::{self, width};
use super::theme::*;
use super::*;
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph};

/// From this width on there is room for the chats beside the open one.
const SIDE_FROM: u16 = 100;
/// From this width on the history shows the picked chat beside the list.
const PREVIEW_FROM: u16 = 90;

type L = Line<'static>;
type S = Span<'static>;
/// A place to click inside chat lines: line, column, width.
type Spots = Vec<(usize, u16, u16, Hit)>;

// ---------- small pieces ----------

fn sp(t: impl Into<String>, st: Style) -> S {
    Span::styled(t.into(), st)
}

fn trunc(s: &str, w: usize) -> String {
    if width(s) <= w {
        return s.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    for ch in s.chars() {
        used += unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + 1 > w {
            break;
        }
        out.push(ch);
    }
    if w == 0 { String::new() } else { out + "…" }
}

fn pad(s: &str, w: usize) -> String {
    let t = trunc(s, w);
    let n = w.saturating_sub(width(&t));
    t + &" ".repeat(n)
}

fn len(spans: &[S]) -> usize {
    spans.iter().map(|s| width(&s.content)).sum()
}

fn folder_name(p: &str) -> String {
    p.trim_end_matches(['\\', '/']).rsplit(['\\', '/']).next().unwrap_or(p).to_string()
}

fn age_of(created: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(created).map(|d| crate::client::age((chrono::Utc::now() - d.with_timezone(&chrono::Utc)).num_seconds())).unwrap_or_default()
}

/// One line of text at (x, y), cut to `w` and to the rows of `r`.
fn put(f: &mut Frame, r: Rect, x: u16, y: u16, spans: Vec<S>) {
    if y < r.y || y >= r.y + r.height || x >= r.x + r.width {
        return;
    }
    f.render_widget(Paragraph::new(Line::from(spans)), Rect { x, y, width: r.x + r.width - x, height: 1 });
}

/// The same, ending at the right edge of `r`.
fn put_right(f: &mut Frame, r: Rect, y: u16, spans: Vec<S>) {
    let w = (len(&spans) as u16).min(r.width);
    put(f, r, r.x + r.width - w, y, spans);
}

fn chip(t: &str, on: bool) -> S {
    if on { sp(format!(" {t} "), bold(ON_ACCENT).bg(ACCENT)) } else { sp(format!(" {t} "), fg(TEXT).bg(SURFACE)) }
}

/// Chips in a row that keep the picked one in sight.
fn chips(names: &[String], sel: usize, w: usize) -> Vec<S> {
    let sel = sel.min(names.len().saturating_sub(1));
    let size = |a: usize, b: usize| names[a..=b].iter().map(|n| width(n) + 3).sum::<usize>();
    let mut start = 0;
    while start < sel && size(start, sel) + 2 > w {
        start += 1;
    }
    let mut v = vec![];
    if start > 0 {
        v.push(sp("… ", fg(MUTED)));
    }
    for (i, n) in names.iter().enumerate().skip(start) {
        if i > sel && len(&v) + width(n) + 4 > w {
            v.push(sp("…", fg(MUTED)));
            break;
        }
        v.push(chip(n, i == sel));
        v.push(Span::raw(" "));
    }
    v
}

/// The picked row of a list: a filled band with the accent at its left.
fn picked(f: &mut Frame, r: Rect, y: u16, rows: u16) {
    let band = Rect { x: r.x.saturating_sub(1), y, width: r.width + 2, height: rows }.intersection(Rect { x: r.x.saturating_sub(1), width: r.width + 2, ..r }).intersection(f.area());
    f.buffer_mut().set_style(band, Style::default().bg(SURFACE));
    for y in band.y..band.y + band.height {
        put(f, band, band.x, y, vec![sp("▌", fg(ACCENT).bg(SURFACE))]);
    }
}

fn rule(f: &mut Frame, r: Rect, y: u16) {
    put(f, r, r.x, y, vec![sp("─".repeat(r.width as usize), fg(BORDER))]);
}

/// A framed pane with its title in the frame; the space inside comes back.
fn pane(f: &mut Frame, app: &mut App, r: Rect, title: &str, right: Vec<S>, on: bool) -> Rect {
    if r.width < 4 || r.height < 3 {
        return Rect { width: 0, height: 0, ..r };
    }
    f.render_widget(Block::default().borders(Borders::ALL).border_type(BorderType::Rounded).border_style(fg(if on { ACCENT } else { BORDER })), r);
    let room = (r.width as usize).saturating_sub(8);
    let rw = if right.is_empty() || len(&right) + 6 > room { 0 } else { len(&right) + 2 };
    let head = Rect { x: r.x + 2, width: r.width - 4, height: 1, ..r };
    put(f, head, head.x, r.y, vec![sp(format!(" {} ", trunc(title, room.saturating_sub(rw + 2))), bold(if on { ACCENT } else { SOFT }))]);
    if rw > 0 {
        let mut v = vec![Span::raw(" ")];
        v.extend(right);
        v.push(Span::raw(" "));
        put_right(f, head, r.y, v);
    }
    let top = if r.height >= 9 { 2 } else { 1 };
    let side = if r.width > 30 { 3 } else { 1 };
    let inner = Rect { x: r.x + side, y: r.y + top, width: r.width.saturating_sub(2 * side), height: r.height - top - 1 };
    app.panels.push(inner);
    inner
}

/// "relay on main ↑1 ~4"
fn place(app: &App, cwd: &str) -> Vec<S> {
    let mut v = vec![sp(folder_name(cwd), fg(MUTED))];
    if let Some(Some(g)) = app.git.get(cwd) {
        v.push(sp(format!(" on {}", trunc(&g.branch, 24)), fg(MUTED)));
        if g.ahead > 0 {
            v.push(sp(format!(" ↑{}", g.ahead), fg(MUTED)));
        }
        if g.behind > 0 {
            v.push(sp(format!(" ↓{}", g.behind), fg(MUTED)));
        }
        if g.changed > 0 {
            v.push(sp(format!(" ~{}", g.changed), fg(WARN)));
        }
    }
    v
}

fn counts(diff: &[(char, String)]) -> Vec<S> {
    let n = |c: char| diff.iter().filter(|(x, _)| *x == c).count();
    let mut v = vec![];
    if n('+') > 0 {
        v.push(sp(format!("  +{}", n('+')), fg(OK)));
    }
    if n('-') > 0 {
        v.push(sp(format!("  -{}", n('-')), fg(ERR)));
    }
    v
}

/// "7 of 11" in what the AI says about its step.
pub fn progress(t: &str) -> Option<(usize, usize)> {
    let w: Vec<&str> = t.split_whitespace().collect();
    w.windows(3).rev().find_map(|x| {
        let n = |s: &str| s.trim_matches(|c: char| !c.is_ascii_digit()).parse::<usize>().ok();
        let (a, b) = (n(x[0])?, n(x[2])?);
        (x[1] == "of" && a <= b && (2..10_000).contains(&b)).then_some((a, b))
    })
}

/// A question as (what it asks, what about): "Bash: npm test" is a command to run.
fn question(q: &str) -> (String, String) {
    let (tool, what) = q.split_once(": ").unwrap_or((q, ""));
    let ask = match tool {
        "Bash" | "PowerShell" | "shell" => "Can I run this command?".into(),
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => "Can I change this file?".into(),
        "Read" => "Can I read this file?".into(),
        "WebFetch" => "Can I open this page?".into(),
        "WebSearch" => "Can I search the web?".into(),
        t => format!("Can I use {}?", t.rsplit("__").next().unwrap_or(t)),
    };
    (ask, what.to_string())
}

const LOGO: [&str; 5] = ["###  #### #     ##  #  #", "#  # #    #    #  # #  #", "###  ###  #    ####  ## ", "# #  #    #    #  #  #  ", "#  # #### #### #  #  #  "];

/// RELAY in half blocks, three rows high, fading along its letters.
fn logo() -> Vec<L> {
    let on = |x: usize, y: usize| LOGO.get(y).is_some_and(|l| l.as_bytes().get(x) == Some(&b'#'));
    let mix = |a: u8, b: u8, x: usize| (a as i32 + (b as i32 - a as i32) * x as i32 / 23) as u8;
    let col = |x: usize| Color::Rgb(mix(LOGO_START.0, LOGO_END.0, x), mix(LOGO_START.1, LOGO_END.1, x), mix(LOGO_START.2, LOGO_END.2, x));
    (0..3)
        .map(|row| {
            Line::from(
                (0..24)
                    .map(|x| {
                        let c = match (on(x, row * 2), on(x, row * 2 + 1)) {
                            (true, true) => "█",
                            (true, false) => "▀",
                            (false, true) => "▄",
                            _ => " ",
                        };
                        sp(c, fg(col(x)))
                    })
                    .collect::<Vec<_>>(),
            )
        })
        .collect()
}

// ---------- the frame ----------

pub fn draw(f: &mut Frame, app: &mut App) {
    app.hits.clear();
    app.panels.clear();
    let area = f.area();
    f.buffer_mut().set_style(area, Style::default().fg(TEXT).bg(BG));
    let gap = (area.height >= 24) as u16;
    let body = Rect { height: area.height.saturating_sub(1 + gap), ..area };
    app.side_shown = app.sidebar == SidebarSize::Extended && area.width >= SIDE_FROM && !matches!(app.overlay, Overlay::History(_));
    if matches!(app.overlay, Overlay::History(_)) {
        history(f, app, body);
    } else if app.side_shown {
        let sw = (area.width * 35 / 100).clamp(36, 60);
        main_pane(f, app, Rect { width: body.width - sw - 1, ..body });
        side(f, app, Rect { x: body.x + body.width - sw, width: sw, ..body });
    } else {
        main_pane(f, app, body);
    }
    if area.height > 0 {
        footer(f, app, Rect { x: area.x + 1.min(area.width), y: area.y + area.height - 1, width: area.width.saturating_sub(2), height: 1 });
    }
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
            app.info(format!("copied {n} character{}", if n == 1 { "" } else { "s" }));
        } else {
            app.error("couldn't copy to the clipboard");
        }
        app.dirty = true;
    }
    sel.highlight(f.buffer_mut());
    app.sel = Some(sel);
}

/// The keys of what is on screen now.
fn hints(app: &App) -> Vec<(&'static str, &'static str)> {
    if app.confirm_delete.is_some() {
        return vec![("ctrl+d", "delete"), ("esc", "keep")];
    }
    match &app.overlay {
        Overlay::History(_) if app.hist_list().is_empty() => vec![("tab", "mine or apps"), ("esc", "back")],
        Overlay::History(_) => vec![("↑↓", "pick"), ("→", "open"), ("tab", "mine or apps"), ("ctrl+d", "delete"), ("esc", "back")],
        Overlay::Help => vec![("esc", "close")],
        Overlay::Provider(_) => vec![("↑↓", "AI"), ("←→", "model"), ("t", "test"), ("enter", "use"), ("esc", "back")],
        Overlay::Tasks(_) => vec![("↑↓", "pick"), ("enter", "open"), ("c", "cancel"), ("esc", "back")],
        Overlay::New(n) => match n.focus {
            NewFocus::Folder => vec![("↑↓", "folder"), ("tab", "next field"), ("enter", "start"), ("esc", "back")],
            NewFocus::Provider => vec![("←→", "AI"), ("↑↓", "model"), ("tab", "next field"), ("enter", "start"), ("esc", "back")],
            NewFocus::Mode => vec![("←→", "mode"), ("tab", "next field"), ("enter", "start"), ("esc", "back")],
            NewFocus::Resume => vec![("↑↓", "chat"), ("tab", "next field"), ("enter", "continue"), ("esc", "back")],
        },
        Overlay::Git(g) if g.new_branch.is_some() => vec![("enter", "create"), ("esc", "back")],
        Overlay::Git(g) if g.diff.is_some() => vec![("↑↓", "scroll"), ("esc", "back")],
        Overlay::Git(g) => {
            let enter = match g.tab {
                GitTab::Branches => Some("switch"),
                GitTab::Changes => Some("open"),
                GitTab::Worktrees => Some("new chat there"),
                GitTab::Log => None,
            };
            let mut v = vec![("tab", "next"), ("↑↓", "pick")];
            v.extend(enter.map(|e| ("enter", e)));
            v.extend([("n", "new branch"), ("esc", "back")]);
            v
        }
        Overlay::None if !app.menu().is_empty() => vec![("↑↓", "pick"), ("enter", "run"), ("esc", "close")],
        Overlay::None if app.focus.is_some() => vec![("tab", "next chat"), ("enter", "open it large"), ("esc", "back")],
        Overlay::None if app.first_run() => vec![("↑↓", "pick AI"), ("/", "commands"), ("?", "shortcuts")],
        Overlay::None => {
            let mut v = vec![("←", "history")];
            if app.side_shown && !app.side().is_empty() {
                v.push(("tab", "next chat"));
            }
            v.push(("/", "commands"));
            if app.session().active() {
                v.push(("esc esc", "stop"));
            } else {
                v.push(("?", "shortcuts"));
            }
            v
        }
    }
}

fn footer(f: &mut Frame, app: &App, r: Rect) {
    let (p, m) = app.shown_provider(app.session());
    let mut right: Vec<S> = vec![];
    if let Some((msg, err, _)) = &app.status {
        right.push(sp(trunc(msg, (r.width as usize).saturating_sub(4)), fg(if *err { ERR } else { SOFT })));
    } else {
        if !app.side_shown && !matches!(app.overlay, Overlay::History(_)) {
            let n = |st: &[&str]| app.sessions.iter().filter(|s| s.uid != app.selected && app.is_mine(s) && st.contains(&s.state.as_str())).count();
            let (ask, work) = (n(&["needs_input"]), n(&["queued", "running"]));
            if ask > 0 {
                right.push(sp(format!("? {ask} need{} you   ", if ask == 1 { "s" } else { "" }), bold(ACCENT)));
            }
            if work > 0 {
                right.push(sp(format!("● {work} working   "), fg(WARN)));
            }
        }
        let ready = app.providers.iter().find(|x| x.name == p).is_none_or(|x| x.ready);
        right.push(sp(p, fg(if ready { TEXT } else { ERR })));
        if !m.is_empty() {
            right.push(sp(format!(" {}", trunc(&m, 30)), fg(MUTED)));
        }
        if let Some(mode) = &app.session().mode {
            right.push(sp(format!("  {mode}"), fg(MUTED)));
        }
    }
    // keys that fit beside it, whole ones only
    let room = (r.width as usize).saturating_sub(len(&right) + 2);
    let mut left: Vec<S> = vec![];
    for (k, what) in hints(app) {
        if len(&left) + width(k) + width(what) + 1 > room {
            break;
        }
        left.push(sp(k, bold(TEXT)));
        left.push(sp(format!(" {what}    "), fg(MUTED)));
    }
    put(f, r, r.x, r.y, left);
    put_right(f, r, r.y, right);
}

// ---------- the open chat ----------

fn main_pane(f: &mut Frame, app: &mut App, r: Rect) {
    let on = app.focus.is_none();
    let tool: Option<(&str, Vec<S>)> = match &app.overlay {
        Overlay::None | Overlay::History(_) => None,
        Overlay::Help => Some(("Shortcuts", vec![])),
        Overlay::Provider(v) if v.apps.is_some() => Some(("AI for apps", vec![sp("answers apps on this PC", fg(MUTED))])),
        Overlay::Provider(_) => Some(("Switch AI", vec![sp(if app.session().task_id.is_some() { "for this chat" } else { "for new chats" }, fg(MUTED))])),
        Overlay::New(_) => Some(("New chat", vec![])),
        Overlay::Git(g) => Some(("Git", place(app, &g.cwd))),
        Overlay::Tasks(t) => {
            let n = |st: &str| t.rows.iter().filter(|x| x["state"] == st).count();
            let (w, a) = (n("running") + n("queued"), n("needs_input"));
            Some(("Tasks", vec![sp(format!("{w} working, {a} need{} you", if a == 1 { "s" } else { "" }), fg(MUTED))]))
        }
    };
    if let Some((title, right)) = tool {
        let r = pane(f, app, r, title, right, on);
        return match &app.overlay {
            Overlay::Help => help(f, r),
            Overlay::Provider(v) => provider(f, app, v, r),
            Overlay::Tasks(t) => tasks(f, app, t, r),
            Overlay::Git(g) => git_view(f, app, g, r),
            Overlay::New(n) => new_chat(f, app, n, r),
            _ => {}
        };
    }
    let s = app.session().clone();
    let fresh = s.state == "draft" && s.items.is_empty() && s.resume.is_none();
    let first = fresh && app.first_run();
    let mut right = place(app, &s.cwd);
    if s.isolate && s.task_id.is_none() {
        right.push(sp(" + own copy", fg(ACCENT)));
    }
    let title = if first { "Welcome".into() } else { s.title.clone() };
    let r = pane(f, app, r, &title, if first { vec![] } else { right }, on);

    // from the bottom up: prompt, line, commands or the delete question, the chat
    let w = r.width as usize;
    let input = input_lines(app, w.saturating_sub(2));
    let shown = input.len().clamp(1, 6).min(r.height as usize);
    let py = r.y + r.height - shown as u16;
    for (i, l) in input[input.len() - shown..].iter().enumerate() {
        put(f, r, r.x, py + i as u16, l.spans.clone());
    }
    if on && w > 2 && shown > 0 {
        let (cx, cy) = cursor_pos(app, w.saturating_sub(2));
        let cy = cy.saturating_sub(input.len() - shown) as u16;
        f.set_cursor_position(Position { x: (r.x + 2 + cx as u16).min(r.x + r.width - 1), y: (py + cy).min(r.y + r.height - 1) });
    }
    let mut bottom = py;
    if bottom >= r.y + 2 {
        bottom -= 1 + (r.height >= 14) as u16;
        rule(f, r, bottom);
    }
    let mut chat_r = Rect { height: bottom.saturating_sub(r.y), ..r };
    let menu = app.menu();
    if !menu.is_empty() {
        let rows = (menu.len() as u16).min(chat_r.height.saturating_sub(1)) as usize;
        let sel = app.menu_sel.min(menu.len() - 1);
        let top = (sel + 1).saturating_sub(rows);
        let y0 = chat_r.y + chat_r.height - rows as u16;
        for (i, c) in menu.iter().enumerate().skip(top).take(rows) {
            let y = y0 + (i - top) as u16;
            if i == sel {
                picked(f, r, y, 1);
            }
            put(f, r, r.x + 2, y, vec![sp(pad(c.name, 13), bold(ACCENT)), sp(c.about, fg(if i == sel { TEXT } else { SOFT }))]);
        }
        chat_r.height = chat_r.height.saturating_sub(rows as u16 + 1);
    } else if app.confirm_delete == Some(s.uid) {
        chat_r.height = chat_r.height.saturating_sub(7);
        delete_box(f, &s, Rect { y: chat_r.y + chat_r.height, height: (bottom - chat_r.y - chat_r.height).min(6), ..r });
    }
    app.chat_area = chat_r;
    if fresh {
        welcome(f, app, chat_r, first);
    } else {
        chat(f, app, chat_r, s.uid, true);
    }
}

fn placeholder(app: &App) -> &'static str {
    let s = app.session();
    match s.state.as_str() {
        "needs_input" => "Or type an answer",
        "draft" if app.first_run() => "Ask your first question",
        "draft" if s.resume.is_none() => "Ask anything",
        "queued" | "running" => "Reply, sent when it is done",
        _ => "Reply",
    }
}

fn input_lines(app: &App, w: usize) -> Vec<L> {
    let lead = vec![sp("› ", bold(ACCENT))];
    let cont = vec![Span::raw("  ")];
    if app.input.is_empty() {
        return vec![Line::from(vec![lead[0].clone(), sp(placeholder(app), fg(MUTED))])];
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

fn welcome(f: &mut Frame, app: &App, r: Rect, first: bool) {
    let mid = |w: usize| r.x + (r.width.saturating_sub(w as u16)) / 2;
    let mut y = r.y + (r.height / 6).min(4);
    if r.height >= 12 {
        for l in logo() {
            put(f, r, mid(24), y, l.spans);
            y += 1;
        }
        y += 1;
    }
    if first {
        let ready: Vec<&Provider> = app.providers.iter().filter(|p| p.ready).collect();
        let bw = 42.min(r.width.saturating_sub(4) as usize);
        let x = mid(bw);
        let n = ready.len();
        let found = match n {
            0 => "No AI is ready on this PC".to_string(),
            1 => "Relay found 1 AI on this PC".into(),
            n => format!("Relay found {n} AIs on this PC"),
        };
        put(f, r, x, y, vec![sp(found, bold(TEXT))]);
        put(f, r, x, y + 1, vec![sp(if n == 0 { "relay providers says what is missing" } else { "Pick one, then ask" }, fg(MUTED))]);
        let now = app.shown_provider(app.session()).0;
        let b = Rect { x, width: bw as u16, ..r };
        for (i, p) in ready.iter().enumerate() {
            let y = y + 3 + i as u16;
            if p.name == now {
                picked(f, b, y, 1);
            }
            put(f, b, x + 1, y, vec![sp(p.name.clone(), bold(TEXT))]);
            put_right(f, b, y, vec![sp(format!("{} ", trunc(p.default_model.as_deref().unwrap_or(""), bw.saturating_sub(width(&p.name) + 4))), fg(SOFT))]);
        }
        return;
    }
    let ask = "What should we work on today?";
    put(f, r, mid(width(ask)), y, vec![sp(ask, bold(TEXT))]);
    let s = app.session();
    let (p, m) = app.shown_provider(s);
    let ai = if m.is_empty() { p } else { format!("{p}, {m}") };
    let x = mid(34.max(10 + width(&ai)).min(r.width as usize));
    for (i, (k, v)) in [("Folder", s.cwd.clone()), ("AI", ai), ("Mode", s.mode.clone().unwrap_or_else(|| "default".into()))].into_iter().enumerate() {
        let room = (r.x + r.width).saturating_sub(x + 10) as usize;
        let v = if width(&v) > room && k == "Folder" { folder_name(&v) } else { v };
        put(f, r, x, y + 2 + i as u16, vec![sp(pad(k, 10), fg(MUTED)), sp(trunc(&v, room), fg(TEXT))]);
    }
}

/// "Read 2 files, searched once"
fn summary(tools: &[(&str, &str)]) -> String {
    let group = |n: &str| match n {
        "Read" | "View" => 0,
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" | "Apply_patch" => 1,
        "Grep" | "Glob" | "Search" | "List" | "WebSearch" => 2,
        "Bash" | "PowerShell" | "Shell" => 3,
        _ => 4,
    };
    let mut parts = vec![];
    for g in 0..5 {
        let of: Vec<&str> = tools.iter().filter(|(n, _)| group(n) == g).map(|(_, a)| *a).collect();
        let files = of.iter().collect::<HashSet<_>>().len();
        let s = |n: usize| if n == 1 { "" } else { "s" };
        parts.push(match (g, of.len()) {
            (_, 0) => continue,
            (0, _) => format!("read {files} file{}", s(files)),
            (1, _) => format!("edited {files} file{}", s(files)),
            (2, 1) => "searched once".into(),
            (2, n) => format!("searched {n} times"),
            (3, n) => format!("ran {n} command{}", s(n)),
            (_, n) => format!("{n} other step{}", s(n)),
        });
    }
    let t = parts.join(", ");
    t[..1].to_uppercase() + &t[1..]
}

/// Lines in a rounded box with a title in its frame.
fn boxed(title: &str, c: Color, body: Vec<Vec<S>>, w: usize) -> Vec<L> {
    let w = w.clamp(8, 76);
    let title = trunc(title, w - 6);
    let edge = |s: &str| sp(s.to_string(), fg(c));
    let mut out = vec![Line::from(vec![edge("╭─ "), sp(title.clone(), bold(c)), edge(&format!(" {}╮", "─".repeat(w - 5 - width(&title))))])];
    for l in std::iter::once(vec![]).chain(body) {
        let fill = (w - 4).saturating_sub(len(&l));
        let mut v = vec![edge("│ ")];
        v.extend(l);
        v.push(Span::raw(" ".repeat(fill)));
        v.push(edge(" │"));
        out.push(Line::from(v));
    }
    out.push(Line::from(edge(&format!("╰{}╯", "─".repeat(w - 2)))));
    out
}

fn wrapped(t: &str, st: Style, w: usize, max: usize) -> Vec<Vec<S>> {
    let mut v: Vec<Vec<S>> = md::wrap(&[(t.to_string(), st)], w, &[], &[]).into_iter().map(|l| l.spans).collect();
    if v.len() > max {
        v.truncate(max);
        if let Some(l) = v.last_mut() {
            l.push(sp("…", st));
        }
    }
    v
}

/// An edit under its step, on a darker band.
fn diff_block(diff: &[(char, String)], w: usize, max: usize) -> Vec<L> {
    let w = w.saturating_sub(4);
    let mut out: Vec<L> = diff.iter().take(max).map(|(c, t)| diff_line(*c, None, t, w, 4)).collect();
    if diff.len() > max {
        out.push(Line::from(vec![Span::raw("    "), sp(pad(&format!(" {} more lines", diff.len() - max), w), fg(MUTED).bg(CODE_BG))]));
    }
    out
}

fn diff_line(c: char, n: Option<usize>, t: &str, w: usize, indent: usize) -> L {
    let (bg, mark, text) = match c {
        '+' => (ADDED, OK, TEXT),
        '-' => (REMOVED, ERR, TEXT),
        _ => (CODE_BG, MUTED, SOFT),
    };
    let num = n.map(|n| format!("{n:>5} ")).unwrap_or_else(|| " ".into());
    let room = w.saturating_sub(width(&num) + 2);
    Line::from(vec![Span::raw(" ".repeat(indent)), sp(num, fg(MUTED).bg(bg)), sp(format!("{c} "), fg(mark).bg(bg)), sp(pad(&t.replace('\t', "    "), room), fg(text).bg(bg))])
}

fn chat_lines(app: &App, s: &Session, w: usize, live: bool) -> (Vec<L>, Spots) {
    let mut out: Vec<L> = Vec::new();
    let mut spots: Spots = vec![];
    if !app.is_mine(s) {
        let by = s.caller.clone().unwrap_or_else(|| "another app".into());
        out.push(Line::from(sp(format!("Started by {by}"), fg(MUTED))));
    }
    let failed = s.state == "failed" && matches!(s.items.last(), Some(Item::Error(_)));
    let turn = s.items.iter().rposition(|i| matches!(i, Item::User(_))).unwrap_or(0);
    let elapsed = s.turn_started.map(|t| crate::client::duration(t.elapsed().as_secs() as i64)).unwrap_or_default();
    let mut running_shown = false;
    let mut i = 0;
    while i < s.items.len() {
        if !out.is_empty() {
            out.push(Line::from(""));
        }
        match &s.items[i] {
            Item::User(t) => out.extend(md::wrap(&[(t.replace('\n', " ⏎ "), bold(TEXT))], w, &[sp("› ", bold(ACCENT))], &[Span::raw("  ")])),
            Item::Queued(t) => out.extend(md::wrap(&[(format!("{t}  (next)"), fg(MUTED))], w, &[sp("› ", fg(MUTED))], &[Span::raw("  ")])),
            Item::Tool { .. } => {
                let end = s.items[i..].iter().position(|x| !matches!(x, Item::Tool { .. })).map(|n| i + n).unwrap_or(s.items.len());
                let steps: Vec<(&str, &str, &[(char, String)])> = s.items[i..end].iter().filter_map(|x| if let Item::Tool { name, arg, diff } = x { Some((name.as_str(), arg.as_str(), diff.as_slice())) } else { None }).collect();
                let names: Vec<(&str, &str)> = steps.iter().map(|(n, a, _)| (*n, *a)).collect();
                if i < turn {
                    out.push(Line::from(vec![Span::raw("  "), sp(trunc(&summary(&names), w.saturating_sub(2)), fg(MUTED))]));
                } else {
                    let skip = if steps.len() > 8 { steps.len() - 6 } else { 0 };
                    if skip > 0 {
                        out.push(Line::from(vec![Span::raw("  "), sp(trunc(&summary(&names[..skip]), w.saturating_sub(2)), fg(MUTED))]));
                    }
                    for (k, (name, arg, diff)) in steps.iter().enumerate().skip(skip) {
                        let now = s.active() && end == s.items.len() && k + 1 == steps.len();
                        let n = counts(diff);
                        let time = if now { format!("   {elapsed}") } else { String::new() };
                        let room = w.saturating_sub(5 + width(name) + len(&n) + width(&time));
                        let (icon, c) = if now { ("● ", WARN) } else { ("✓ ", OK) };
                        let mut l = vec![Span::raw("  "), sp(icon, fg(c)), sp(format!("{name} "), fg(TEXT)), sp(trunc(arg, room), fg(if now { TEXT } else { SOFT }))];
                        l.extend(n);
                        l.push(sp(time, fg(MUTED)));
                        out.push(Line::from(l));
                        out.extend(diff_block(diff, w, 8));
                        running_shown |= now;
                    }
                }
                i = end;
                continue;
            }
            Item::Answer(t) => out.extend(md::answer(t, w, Span::raw("  "))),
            Item::Note(t) => out.extend(md::wrap(&[(t.clone(), fg(MUTED))], w, &[Span::raw("  ")], &[Span::raw("  ")])),
            Item::Divider(t) => {
                let side = w.saturating_sub(width(t) + 2) / 2;
                out.push(Line::from(vec![sp("─".repeat(side), fg(BORDER)), sp(format!(" {t} "), fg(MUTED)), sp("─".repeat(side), fg(BORDER))]));
            }
            Item::Error(t) if failed && i + 1 == s.items.len() => {
                let bw = w.saturating_sub(2).min(76);
                let mut b = wrapped(t, fg(TEXT), bw.saturating_sub(4), 6);
                if live {
                    b.push(vec![]);
                    let (a, c) = (chip("alt+s Switch AI", true), chip("alt+r Retry", false));
                    let (aw, cw) = (width(&a.content) as u16, width(&c.content) as u16);
                    let at = out.len() + 2 + b.len();
                    spots.push((at, 4, aw, Hit::SwitchAi));
                    spots.push((at, 5 + aw, cw, Hit::Retry));
                    b.push(vec![a, Span::raw(" "), c]);
                }
                out.extend(indent(boxed("It stopped", ERR, b, bw)));
            }
            Item::Error(t) => out.extend(md::wrap(&[(t.clone(), fg(ERR))], w, &[sp("! ", bold(ERR))], &[Span::raw("  ")])),
        }
        i += 1;
    }
    if let Some(q) = &s.question {
        out.push(Line::from(""));
        let (ask, what) = question(q);
        let bw = w.saturating_sub(2).min(76);
        let mut b = vec![vec![sp(ask, bold(TEXT))]];
        b.extend(wrapped(&what, fg(SOFT), bw.saturating_sub(4), 6));
        if live {
            b.push(vec![]);
            let at = out.len() + 2 + b.len();
            let mut x = 4;
            let mut row = vec![];
            for (t, on, r) in [("alt+y Allow", true, Reply::Allow), ("alt+n Deny", false, Reply::Deny), ("alt+a Always", false, Reply::Always)] {
                let c = chip(t, on);
                let cw = width(&c.content) as u16;
                spots.push((at, x, cw, Hit::Answer(s.uid, r)));
                row.extend([c, Span::raw(" ")]);
                x += cw + 1;
            }
            b.push(row);
        }
        out.extend(indent(boxed("Needs your answer", ACCENT, b, bw)));
    } else if s.active() && !running_shown {
        out.push(Line::from(""));
        let prov = s.provider.clone().unwrap_or_else(|| "the AI".into());
        let what = match (s.state.as_str(), s.queue_pos) {
            _ if s.last_tool.as_ref().is_some_and(|t| t.starts_with("Passing")) => s.last_tool.clone().unwrap_or_default(),
            ("queued", Some(1)) => format!("Next in line for {prov}"),
            ("queued", Some(n)) if n > 1 => format!("Number {n} in line for {prov}"),
            ("queued", _) => format!("Starting {prov}"),
            _ => "Working".into(),
        };
        out.push(Line::from(vec![Span::raw("  "), sp("● ", fg(WARN)), sp(what, fg(TEXT)), sp(format!("   {elapsed}"), fg(MUTED))]));
    } else if let Some(fo) = &s.footer {
        out.push(Line::from(""));
        out.push(Line::from(vec![Span::raw("  "), sp(trunc(fo, w.saturating_sub(2)), fg(MUTED))]));
    }
    if s.loading {
        out.push(Line::from(sp("  Loading…", fg(MUTED))));
    }
    (out, spots)
}

fn indent(lines: Vec<L>) -> impl Iterator<Item = L> {
    lines.into_iter().map(|mut l| {
        l.spans.insert(0, Span::raw("  "));
        l
    })
}

/// A chat's last lines (or as far up as it is scrolled). `live`: with its buttons.
fn chat(f: &mut Frame, app: &mut App, r: Rect, uid: u64, live: bool) {
    let Some(s) = app.sessions.iter().find(|s| s.uid == uid).cloned() else { return };
    let (lines, spots) = chat_lines(app, &s, r.width as usize, live);
    let h = r.height as usize;
    let max = lines.len().saturating_sub(h);
    let scroll = s.scroll.min(max);
    if scroll != s.scroll {
        if let Some(s) = app.sessions.iter_mut().find(|s| s.uid == uid) {
            s.scroll = scroll;
        }
    }
    let start = lines.len().saturating_sub(h + scroll);
    for (i, l) in lines.into_iter().skip(start).take(h).enumerate() {
        put(f, r, r.x, r.y + i as u16, l.spans);
    }
    if scroll > 0 && h > 0 {
        let note = format!(" ↓ {scroll} more ");
        let y = r.y + r.height - 1;
        let nw = (width(&note) as u16).min(r.width);
        put_right(f, r, y, vec![sp(note, fg(ACCENT).bg(SURFACE))]);
        app.hits.push((Rect { x: r.x + r.width - nw, y, width: nw, height: 1 }, Hit::End));
    }
    for (line, x, w, hit) in spots {
        if line >= start && line < start + h {
            app.hits.push((Rect { x: r.x + x, y: r.y + (line - start) as u16, width: w, height: 1 }, hit));
        }
    }
}

fn delete_box(f: &mut Frame, s: &Session, r: Rect) {
    let w = (r.width as usize).min(76);
    let body = vec![
        vec![sp(trunc(&s.title, w.saturating_sub(42).max(8)), bold(TEXT)), sp(" is removed for every app, for good.", fg(TEXT))],
        vec![],
        vec![sp(" ctrl+d Delete ", bold(ON_ACCENT).bg(ERR)), Span::raw(" "), chip("esc Keep", false)],
    ];
    for (i, l) in boxed("Delete this chat?", ERR, body, w).into_iter().enumerate() {
        put(f, r, r.x, r.y + i as u16, l.spans);
    }
}

// ---------- the chats beside ----------

fn side(f: &mut Frame, app: &mut App, r: Rect) {
    let uids = app.side();
    if uids.is_empty() {
        let r = pane(f, app, r, "Other chats", vec![], false);
        put(f, r, r.x, r.y, vec![sp("Nothing here yet", bold(TEXT))]);
        for (i, l) in wrapped("When you have more than one chat, the others show here as they work.", fg(MUTED), r.width as usize, 4).into_iter().enumerate() {
            put(f, r, r.x, r.y + 2 + i as u16, l);
        }
        return;
    }
    let fit = (r.height / 8).clamp(1, 3).min(uids.len() as u16);
    let answers = app.answers_to();
    let mut y = r.y;
    for (i, uid) in uids.into_iter().take(fit as usize).enumerate() {
        let h = r.height / fit + ((i as u16) < r.height % fit) as u16;
        let area = Rect { y, height: h, ..r };
        y += h;
        let Some(s) = app.sessions.iter().find(|s| s.uid == uid).cloned() else { continue };
        let on = app.focus == Some(uid);
        let (_, c, word) = state_look(&s.state);
        let inner = pane(f, app, area, &s.title, vec![sp(word, bold(c))], on);
        beside(f, app, &s, inner, on, answers == Some(uid));
        app.hits.push((area, Hit::Session(uid)));
    }
}

fn beside(f: &mut Frame, app: &mut App, s: &Session, r: Rect, on: bool, keyed: bool) {
    let (w, h) = (r.width as usize, r.height as usize);
    if w < 8 || h == 0 {
        return;
    }
    let mut lines: Vec<Vec<S>> = vec![];
    let foot = vec![sp(trunc(&format!("{} in {}", crate::client::ago(&s.created), folder_name(&s.cwd)), w), fg(MUTED))];
    let answer = s.items.iter().rev().find_map(|i| if let Item::Answer(t) = i { Some(t.as_str()) } else { None }).unwrap_or("");
    if let Some(q) = &s.question {
        let (ask, what) = question(q);
        lines.push(vec![sp(ask, bold(TEXT))]);
        lines.extend(wrapped(&what, fg(SOFT), w, h.saturating_sub(3).clamp(1, 4)));
        let y = r.y + (lines.len() as u16 + 1).min(r.height - 1);
        if on || keyed {
            let mut x = r.x;
            for (long, short, first, reply) in [("alt+y Allow", "y Allow", true, Reply::Allow), ("alt+n Deny", "n Deny", false, Reply::Deny)] {
                let c = chip(if on { short } else { long }, first);
                let cw = width(&c.content) as u16;
                put(f, r, x, y, vec![c]);
                app.hits.push((Rect { x, y, width: cw, height: 1 }.intersection(r), Hit::Answer(s.uid, reply)));
                x += cw + 1;
            }
        } else {
            put(f, r, r.x, y, vec![sp("tab", bold(TEXT)), sp(" to answer", fg(MUTED))]);
        }
    } else if s.active() {
        let turn = s.items.iter().rposition(|i| matches!(i, Item::User(_))).unwrap_or(0);
        let steps: Vec<&Item> = s.items[turn.min(s.items.len())..].iter().filter(|i| matches!(i, Item::Tool { .. })).collect();
        let last = s.items.last().is_some_and(|i| matches!(i, Item::Tool { .. }));
        for (k, it) in steps.iter().enumerate().skip(steps.len().saturating_sub(4.min(h.saturating_sub(2)))) {
            let Item::Tool { name, arg, diff } = it else { continue };
            let now = last && k + 1 == steps.len();
            let n = counts(diff);
            let (icon, c) = if now { ("● ", WARN) } else { ("✓ ", OK) };
            let mut l = vec![sp(icon, fg(c)), sp(trunc(&format!("{name} {arg}"), w.saturating_sub(2 + len(&n))), fg(if now { TEXT } else { SOFT }))];
            l.extend(n);
            lines.push(l);
        }
        let said = answer.trim().lines().last().unwrap_or("").to_string();
        if !last {
            let text = if said.is_empty() || s.state == "queued" { state_look(&s.state).2.to_string() } else { said.clone() };
            lines.push(vec![sp("● ", fg(WARN)), sp(trunc(&text, w - 2), fg(TEXT))]);
        }
        if let Some((a, b)) = progress(if last { s.last_tool.as_deref().unwrap_or("") } else { &said }) {
            let y = r.y + lines.len() as u16 + 1;
            let full = w * a / b;
            put(f, r, r.x, y, vec![sp("▄".repeat(full), fg(WARN)), sp("▄".repeat(w - full), fg(SURFACE))]);
        }
    } else {
        let err = s.items.iter().rev().find_map(|i| if let Item::Error(t) = i { Some(t.as_str()) } else { None }).filter(|_| s.state == "failed");
        let room = h.saturating_sub(2).max(1);
        if let Some(e) = err {
            lines.extend(wrapped(e, fg(ERR), w, room));
        } else if !answer.trim().is_empty() {
            // how it ended: the last paragraph
            let end = answer.trim().rsplit("\n\n").next().unwrap_or("").replace('\n', " ");
            let segs = md::inline(end.trim_start_matches(['#', '-', '*', ' ']), fg(TEXT));
            lines.extend(md::wrap(&segs, w, &[], &[]).into_iter().take(room).map(|l| l.spans));
        } else if s.loading {
            lines.push(vec![sp("Loading…", fg(MUTED))]);
        }
        let y = r.y + if lines.is_empty() { 0 } else { (lines.len() as u16 + 1).min(r.height - 1) };
        put(f, r, r.x, y, foot);
    }
    for (i, l) in lines.into_iter().enumerate() {
        put(f, r, r.x, r.y + i as u16, l);
    }
}

// ---------- history ----------

fn history(f: &mut Frame, app: &mut App, r: Rect) {
    let Overlay::History(h) = &app.overlay else { return };
    let (query, sel) = (h.query.clone(), h.sel);
    let list = app.hist_list();
    let both = r.width >= PREVIEW_FROM;
    let lw = if both { (r.width * 2 / 5).clamp(40, 64) } else { r.width };
    let n = list.len();
    let right = match (n, query.is_empty()) {
        (0, true) => vec![],
        (_, false) => vec![sp(format!("{n} found"), fg(MUTED))],
        _ => vec![sp(format!("{n} chat{}", if n == 1 { "" } else { "s" }), fg(MUTED))],
    };
    let i = pane(f, app, Rect { width: lw, ..r }, "History", right, true);
    let w = i.width as usize;
    let mut x = i.x;
    for (name, l) in [("Mine", List::Sessions), ("Apps", List::Headless)] {
        let c = chip(name, app.list == l);
        let cw = width(&c.content) as u16;
        put(f, i, x, i.y, vec![c]);
        app.hits.push((Rect { x, y: i.y, width: cw, height: 1 }.intersection(i), Hit::List(l)));
        x += cw + 1;
    }
    let mut q = if query.is_empty() { vec![sp(" ", fg(MUTED).bg(SURFACE)), sp("Type to search", fg(MUTED).bg(SURFACE))] } else { vec![sp(format!(" {query}"), bold(TEXT).bg(SURFACE))] };
    q.push(sp(" ".repeat(w.saturating_sub(len(&q))), Style::default().bg(SURFACE)));
    put(f, i, i.x, i.y + 2, q);
    if i.height > 2 && i.width > 1 {
        f.set_cursor_position(Position { x: (i.x + 1 + width(&query) as u16).min(i.x + i.width - 1), y: i.y + 2 });
    }
    let rows = Rect { y: i.y + 4.min(i.height), height: i.height.saturating_sub(4), ..i };
    if list.is_empty() {
        let (a, b) = match (query.is_empty(), app.list) {
            (false, _) => ("Nothing found", "Other words may find it."),
            (_, List::Sessions) => ("No chats yet", "Your chats will be listed here."),
            _ => ("No chats from apps yet", "Chats that apps start are listed here."),
        };
        put(f, rows, rows.x, rows.y, vec![sp(a, bold(TEXT))]);
        put(f, rows, rows.x, rows.y + 1, vec![sp(trunc(b, w), fg(MUTED))]);
    }
    // three rows a chat, two when that shows more of a long list
    let step = if list.len() * 3 > rows.height as usize { 2 } else { 3 };
    let fit = ((rows.height + step - 2) / step).max(1) as usize;
    let at = list.iter().position(|&k| Some(app.sessions[k].uid) == sel).unwrap_or(0);
    let first = (at + 1).saturating_sub(fit);
    for (k, &ix) in list.iter().enumerate().skip(first).take(fit) {
        let s = &app.sessions[ix];
        let y = rows.y + (k - first) as u16 * step;
        if k == at {
            picked(f, rows, y, 2);
        }
        let (icon, c, word) = state_look(&s.state);
        let age = age_of(&s.created);
        put(f, rows, rows.x, y, vec![sp(format!("{icon} "), bold(c)), sp(trunc(&s.title, w.saturating_sub(3 + width(&age))), bold(TEXT))]);
        put_right(f, rows, y, vec![sp(age, fg(MUTED))]);
        let who = if app.list == List::Headless { s.caller.clone().unwrap_or_default() } else { folder_name(&s.cwd) };
        let last = match (&s.question, s.items.last()) {
            (Some(q), _) => question(q).0,
            (_, Some(Item::Answer(t) | Item::Error(t))) => crate::client::one_line(t.trim_start_matches(['#', ' ']), 100),
            (_, Some(Item::Tool { name, arg, .. })) => format!("{name} {arg}"),
            _ => word.to_string(),
        };
        let l2 = vec![Span::raw("  "), sp(format!("{}  ", trunc(&who, 18)), fg(SOFT)), sp(trunc(&last, w.saturating_sub(4 + width(&who).min(18))), fg(MUTED))];
        put(f, rows, rows.x, y + 1, l2);
        let uid = s.uid;
        app.hits.push((Rect { x: rows.x, y, width: rows.width, height: 2 }.intersection(rows), Hit::Pick(uid)));
    }
    let asked = app.confirm_delete.and_then(|u| app.sessions.iter().find(|s| s.uid == u)).cloned();
    if !both {
        if let Some(s) = asked {
            let y = i.y + i.height.saturating_sub(6);
            let b = Rect { y, height: 6.min(i.height), ..i };
            f.render_widget(ratatui::widgets::Clear, b);
            f.buffer_mut().set_style(b, Style::default().bg(BG));
            delete_box(f, &s, b);
        }
        return;
    }
    let pr = Rect { x: r.x + lw + 1, width: r.width - lw - 1, ..r };
    match sel.and_then(|u| app.sessions.iter().find(|s| s.uid == u)).cloned() {
        Some(s) => {
            let right = place(app, &s.cwd);
            let mut i = pane(f, app, pr, &s.title, right, false);
            if let Some(s) = asked {
                i.height = i.height.saturating_sub(7);
                delete_box(f, &s, Rect { y: i.y + i.height + 1, height: 6, ..i });
            }
            chat(f, app, i, s.uid, false);
        }
        None => {
            let i = pane(f, app, pr, NEW, vec![], false);
            let mid = |w: u16| i.x + i.width.saturating_sub(w) / 2;
            for (k, l) in logo().into_iter().enumerate() {
                put(f, i, mid(24), i.y + 5 + k as u16, l.spans);
            }
            put(f, i, mid(23), i.y + 9, vec![sp("esc", bold(TEXT)), sp(" and type a question", fg(MUTED))]);
        }
    }
}

// ---------- tools in the large pane ----------

fn help(f: &mut Frame, r: Rect) {
    let groups: [(&str, &[(&str, &str)]); 4] = [
        ("Chats", &[("←", "history"), ("tab", "next chat"), ("alt+↑↓", "switch chat"), ("ctrl+n", "new chat"), ("ctrl+d", "delete chat"), ("ctrl+b", "hide the side")]),
        ("Writing", &[("enter", "send"), ("shift+enter", "new line"), ("↑", "last message"), ("esc esc", "stop the AI"), ("/", "commands")]),
        ("Answers", &[("alt+y", "allow"), ("alt+n", "deny"), ("alt+a", "always allow"), ("alt+s", "switch AI"), ("alt+r", "retry")]),
        ("Screen", &[("ctrl+g", "git"), ("page up/down", "scroll"), ("drag", "copy text"), ("ctrl+c twice", "quit")]),
    ];
    let two = r.width >= 56;
    let col = r.width / 2;
    let mut y = [r.y, r.y];
    for (i, (name, rows)) in groups.iter().enumerate() {
        let c = if two { i % 2 } else { 0 };
        let x = r.x + c as u16 * col;
        put(f, r, x, y[c], vec![sp(*name, bold(ACCENT))]);
        for (k, (key, what)) in rows.iter().enumerate() {
            put(f, r, x, y[c] + 1 + k as u16, vec![sp(pad(key, 14), bold(TEXT)), sp(*what, fg(MUTED))]);
        }
        y[c] += rows.len() as u16 + 2;
        if two && c == 1 {
            y = [y[0].max(y[1]); 2];
        }
    }
}

fn provider(f: &mut Frame, app: &App, v: &ProviderView, r: Rect) {
    let w = r.width as usize;
    let fit = (r.height.saturating_sub(7) as usize).max(1);
    let first = (v.sel + 1).saturating_sub(fit);
    let nw = app.providers.iter().map(|p| width(&p.name)).max().unwrap_or(8).min(24) + 3;
    let mut y = r.y;
    for (i, p) in app.providers.iter().enumerate().skip(first).take(fit) {
        if i == v.sel {
            picked(f, r, y, 1);
        }
        let room = w.saturating_sub(nw + 2 + width(&p.state) + 1);
        put(f, r, r.x + 1, y, vec![sp(pad(&p.name, nw), if p.ready { bold(TEXT) } else { fg(MUTED) }), sp(trunc(p.default_model.as_deref().unwrap_or("default"), room), fg(if p.ready { SOFT } else { MUTED }))]);
        let state = if p.state == "ready" { "Ready".to_string() } else { p.state.clone() };
        put_right(f, r, y, vec![sp(state, fg(if p.ready { OK } else { ERR }))]);
        y += 1;
    }
    y += 1;
    let Some(p) = app.providers.get(v.sel) else { return };
    put(f, r, r.x + 1, y, vec![sp("Model", bold(ACCENT))]);
    let models = app.models.get(&p.name).cloned().unwrap_or_default();
    let line = if models.is_empty() { vec![sp("Loading…", fg(MUTED))] } else { chips(&models, v.model, w.saturating_sub(2)) };
    put(f, r, r.x + 1, y + 2, line);
    let now = app.shown_provider(app.session()).0;
    let note = match (&v.test, &v.apps) {
        (Some(t), _) => t.clone(),
        (_, Some(_)) if !p.answers => crate::apps::NO_ANSWER.into(),
        (_, None) if app.session().task_id.is_some() && p.name != now => "It gets a summary of this chat with your next message.".into(),
        _ => p.description.clone(),
    };
    put(f, r, r.x + 1, y + 4, vec![sp(trunc(&note, w.saturating_sub(1)), fg(MUTED))]);
}

fn tasks(f: &mut Frame, app: &App, t: &TasksView, r: Rect) {
    let w = r.width as usize;
    let tail = if t.tail.is_empty() { 0 } else { t.tail.len() as u16 + 1 };
    let fit = (r.height.saturating_sub(1 + tail) as usize).max(1);
    let tw = w.saturating_sub(2 + 16 + 12 + 6).max(8);
    put(f, r, r.x + 1, r.y, vec![sp(format!("{}{}{}", pad("TASK", tw), pad("AI", 16), pad("STATE", 12)), fg(MUTED))]);
    put_right(f, r, r.y, vec![sp("AGE", fg(MUTED))]);
    let first = (t.sel + 1).saturating_sub(fit);
    let mut y = r.y + 1;
    for (k, x) in t.rows.iter().enumerate().skip(first).take(fit) {
        let (_, c, word) = state_look(x["state"].as_str().unwrap_or(""));
        if k == t.sel {
            picked(f, r, y, 1);
        }
        let ai = x["provider"].as_str().unwrap_or("");
        put(f, r, r.x + 1, y, vec![sp(pad(&trunc(&app.title_of(x), tw - 1), tw), bold(TEXT)), sp(pad(&trunc(ai, 15), 16), fg(SOFT)), sp(word, fg(c))]);
        put_right(f, r, y, vec![sp(age_of(x["created"].as_str().unwrap_or("")), fg(MUTED))]);
        y += 1;
    }
    for (i, l) in t.tail.iter().enumerate() {
        put(f, r, r.x, y + 1 + i as u16, vec![sp(format!(" {}", pad(l, w.saturating_sub(1))), fg(SOFT).bg(CODE_BG))]);
    }
}

/// A unified diff as numbered lines, without git's own header lines.
pub fn diff_rows(lines: &[String]) -> Vec<(char, Option<usize>, String)> {
    let (mut old, mut new) = (0usize, 0usize);
    let mut started = false;
    let mut out = vec![];
    for l in lines {
        if let Some(h) = l.strip_prefix("@@ -") {
            let num = |s: &str| s.split([',', ' ']).next().and_then(|n| n.parse().ok()).unwrap_or(1);
            old = num(h);
            new = h.split_once('+').map(|(_, n)| num(n)).unwrap_or(1);
            if started {
                out.push((' ', None, "⋯".into()));
            }
            started = true;
            continue;
        }
        if !started {
            continue;
        }
        let c = l.chars().next().unwrap_or(' ');
        let text = l.get(c.len_utf8().min(l.len())..).unwrap_or("").to_string();
        match c {
            '+' => {
                out.push(('+', Some(new), text));
                new += 1;
            }
            '-' => {
                out.push(('-', Some(old), text));
                old += 1;
            }
            '\\' => {}
            ' ' => {
                out.push((' ', Some(new), text));
                old += 1;
                new += 1;
            }
            // the next file of the same diff
            _ => started = false,
        }
    }
    // a new file git doesn't know, or a binary one: as it came
    if out.is_empty() { lines.iter().map(|l| (if l.starts_with('+') { '+' } else { ' ' }, None, l.trim_start_matches('+').to_string())).collect() } else { out }
}

fn diff_view(f: &mut Frame, r: Rect, title: &str, lines: &[String], top: usize) {
    if r.height < 2 {
        return;
    }
    let w = r.width as usize;
    let rows = diff_rows(lines);
    let marks: Vec<(char, String)> = rows.iter().map(|(c, _, _)| (*c, String::new())).collect();
    f.buffer_mut().set_style(Rect { height: 1, ..r }, Style::default().bg(CODE_BG));
    put(f, r, r.x + 1, r.y, vec![sp(trunc(title, w.saturating_sub(16)), bold(TEXT))]);
    let mut n = counts(&marks);
    n.push(Span::raw(" "));
    put_right(f, r, r.y, n);
    for (i, (c, n, t)) in rows.iter().skip(top).take(r.height as usize - 1).enumerate() {
        put(f, r, r.x, r.y + 1 + i as u16, diff_line(*c, *n, t, w, 0).spans);
    }
}

fn git_view(f: &mut Frame, app: &App, g: &GitView, r: Rect) {
    let w = r.width as usize;
    if let Some((title, lines, top)) = &g.diff {
        return diff_view(f, r, title, lines, *top);
    }
    let d = g.detail.clone().unwrap_or_default();
    let count = |n: usize, from: usize| if n > from { format!(" {n}") } else { String::new() };
    let tabs = [
        (GitTab::Branches, "Branches".to_string()),
        (GitTab::Changes, format!("Changes{}", count(d.changes.len(), 0))),
        (GitTab::Log, "Log".into()),
        (GitTab::Worktrees, format!("Worktrees{}", count(d.worktrees.len(), 1))),
    ];
    let mut v = vec![];
    for (t, name) in tabs {
        v.extend([chip(&name, t == g.tab), Span::raw(" ")]);
    }
    put(f, r, r.x, r.y, v);
    let mut list = Rect { y: r.y + 2.min(r.height), height: r.height.saturating_sub(2), ..r };
    if let Some(name) = &g.new_branch {
        put(f, list, list.x, list.y, vec![sp("New branch ", bold(ACCENT)), sp(name.clone(), fg(TEXT)), sp("▌", fg(ACCENT))]);
        list = Rect { y: list.y + 2.min(list.height), height: list.height.saturating_sub(2), ..list };
    }
    let rows = git_rows(g);
    if rows == 0 {
        let t = if g.detail.is_none() { "Reading git…" } else { "Nothing here" };
        return put(f, list, list.x, list.y, vec![sp(t, fg(MUTED))]);
    }
    // the picked change's diff takes what the list leaves
    let fit = if g.tab == GitTab::Changes { rows.min((list.height as usize / 3).max(3)) } else { list.height as usize }.max(1);
    let first = (g.sel + 1).saturating_sub(fit);
    let ago = |t: i64| crate::client::age(chrono::Utc::now().timestamp() - t);
    for k in first..rows.min(first + fit) {
        let y = list.y + (k - first) as u16;
        if y >= list.y + list.height {
            break;
        }
        if k == g.sel {
            picked(f, list, y, 1);
        }
        let x = list.x + 1;
        match g.tab {
            GitTab::Branches => {
                let b = &d.branches[k];
                let nw = 30.min(w / 2);
                let c = if b.current { ACCENT } else if b.remote { MUTED } else { TEXT };
                put(f, list, x, y, vec![sp(if b.current { "● " } else { "  " }, fg(ACCENT)), sp(pad(&b.name, nw), if b.current { bold(c) } else { fg(c) }), sp(format!(" {}", pad(&b.sync, 8)), fg(MUTED)), sp(trunc(&b.subject, w.saturating_sub(nw + 18)), fg(SOFT))]);
                put_right(f, list, y, vec![sp(ago(b.when), fg(MUTED))]);
            }
            GitTab::Changes => {
                let c = &d.changes[k];
                let col = match c.kind {
                    'A' | '?' => OK,
                    'D' | 'U' => ERR,
                    _ => WARN,
                };
                put(f, list, x, y, vec![sp(format!("{}  ", if c.kind == '?' { 'A' } else { c.kind }), bold(col)), sp(trunc(&c.path, w.saturating_sub(20)), fg(TEXT))]);
                let mut n = vec![];
                if let Some(a) = c.added.filter(|a| *a > 0) {
                    n.push(sp(format!("+{a}"), fg(OK)));
                }
                if let Some(a) = c.removed.filter(|a| *a > 0) {
                    n.push(sp(format!("  -{a}"), fg(ERR)));
                }
                put_right(f, list, y, n);
            }
            GitTab::Log => {
                let c = &d.log[k];
                put(f, list, x, y, vec![sp(format!("{} ", c.hash), fg(ACCENT)), sp(pad(&c.subject, w.saturating_sub(34)), fg(TEXT)), sp(format!(" {}", trunc(&c.author, 16)), fg(MUTED))]);
                put_right(f, list, y, vec![sp(ago(c.when), fg(MUTED))]);
            }
            GitTab::Worktrees => {
                let t = &d.worktrees[k];
                let here = t.path.eq_ignore_ascii_case(g.cwd.trim_end_matches('\\'));
                put(f, list, x, y, vec![sp(trunc(&t.path, w.saturating_sub(width(&t.branch) + 4)), fg(if here { ACCENT } else { TEXT }))]);
                put_right(f, list, y, vec![sp(t.branch.clone(), fg(MUTED))]);
            }
        }
    }
    if let (GitTab::Changes, Some((path, lines))) = (g.tab, &g.preview) {
        let y = list.y + fit as u16 + 1;
        diff_view(f, Rect { y, height: (list.y + list.height).saturating_sub(y), ..list }, path, lines, 0);
    }
    let _ = app;
}

fn new_chat(f: &mut Frame, app: &App, n: &NewView, r: Rect) {
    let w = r.width as usize;
    let label = |t: &str, on: NewFocus| sp(pad(t, 8), bold(if n.focus == on { ACCENT } else { SOFT }));
    let mut y = r.y;
    put(f, r, r.x, y, vec![label("Folder", NewFocus::Folder)]);
    let cur = if n.focus == NewFocus::Folder { "▌" } else { "" };
    // the end of a long path is the part being typed
    let mut path = n.folder.clone();
    while width(&path) > w.saturating_sub(4) {
        path.remove(0);
    }
    let text = format!(" {path}{cur}");
    put(f, r, r.x, y + 1, vec![sp(pad(&text, w), fg(TEXT).bg(SURFACE))]);
    y += 3;
    let room = (r.height.saturating_sub(14) as usize).max(2);
    let first = (n.sel + 1).min(n.sugg.len()).saturating_sub(room);
    for (i, s) in n.sugg.iter().enumerate().skip(first).take(room) {
        let on = i == n.sel && n.focus == NewFocus::Folder;
        if on {
            picked(f, r, y, 1);
        }
        let branch = match app.git.get(s) {
            Some(Some(g)) => g.branch.clone(),
            _ => String::new(),
        };
        put(f, r, r.x + 1, y, vec![sp(trunc(s, w.saturating_sub(width(&branch) + 4)), if on { bold(TEXT) } else { fg(SOFT) })]);
        put_right(f, r, y, vec![sp(branch, fg(MUTED))]);
        y += 1;
    }
    let git = n.sugg.first().is_some_and(|s| matches!(app.git.get(s), Some(Some(_))));
    if n.sel == n.sugg.len() && n.focus == NewFocus::Folder {
        picked(f, r, y, 1);
    }
    put(f, r, r.x + 1, y, vec![sp("+ Own copy of the folder", fg(if git { TEXT } else { MUTED })), sp(if git { "  its own branch, merge it later" } else { "  needs a git folder" }, fg(MUTED))]);
    y += 2;
    let names: Vec<String> = app.providers.iter().map(|p| p.name.clone()).collect();
    let mut v = vec![label("AI", NewFocus::Provider)];
    v.extend(if names.is_empty() { vec![sp("Loading…", fg(MUTED))] } else { chips(&names, n.provider, w.saturating_sub(8)) });
    put(f, r, r.x, y, v);
    y += 1;
    let p = app.providers.get(n.provider);
    let model = p.and_then(|p| app.models.get(&p.name)).and_then(|m| m.get(n.model)).cloned().or(p.and_then(|p| p.default_model.clone())).unwrap_or_else(|| "default".into());
    put(f, r, r.x, y, vec![Span::raw(" ".repeat(9)), sp(trunc(&model, w.saturating_sub(10)), fg(SOFT))]);
    y += 2;
    let mut v = vec![label("Mode", NewFocus::Mode)];
    v.extend(chips(&MODES.map(String::from), n.mode, w.saturating_sub(8)));
    put(f, r, r.x, y, v);
    y += 2;
    put(f, r, r.x, y, vec![sp("Or continue one from this folder", bold(if n.focus == NewFocus::Resume { ACCENT } else { SOFT }))]);
    y += 1;
    if n.resumable.is_empty() {
        put(f, r, r.x + 1, y, vec![sp(if p.is_some_and(|p| !p.sessions) { "This AI doesn't list its chats" } else { "None" }, fg(MUTED))]);
    }
    for (i, s) in n.resumable.iter().enumerate().take(5) {
        let on = i == n.resume_sel && n.focus == NewFocus::Resume;
        if on {
            picked(f, r, y, 1);
        }
        let title = s["title"].as_str().or(s["first_prompt"].as_str()).unwrap_or("");
        put(f, r, r.x + 1, y, vec![sp(crate::client::one_line(title, w.saturating_sub(8)), fg(if on { TEXT } else { SOFT }))]);
        put_right(f, r, y, vec![sp(s["last_activity"].as_str().map(age_of).unwrap_or_default(), fg(MUTED))]);
        y += 1;
    }
}
