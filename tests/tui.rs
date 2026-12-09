//! The chat screen against a running service: start a session, stream its
//! reply, continue it, open a second one and switch between them, git.

mod common;
use common::*;
use crossterm::event::{KeyCode, KeyModifiers};
use relay::tui::testing::Driver;
use relay::tui::{Hit, Overlay};
use std::sync::Arc;

const NONE: KeyModifiers = KeyModifiers::NONE;

fn git(dir: &std::path::Path, args: &[&str]) {
    let ok = std::process::Command::new("git").arg("-C").arg(dir).args(args).output().unwrap().status.success();
    assert!(ok, "git {args:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn sessions_stream_continue_and_switch() {
    let h = H::start(&[("fj", json_provider("fj", &[], ""))], "").await;
    let client = Arc::new(relay::client::Client::connect_to(&h.base, &h.key).await.unwrap());
    let folder = tmpdir("tui-folder");
    git(&folder, &["init", "-q", "-b", "main"]);
    git(&folder, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "first"]);
    std::fs::write(folder.join("notes.txt"), "x").unwrap();
    let cwd = folder.display().to_string();
    let mut d = Driver::new(client, &cwd);
    assert!(d.pump_until(10, |a| !a.providers.is_empty()).await, "providers load");
    assert_eq!(d.app.default_provider.as_deref(), Some("fj"));
    let s = d.render(140, 34);
    assert!(s.contains("Ask anything") && s.contains("Relay"), "{s}");

    // first message starts a session in this folder
    d.typed("hello world");
    d.key(KeyCode::Enter, NONE);
    assert!(d.pump_until(30, |a| a.session().task_id.is_some() && a.session().state == "done").await, "first turn ends");
    let first = d.app.selected;
    let task = d.app.session().task_id.clone().unwrap();
    let s = d.render(140, 34);
    assert!(s.contains("echo: hello world"), "{s}");
    assert!(s.contains("> hello world"), "{s}");
    assert!(s.contains("⎇ main") && s.contains("~1"), "git state of the folder: {s}");

    // drag over the answer: highlighted, copied on release
    use crossterm::event::{MouseButton, MouseEventKind};
    let (x, y) = Driver::find(&s, "echo: hello world").unwrap();
    d.mouse(MouseEventKind::Down(MouseButton::Left), x, y);
    d.mouse(MouseEventKind::Drag(MouseButton::Left), x + 10, y);
    d.mouse(MouseEventKind::Up(MouseButton::Left), x + 10, y);
    d.render(140, 34);
    let s = d.render(140, 34);
    assert_eq!(d.app.copied.as_ref().unwrap().last().map(String::as_str), Some("echo: hello"), "{s}");
    assert!(s.contains("copied 11 characters"), "{s}");
    // double-click a word, triple-click a line
    let (x, y) = Driver::find(&s, "echo: hello world").unwrap();
    for _ in 0..2 {
        d.mouse(MouseEventKind::Down(MouseButton::Left), x + 13, y);
        d.mouse(MouseEventKind::Up(MouseButton::Left), x + 13, y);
    }
    d.render(140, 34);
    assert_eq!(d.app.copied.as_ref().unwrap().last().map(String::as_str), Some("world"));
    d.mouse(MouseEventKind::Down(MouseButton::Left), x + 13, y);
    d.render(140, 34);
    assert_eq!(d.app.copied.as_ref().unwrap().last().map(String::as_str), Some("● echo: hello world"), "{:?}", d.app.copied);
    d.key(KeyCode::Esc, NONE);
    assert!(d.app.sel.is_none());
    // a plain click selects nothing
    d.mouse(MouseEventKind::Down(MouseButton::Left), x, y + 2);
    d.mouse(MouseEventKind::Up(MouseButton::Left), x, y + 2);
    assert!(d.app.sel.is_none());

    // scrolled up: the "↓ N more" badge brings the end back
    d.app.session_mut().scroll = 2;
    d.render(140, 12);
    d.click(Hit::End);
    assert_eq!(d.app.session().scroll, 0);

    // the next message continues the same session
    d.typed("ARGS");
    d.key(KeyCode::Enter, NONE);
    assert!(d.pump_until(30, |a| a.session().state == "done" && a.session().items.iter().any(|i| matches!(i, relay::tui::Item::Answer(t) if t.contains("--resume")))).await, "second turn resumes");
    assert_eq!(d.app.session().task_id.as_deref(), Some(task.as_str()), "same task");

    // a second session from the new-session form, in the same folder
    d.key(KeyCode::Char('n'), KeyModifiers::CONTROL);
    assert!(matches!(d.app.overlay, Overlay::New(_)));
    d.key(KeyCode::Enter, NONE);
    assert!(matches!(d.app.overlay, Overlay::None));
    let second = d.app.selected;
    assert_ne!(first, second);
    d.typed("second one");
    d.key(KeyCode::Enter, NONE);
    assert!(d.pump_until(30, |a| a.session().state == "done").await, "second session's turn ends");
    let s = d.render(140, 34);
    assert!(s.contains("echo: second one") && !s.contains("echo: hello world"), "{s}");

    // one click on the first session switches back
    d.click(Hit::Session(first));
    assert_eq!(d.app.selected, first);
    assert!(d.pump_until(10, |a| a.session().loaded).await);
    let s = d.render(140, 34);
    assert!(s.contains("echo: hello world") && !s.contains("echo: second one"), "{s}");
    // alt+↑/↓ too
    d.key(KeyCode::Up, KeyModifiers::ALT);
    assert_ne!(d.app.selected, first);

    // git for the session's folder
    d.click(Hit::Session(first));
    d.typed("/git");
    d.key(KeyCode::Enter, NONE);
    assert!(matches!(d.app.overlay, Overlay::Git(_)), "git opens");
    assert!(d.pump_until(10, |a| matches!(&a.overlay, Overlay::Git(g) if g.detail.is_some())).await);
    d.key(KeyCode::Tab, NONE);
    let s = d.render(140, 34);
    assert!(s.contains("Changes 1") && s.contains("notes.txt"), "{s}");
    d.key(KeyCode::Esc, NONE);
    assert!(matches!(d.app.overlay, Overlay::None));

    // the sessions list also shows a task started elsewhere
    let (_, v) = h.call("run_task", serde_json::json!({"prompt": "from elsewhere", "provider": "fj", "cwd": cwd})).await;
    let other = v["task_id"].as_str().unwrap().to_string();
    assert!(d.pump_until(10, |a| a.sessions.iter().any(|s| s.task_id.as_deref() == Some(other.as_str()))).await, "picked up by the refresh");
    // ...as headless: not in this terminal's list, under [headless]
    let s = d.render(140, 34);
    assert!(!s.contains("from elsewhere") && s.contains("[headless]"), "{s}");
    d.key(KeyCode::Char('t'), KeyModifiers::CONTROL);
    assert_eq!(d.app.list, relay::tui::List::Headless);
    assert!(d.pump_until(10, |a| a.session().caller.is_some()).await, "who started it");
    let s = d.render(140, 34);
    assert!(s.contains("from elsewhere") && s.contains("by test"), "{s}");
    assert!(!s.contains("hello world"), "own sessions stay in the other list: {s}");
}

#[tokio::test(flavor = "multi_thread")]
async fn clear_slash_commands_and_delete() {
    // fs takes slash commands, fj doesn't
    let h = H::start(&[("fj", json_provider("fj", &[], "")), ("fs", json_provider("fs", &[], "[slash]\nmode = \"prompt\"\n"))], "").await;
    let client = Arc::new(relay::client::Client::connect_to(&h.base, &h.key).await.unwrap());
    let cwd = tmpdir("tui-clear").display().to_string();
    let mut d = Driver::new(client, &cwd);
    assert!(d.pump_until(10, |a| a.providers.len() == 2).await, "providers load");
    let done = |a: &relay::tui::App| a.session().state == "done";

    // a session on fs: /clear goes to its CLI, with a divider
    d.app.session_mut().provider = Some("fs".into());
    d.typed("hello");
    d.key(KeyCode::Enter, NONE);
    assert!(d.pump_until(30, done).await);
    let first = d.app.selected;
    d.typed("/clear");
    d.key(KeyCode::Enter, NONE);
    assert!(d.pump_until(30, |a| done(a) && a.session().items.iter().any(|i| matches!(i, relay::tui::Item::Answer(t) if t.contains("/clear")))).await, "the CLI got /clear");
    assert_eq!(d.app.selected, first, "same session");
    let s = d.render(140, 34);
    assert!(s.contains("context cleared"), "{s}");
    // an unknown /command goes to the CLI too
    d.typed("/compact");
    d.key(KeyCode::Enter, NONE);
    assert!(d.pump_until(30, |a| done(a) && a.session().items.iter().any(|i| matches!(i, relay::tui::Item::Answer(t) if t.contains("/compact")))).await, "the CLI got /compact");

    // on fj (no slash commands), /clear opens a fresh session in the same folder
    d.key(KeyCode::Char('n'), KeyModifiers::CONTROL);
    d.key(KeyCode::Enter, NONE);
    d.app.session_mut().provider = Some("fj".into());
    d.typed("hi");
    d.key(KeyCode::Enter, NONE);
    assert!(d.pump_until(30, done).await);
    let fj = d.app.selected;
    d.typed("/clear");
    d.key(KeyCode::Enter, NONE);
    assert_ne!(d.app.selected, fj, "a fresh session");
    assert_eq!(d.app.session().state, "draft");
    assert_eq!(d.app.session().provider.as_deref(), Some("fj"));
    assert_eq!(d.app.session().cwd, cwd);
    d.typed("/compact");
    d.key(KeyCode::Enter, NONE);
    let s = d.render(140, 34);
    assert!(s.contains("unknown command /compact") || s.contains("doesn't take slash commands"), "{s}");

    // ctrl+d on a draft just drops it
    let draft = d.app.selected;
    d.key(KeyCode::Char('d'), KeyModifiers::CONTROL);
    assert!(!d.app.sessions.iter().any(|s| s.uid == draft), "draft gone");

    // a session asks first; esc keeps it
    d.click(Hit::Session(fj));
    assert!(d.pump_until(10, |a| a.session().loaded).await);
    d.key(KeyCode::Char('d'), KeyModifiers::CONTROL);
    let s = d.render(140, 34);
    assert!(s.contains("Erased for every app, for good.") && s.contains("ctrl+d delete"), "{s}");
    d.key(KeyCode::Esc, NONE);
    assert!(d.app.confirm_delete.is_none());
    assert!(d.app.sessions.iter().any(|s| s.uid == fj));
    // ctrl+d twice deletes it in Relay
    let task = d.app.session().task_id.clone().unwrap();
    d.key(KeyCode::Char('d'), KeyModifiers::CONTROL);
    d.key(KeyCode::Char('d'), KeyModifiers::CONTROL);
    assert!(d.pump_until(10, |a| !a.sessions.iter().any(|s| s.uid == fj)).await, "removed from the screen");
    let (ok, _) = h.call("task_status", serde_json::json!({"task_id": task})).await;
    assert!(!ok, "gone from Relay");
    let s = d.render(140, 34);
    assert!(s.contains("deleted \"hi\""), "{s}");

    // a running session is refused
    d.click(Hit::Session(first));
    d.typed("SLEEP:20");
    d.key(KeyCode::Enter, NONE);
    assert!(d.pump_until(10, |a| a.session().state == "running").await);
    d.key(KeyCode::Char('d'), KeyModifiers::CONTROL);
    assert!(d.app.confirm_delete.is_none());
    let s = d.render(140, 34);
    assert!(s.contains("stop it first"), "{s}");
    let t = d.app.session().task_id.clone().unwrap();
    h.call("cancel", serde_json::json!({"task_id": t})).await;
}
