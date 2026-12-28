//! The window of RelaySetup.exe: install, update and remove. As drawn in Designs/relay-installer. The buttons are Windows' own,
//! painted here, so the keyboard and screen readers work; the words are also the text of a control, for screen readers.

use crate::{Setup, VERSION, win};
use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, Result, w};
use windows_numerics::Vector2;

const W: f32 = 520.0;
const H: f32 = 356.0;
const FOOT: f32 = H - 64.0;
/// A box in the middle: 28 from each side.
const X: f32 = 28.0;
const NEWS: u32 = WM_APP + 1;
/// Up to this step nothing on the PC is changed, so it can still be cancelled.
pub const CHANGES: u32 = 45;
const UNPACKED: u32 = 25;

const MAIN: usize = 1;
const CANCEL: usize = 2; // Esc sends this one
const LEFT: usize = 3;
const START: usize = 4;
const WORDS: usize = 5;

/// The AI tools of the last screen: the provider, its name.
const AIS: [(&str, &str); 4] = [("claude", "Claude"), ("codex", "Codex"), ("antigravity", "Antigravity"), ("opencode", "OpenCode")];

#[derive(Clone, PartialEq)]
enum Screen {
    Start,
    Working { step: u32 },
    /// `found`: the providers whose program is here; None when Relay didn't say.
    Done { later: bool, found: Option<Vec<String>> },
    Failed { step: u32, why: String, removing: bool },
    Remove { busy: usize },
    Removing,
    Removed,
}

enum News {
    Step(u32),
    End(std::result::Result<(bool, Option<Vec<String>>), String>),
}

#[derive(Clone, Copy, PartialEq)]
enum Mark {
    None,
    Yes,
    Now,
    Waits,
    No,
}

struct Colors {
    back: u32,
    bar: u32,
    card: u32,
    line: u32,
    button: u32,
    text: u32,
    muted: u32,
    accent: u32,
    now: u32,
    ok: u32,
    bad: u32,
    bad_back: u32,
    track: u32,
}

const DARK: Colors = Colors { back: 0x171C24, bar: 0x11151B, card: 0x1F2630, line: 0x303A47, button: 0x283140, text: 0xEDF1F5, muted: 0xA4AFBD, accent: 0x25717F, now: 0x6CC5D4, ok: 0x4CC38A, bad: 0xF08A7E, bad_back: 0x3A2427, track: 0x2A3340 };
const LIGHT: Colors = Colors { back: 0xF7F9FA, bar: 0xECF0F3, card: 0xFFFFFF, line: 0xD8DFE5, button: 0xFFFFFF, text: 0x17212B, muted: 0x566270, accent: 0x25717F, now: 0x1F6572, ok: 0x1E8A57, bad: 0xB3362B, bad_back: 0xFBE9E7, track: 0xDDE4E9 };

struct Window {
    hwnd: Cell<HWND>,
    screen: RefCell<Screen>,
    /// Shown, and where it goes: it creeps on, so that a long step doesn't look stuck.
    done: Cell<f32>,
    colors: Cell<&'static Colors>,
    dpi: Cell<u32>,
    /// What was here before.
    had: Option<(u16, u16, u16)>,
    autostart: Cell<bool>,
    stop: RefCell<Arc<AtomicBool>>,
    code: Cell<i32>,
    /// Cancelled: it closes when the work has stopped.
    closing: Cell<bool>,
    write: IDWriteFactory,
    target: ID2D1DCRenderTarget,
    round: ID2D1StrokeStyle,
}

/// Returns the exit code: 0 done, 1 not installed, 2 not removed.
pub fn open(remove: bool) -> Result<i32> {
    let setup = Setup::new(false);
    let had = win::file_version(&setup.bin.join("relay.exe"));
    let screen = if remove { Screen::Remove { busy: setup.busy(&setup.bin.join("relay.exe")) } } else { Screen::Start };
    unsafe {
        let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let write: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
        let target = d2d.CreateDCRenderTarget(&D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_IGNORE },
            ..Default::default()
        })?;
        let round = d2d.CreateStrokeStyle(&D2D1_STROKE_STYLE_PROPERTIES { startCap: D2D1_CAP_STYLE_ROUND, endCap: D2D1_CAP_STYLE_ROUND, dashCap: D2D1_CAP_STYLE_ROUND, lineJoin: D2D1_LINE_JOIN_ROUND, miterLimit: 1.0, ..Default::default() }, None)?;
        let me: &'static Window = Box::leak(Box::new(Window {
            hwnd: Cell::default(),
            screen: RefCell::new(screen),
            done: Cell::new(0.0),
            colors: Cell::new(colors()),
            dpi: Cell::new(96),
            had,
            autostart: Cell::new(had.is_none() || setup.starts_with_windows()),
            stop: RefCell::default(),
            code: Cell::new(if remove { 2 } else { 1 }),
            closing: Cell::new(false),
            write,
            target,
            round,
        }));
        let instance = HINSTANCE(GetModuleHandleW(None)?.0);
        let class = WNDCLASSW { lpfnWndProc: Some(proc), hInstance: instance, hCursor: LoadCursorW(None, IDC_ARROW)?, hIcon: LoadIconW(Some(instance), windows::core::PCWSTR(1 as _)).unwrap_or_default(), lpszClassName: w!("RelaySetup"), ..Default::default() };
        RegisterClassW(&class);
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
        let hwnd = CreateWindowExW(WS_EX_CONTROLPARENT, class.lpszClassName, w!("Relay Setup"), style, CW_USEDEFAULT, CW_USEDEFAULT, 100, 100, None, None, Some(instance), Some(me as *const Window as _))?;
        let child = |kind: windows::core::PCWSTR, id: usize, style: i32| CreateWindowExW(WINDOW_EX_STYLE(0), kind, w!(""), WS_CHILD | WINDOW_STYLE(style as u32), 0, 0, 0, 0, Some(hwnd), Some(HMENU(id as _)), Some(instance), None);
        // In the order of the Tab key.
        child(w!("STATIC"), WORDS, 0xD /* SS_OWNERDRAW */)?;
        for (id, s) in [(START, BS_AUTOCHECKBOX), (LEFT, BS_PUSHBUTTON), (CANCEL, BS_PUSHBUTTON), (MAIN, BS_DEFPUSHBUTTON)] {
            child(w!("BUTTON"), id, s | WS_TABSTOP.0 as i32)?;
        }
        SendMessageW(me.item(START), BM_SETCHECK, Some(WPARAM(me.autostart.get() as usize)), None);
        // In the middle of the screen it opened on.
        let dpi = GetDpiForWindow(hwnd);
        me.dpi.set(dpi);
        let mut r = RECT { right: me.px(W), bottom: me.px(H), ..Default::default() };
        AdjustWindowRectExForDpi(&mut r, style, false, WS_EX_CONTROLPARENT, dpi)?;
        let mut m = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut m);
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        SetWindowPos(hwnd, None, (m.rcWork.left + m.rcWork.right - w) / 2, (m.rcWork.top + m.rcWork.bottom - h) / 2, w, h, SWP_NOZORDER | SWP_NOACTIVATE)?;
        me.frame();
        me.show();
        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        let _ = SetForegroundWindow(hwnd);
        me.focus();
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if !IsDialogMessageW(hwnd, &msg).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        Ok(me.code.get())
    }
}

fn colors() -> &'static Colors {
    let k = windows_registry::CURRENT_USER.open(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    if k.and_then(|k| k.get_u32("AppsUseLightTheme")).unwrap_or(1) == 0 { &DARK } else { &LIGHT }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_NCCREATE {
            let me = &*((*(lp.0 as *const CREATESTRUCTW)).lpCreateParams as *const Window);
            me.hwnd.set(hwnd);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, me as *const Window as isize);
        }
        let me = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Window;
        if me.is_null() {
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        let me: &'static Window = &*me;
        match msg {
            WM_ERASEBKGND => return LRESULT(1),
            WM_PAINT => {
                let mut p = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut p);
                me.paint(dc, POINT::default(), me.px(W), me.px(H), |t| me.scene(t));
                let _ = EndPaint(hwnd, &p);
                return LRESULT(0);
            }
            WM_DRAWITEM => {
                let d = &*(lp.0 as *const DRAWITEMSTRUCT);
                let mut at = [POINT::default()];
                MapWindowPoints(Some(d.hwndItem), Some(hwnd), &mut at);
                me.paint(d.hDC, at[0], d.rcItem.right, d.rcItem.bottom, |t| me.scene(t));
                return LRESULT(1);
            }
            WM_NOTIFY => {
                let n = &*(lp.0 as *const NMHDR);
                if n.code == NM_CUSTOMDRAW && n.idFrom != WORDS {
                    let d = &*(lp.0 as *const NMCUSTOMDRAW);
                    if d.dwDrawStage == CDDS_PREPAINT {
                        me.paint(d.hdc, POINT::default(), d.rc.right, d.rc.bottom, |t| me.button(t, n.idFrom, d));
                        return LRESULT(CDRF_SKIPDEFAULT as isize);
                    }
                    // Before it, Windows asks about the background; "skip" there would skip all of it.
                    return LRESULT(CDRF_DODEFAULT as isize);
                }
            }
            DM_GETDEFID => return LRESULT((0x534B << 16) | MAIN as isize), // DC_HASDEFID: Enter presses this one
            WM_COMMAND => {
                me.press(wp.0 & 0xFFFF);
                return LRESULT(0);
            }
            WM_CLOSE => {
                match &*me.screen.borrow() {
                    Screen::Working { step } if *step < CHANGES => {
                        me.stop.borrow().store(true, Ordering::Relaxed);
                        me.closing.set(true);
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        return LRESULT(0);
                    }
                    // Half an installation is worse than a few more seconds.
                    Screen::Working { .. } | Screen::Removing => return LRESULT(0),
                    _ => {}
                }
                let _ = DestroyWindow(hwnd);
                return LRESULT(0);
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                return LRESULT(0);
            }
            WM_TIMER => {
                me.creep();
                return LRESULT(0);
            }
            NEWS => {
                let news = *Box::from_raw(lp.0 as *mut News);
                me.news(news);
                return LRESULT(0);
            }
            WM_SETTINGCHANGE | WM_THEMECHANGED => {
                me.colors.set(colors());
                me.frame();
                let _ = RedrawWindow(Some(hwnd), None, None, RDW_INVALIDATE | RDW_ALLCHILDREN);
            }
            WM_DPICHANGED => {
                me.dpi.set((wp.0 & 0xFFFF) as u32);
                let r = &*(lp.0 as *const RECT);
                let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                me.show();
                return LRESULT(0);
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

impl Window {
    fn px(&self, v: f32) -> i32 {
        (v * self.dpi.get() as f32 / 96.0).round() as i32
    }

    fn item(&self, id: usize) -> HWND {
        unsafe { GetDlgItem(Some(self.hwnd.get()), id as i32).unwrap_or_default() }
    }

    /// The title bar in the window's own colours. Windows 10 knows only light and dark.
    fn frame(&self) {
        let c = self.colors.get();
        let set = |what: DWMWINDOWATTRIBUTE, v: u32| unsafe {
            let _ = DwmSetWindowAttribute(self.hwnd.get(), what, &v as *const u32 as _, 4);
        };
        let bgr = |v: u32| (v & 0xFF) << 16 | v & 0xFF00 | v >> 16;
        set(DWMWA_USE_IMMERSIVE_DARK_MODE, std::ptr::eq(c, &DARK) as u32);
        set(DWMWA_CAPTION_COLOR, bgr(c.bar));
        set(DWMWA_TEXT_COLOR, bgr(c.muted));
        set(DWMWA_BORDER_COLOR, bgr(c.line));
    }

    // ---------- what each screen says ----------

    fn name(v: (u16, u16, u16)) -> String {
        format!("{}.{}.{}", v.0, v.1, v.2)
    }

    fn head(&self) -> (String, String) {
        let s = |a: &str, b: &str| (a.to_string(), b.to_string());
        let had = self.had.map(Self::name);
        match &*self.screen.borrow() {
            Screen::Start => match had {
                None => ("Install Relay".into(), format!("Version {VERSION}")),
                Some(v) if v == VERSION => ("Relay is already here".into(), format!("Version {v}")),
                Some(v) if self.newer() => ("Relay is already here".into(), format!("Version {v}, newer than this installer")),
                Some(v) => ("Update Relay".into(), format!("From {v} to {VERSION}")),
            },
            Screen::Working { .. } => (if self.updates() { "Updating Relay" } else { "Installing Relay" }.into(), "This takes less than a minute".into()),
            Screen::Done { later: true, .. } => s("Relay is updated", "It changes over when the work that runs now is done"),
            Screen::Done { .. } => (if self.updates() { "Relay is updated" } else { "Relay is installed" }.into(), if self.autostart.get() { "It runs in the background and starts with Windows" } else { "It runs in the background" }.into()),
            Screen::Failed { removing: true, .. } => s("Relay isn't removed", "This is what stopped it"),
            Screen::Failed { step, .. } => s(if self.updates() { "Relay isn't updated" } else { "Relay isn't installed" }, if *step < CHANGES { "Nothing on this PC was changed" } else { "This is what stopped it" }),
            Screen::Remove { .. } => s("Remove Relay?", "Apps that use it, such as Crew, lose their AI"),
            Screen::Removing => s("Removing Relay", "This takes a few seconds"),
            Screen::Removed => s("Relay is removed", "Your settings, keys and tasks are still on this PC"),
        }
    }

    /// From an older version, so not a repair.
    fn updates(&self) -> bool {
        self.had.is_some_and(|v| Self::name(v) != VERSION) && !self.newer()
    }

    fn newer(&self) -> bool {
        let mut n = VERSION.split(['.', '-']).map(|p| p.parse::<u16>().unwrap_or(0));
        let mut next = || n.next().unwrap_or(0);
        self.had > Some((next(), next(), next()))
    }

    fn text(&self) -> &'static str {
        match (&*self.screen.borrow(), self.had) {
            (Screen::Start, None) => "Relay runs the AI tools on this PC, such as Claude and Codex, for your other apps and for you. It keeps using the sign-ins you have.",
            (Screen::Start, Some(v)) if Self::name(v) == VERSION => "Install it again if something is wrong with it. Your settings, keys and tasks stay.",
            (Screen::Start, Some(_)) if self.newer() => "The newer version stays. Repair only puts back its place in the Start menu.",
            (Screen::Start, Some(_)) => "Your settings, keys and tasks stay. Work that is running is finished first, then the new version takes over.",
            _ => "",
        }
    }

    fn rows(&self) -> Vec<(Mark, String, String)> {
        let row = |m, a: &str, b: &str| (m, a.to_string(), b.to_string());
        match &*self.screen.borrow() {
            Screen::Working { step } => {
                let at = |from: u32, to: u32| if *step >= to { Mark::Yes } else if *step >= from { Mark::Now } else { Mark::Waits };
                let (a, b, c) = (at(0, UNPACKED), at(UNPACKED, 90), at(90, 101));
                vec![row(a, if a == Mark::Yes { "Unpacked" } else { "Unpacking" }, ""), row(b, match b { Mark::Yes => "Installed", Mark::Now => "Installing", _ => "Install" }, ""), row(c, if c == Mark::Now { "Starting Relay" } else { "Start Relay" }, "")]
            }
            Screen::Failed { step, removing: false, .. } => {
                let at = if *step < UNPACKED { 0 } else if *step < 90 { 1 } else { 2 };
                ["Unpack", "Install", "Start Relay"].iter().enumerate().map(|(i, n)| row(if i < at { Mark::Yes } else if i == at { Mark::No } else { Mark::Waits }, if i == 0 && at > 0 { "Unpacked" } else { n }, if i == at { "Stopped" } else { "" })).collect()
            }
            Screen::Done { found: Some(found), .. } => AIS.iter().map(|(id, name)| if found.iter().any(|f| f == id) { row(Mark::Yes, name, "Found") } else { row(Mark::Waits, name, "Not on this PC") }).collect(),
            Screen::Remove { busy } => {
                let mut all = vec![row(Mark::None, "Settings, keys and tasks", "Stay on this PC")];
                if *busy > 0 {
                    all.push(row(Mark::None, "Running now", &if *busy == 1 { "1 task, which stops".into() } else { format!("{busy} tasks, which stop") }));
                }
                all
            }
            _ => vec![],
        }
    }

    /// Main, second and left button.
    fn buttons(&self) -> [&'static str; 3] {
        match &*self.screen.borrow() {
            Screen::Start => match self.had {
                None => ["Install", "Cancel", ""],
                Some(v) if Self::name(v) == VERSION || self.newer() => ["Repair", "Close", ""],
                Some(_) => ["Update", "Cancel", ""],
            },
            Screen::Working { .. } => ["", "Cancel", ""],
            Screen::Done { .. } => ["Open Relay", "Close", ""],
            Screen::Failed { .. } => ["Retry", "Close", "Copy log"],
            Screen::Remove { .. } => ["Remove", "Cancel", ""],
            Screen::Removing => ["", "", ""],
            Screen::Removed => ["Close", "", ""],
        }
    }

    // ---------- what happens ----------

    fn change(&self, s: Screen) {
        self.screen.replace(s);
        self.show();
    }

    /// Puts the controls where this screen needs them.
    fn show(&self) {
        unsafe {
            let place = |id: usize, x: f32, y: f32, w: f32, h: f32, on: bool| {
                let _ = SetWindowPos(self.item(id), None, self.px(x), self.px(y), self.px(w), self.px(h), SWP_NOZORDER | SWP_NOACTIVATE | if on { SWP_SHOWWINDOW } else { SWP_HIDEWINDOW });
            };
            let (a, b) = self.head();
            let mut words = format!("{a}. {b}. {}", self.text());
            for (_, a, b) in self.rows() {
                words += &format!(" {a}{}{b}.", if b.is_empty() { "" } else { ": " });
            }
            if let Screen::Failed { why, .. } = &*self.screen.borrow() {
                words += &format!(" {why}");
            }
            let words = HSTRING::from(words);
            let _ = SetWindowTextW(self.item(WORDS), &words);
            place(WORDS, X, 20.0, W - 2.0 * X, 64.0, true);
            let start = *self.screen.borrow() == Screen::Start && self.had.is_none();
            if start {
                let _ = SetWindowTextW(self.item(START), w!("Start with Windows"));
            }
            place(START, X + 2.0, 166.0, W - 2.0 * X - 4.0, 40.0, start);
            let mut right = W - 20.0;
            let had = windows::Win32::UI::Input::KeyboardAndMouse::GetFocus();
            for (id, label) in [MAIN, CANCEL, LEFT].into_iter().zip(self.buttons()) {
                let label16 = HSTRING::from(label);
                let _ = SetWindowTextW(self.item(id), &label16);
                let w = (self.measure(label, 13.0, true) + 38.0).max(76.0).round();
                let x = if id == LEFT { 20.0 } else { right - w };
                place(id, x, FOOT + 15.0, w, 34.0, !label.is_empty());
                if !label.is_empty() && id != LEFT {
                    right = x - 8.0;
                }
            }
            let can = !matches!(&*self.screen.borrow(), Screen::Working { step } if *step >= CHANGES);
            let _ = EnableWindow(self.item(CANCEL), can);
            if !IsWindowVisible(had).as_bool() || !can {
                self.focus();
            }
            let _ = RedrawWindow(Some(self.hwnd.get()), None, None, RDW_INVALIDATE | RDW_ALLCHILDREN);
        }
    }

    fn focus(&self) {
        let [main, second, _] = self.buttons();
        let _ = unsafe { SetFocus(Some(if !main.is_empty() { self.item(MAIN) } else if !second.is_empty() { self.item(CANCEL) } else { self.hwnd.get() })) };
    }

    fn press(&'static self, id: usize) {
        let screen = self.screen.borrow().clone();
        let shut = || unsafe {
            let _ = PostMessageW(Some(self.hwnd.get()), WM_CLOSE, WPARAM(0), LPARAM(0));
        };
        match (id, screen) {
            (START, _) => self.autostart.set(unsafe { SendMessageW(self.item(START), BM_GETCHECK, None, None) }.0 == 1),
            (MAIN, Screen::Remove { .. } | Screen::Failed { removing: true, .. }) => self.remove(),
            (MAIN, Screen::Start | Screen::Failed { .. }) => self.install(),
            (MAIN, Screen::Done { .. }) => {
                let _ = std::process::Command::new(Setup::new(false).app.join("Relay.exe")).spawn();
                shut();
            }
            (LEFT, Screen::Failed { .. }) => self.copy_log(),
            (MAIN, Screen::Removed) | (CANCEL, _) => shut(),
            _ => {}
        }
    }

    fn work(&'static self, job: impl FnOnce(Setup) -> anyhow::Result<(bool, Option<Vec<String>>)> + Send + 'static) {
        let to = self.hwnd.get().0 as isize;
        let send = move |n: News| unsafe {
            let p = Box::into_raw(Box::new(n));
            if PostMessageW(Some(HWND(to as _)), NEWS, WPARAM(0), LPARAM(p as isize)).is_err() {
                drop(Box::from_raw(p));
            }
        };
        let mut setup = Setup::new(false);
        setup.on_step = Some(Box::new(move |step| send(News::Step(step))));
        setup.stop = self.stop.borrow().clone();
        setup.autostart = self.autostart.get();
        setup.sure = true;
        self.done.set(0.0);
        unsafe { SetTimer(Some(self.hwnd.get()), 1, 33, None) };
        std::thread::spawn(move || {
            let r = job(setup);
            send(News::End(r.map_err(|e| {
                Setup::new(false).log(&format!("stopped: {e:#}"));
                format!("{e:#}")
            })));
        });
    }

    fn install(&'static self) {
        self.stop.replace(Arc::default());
        self.change(Screen::Working { step: 0 });
        self.work(|s| s.install().map(|_| (s.later.get(), s.found())));
    }

    fn remove(&'static self) {
        self.change(Screen::Removing);
        self.work(|s| s.uninstall().map(|_| (false, None)));
    }

    fn news(&self, n: News) {
        let removing = *self.screen.borrow() == Screen::Removing;
        let step = match &*self.screen.borrow() {
            Screen::Working { step } => *step,
            _ => 0,
        };
        match n {
            News::Step(p) => {
                self.done.set(self.done.get().max(p as f32));
                if !removing {
                    self.change(Screen::Working { step: p });
                }
            }
            News::End(r) => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd.get()), 1);
                }
                if self.closing.replace(false) {
                    unsafe {
                        if r.is_err() {
                            let _ = DestroyWindow(self.hwnd.get());
                            return;
                        }
                        // Cancel came too late: it is installed, so say so.
                        let _ = ShowWindow(self.hwnd.get(), SW_SHOWNORMAL);
                    }
                }
                self.code.set(r.is_err() as i32);
                self.change(match r {
                    Ok(_) if removing => Screen::Removed,
                    Ok((later, found)) => Screen::Done { later, found },
                    Err(why) => Screen::Failed { step, removing, why: why.replace(" Nothing was changed.", "").replace(". Nothing was changed", "") },
                });
                self.focus();
            }
        }
    }

    fn creep(&self) {
        let end = match &*self.screen.borrow() {
            Screen::Working { step } => match *step {
                0..UNPACKED => 24.0,
                UNPACKED..CHANGES => 44.0,
                CHANGES..80 => 79.0,
                80..90 => 89.0,
                _ => 99.0,
            },
            Screen::Removing => 95.0,
            _ => return,
        };
        let was = self.done.get();
        self.done.set(was + (end - was).max(0.0) * 0.012);
        if was.round() != self.done.get().round() {
            let r = RECT { left: self.px(X), top: self.px(94.0), right: self.px(W - X), bottom: self.px(136.0) };
            unsafe {
                let _ = InvalidateRect(Some(self.hwnd.get()), Some(&r), false);
            }
        }
    }

    fn copy_log(&self) {
        use windows::Win32::System::DataExchange::*;
        use windows::Win32::System::Memory::*;
        let all = std::fs::read_to_string(Setup::new(false).root.join("logs").join("setup.log")).unwrap_or_default();
        let lines: Vec<&str> = all.lines().collect();
        let text: Vec<u16> = lines[lines.len().saturating_sub(200)..].join("\r\n").encode_utf16().chain([0]).collect();
        unsafe {
            if OpenClipboard(Some(self.hwnd.get())).is_err() {
                return;
            }
            let _ = EmptyClipboard();
            if let Ok(m) = GlobalAlloc(GMEM_MOVEABLE, text.len() * 2) {
                let to = GlobalLock(m) as *mut u16;
                if !to.is_null() {
                    std::ptr::copy_nonoverlapping(text.as_ptr(), to, text.len());
                    let _ = GlobalUnlock(m);
                    let _ = SetClipboardData(13 /* CF_UNICODETEXT */, Some(HANDLE(m.0)));
                }
            }
            let _ = CloseClipboard();
        }
    }

    // ---------- painting ----------

    /// Draws into memory first, so nothing flickers. `from` is where this control starts in the window.
    fn paint(&self, dc: HDC, from: POINT, w: i32, h: i32, draw: impl Fn(&Self) -> Result<()>) {
        unsafe {
            let (all_w, all_h) = if from.x == 0 && from.y == 0 { (w, h) } else { (self.px(W), self.px(H)) };
            let mem = CreateCompatibleDC(Some(dc));
            let bits = CreateCompatibleBitmap(dc, all_w.max(1), all_h.max(1));
            let old = SelectObject(mem, bits.into());
            let r = RECT { right: all_w, bottom: all_h, ..Default::default() };
            if self.target.BindDC(mem, &r).is_ok() {
                self.target.SetDpi(self.dpi.get() as f32, self.dpi.get() as f32);
                self.target.BeginDraw();
                let _ = draw(self);
                let _ = self.target.EndDraw(None, None);
            }
            // Only the window itself has the icon, not its buttons.
            if all_w == self.px(W) {
                let size = self.px(46.0);
                if let Ok(i) = LoadImageW(GetModuleHandleW(None).ok().map(|m| HINSTANCE(m.0)), windows::core::PCWSTR(1 as _), IMAGE_ICON, size, size, LR_DEFAULTCOLOR) {
                    let i = HICON(i.0);
                    let _ = DrawIconEx(mem, self.px(X), self.px(28.0), i, size, size, 0, None, DI_NORMAL);
                    let _ = DestroyIcon(i);
                }
            }
            let _ = BitBlt(dc, 0, 0, w, h, Some(mem), from.x, from.y, SRCCOPY);
            SelectObject(mem, old);
            let _ = DeleteObject(bits.into());
            let _ = DeleteDC(mem);
        }
    }

    fn brush(&self, c: u32) -> Result<ID2D1SolidColorBrush> {
        let f = |s: u32| (c >> s & 0xFF) as f32 / 255.0;
        unsafe { self.target.CreateSolidColorBrush(&D2D1_COLOR_F { r: f(16), g: f(8), b: f(0), a: 1.0 }, None) }
    }

    fn layout(&self, t: &str, size: f32, strong: bool, w: f32, h: f32) -> Result<IDWriteTextLayout> {
        unsafe {
            let f = self.write.CreateTextFormat(w!("Segoe UI"), None, if strong { DWRITE_FONT_WEIGHT_SEMI_BOLD } else { DWRITE_FONT_WEIGHT_NORMAL }, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!("en-us"))?;
            let t: Vec<u16> = t.encode_utf16().collect();
            self.write.CreateTextLayout(&t, &f, w, h)
        }
    }

    fn measure(&self, t: &str, size: f32, strong: bool) -> f32 {
        let mut m = DWRITE_TEXT_METRICS::default();
        match self.layout(t, size, strong, 1000.0, 100.0) {
            Ok(l) if unsafe { l.GetMetrics(&mut m) }.is_ok() => m.width,
            _ => 60.0,
        }
    }

    /// One line, in the middle of `h`. `end`: against the right side.
    fn line(&self, t: &str, (x, y, w, h): (f32, f32, f32, f32), size: f32, strong: bool, c: u32, align: DWRITE_TEXT_ALIGNMENT) -> Result<()> {
        unsafe {
            let l = self.layout(t, size, strong, w, h)?;
            l.SetTextAlignment(align)?;
            l.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            l.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            self.target.DrawTextLayout(Vector2 { X: x, Y: y }, &l, &self.brush(c)?, D2D1_DRAW_TEXT_OPTIONS_CLIP);
        }
        Ok(())
    }

    fn fill(&self, x: f32, y: f32, w: f32, h: f32, r: f32, c: u32, edge: Option<u32>) -> Result<()> {
        unsafe {
            let at = |d: f32| D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: x + d, top: y + d, right: x + w - d, bottom: y + h - d }, radiusX: r, radiusY: r };
            self.target.FillRoundedRectangle(&at(0.0), &self.brush(c)?);
            if let Some(e) = edge {
                self.target.DrawRoundedRectangle(&at(0.5), &self.brush(e)?, 1.0, None);
            }
        }
        Ok(())
    }

    fn stroke(&self, points: &[(f32, f32)], c: u32, w: f32) -> Result<()> {
        let b = self.brush(c)?;
        for p in points.windows(2) {
            unsafe { self.target.DrawLine(Vector2 { X: p[0].0, Y: p[0].1 }, Vector2 { X: p[1].0, Y: p[1].1 }, &b, w, &self.round) };
        }
        Ok(())
    }

    fn scene(&self, _: &Self) -> Result<()> {
        let c = self.colors.get();
        let wide = W - 2.0 * X;
        self.fill(0.0, 0.0, W, H, 0.0, c.back, None)?;
        self.fill(0.0, FOOT, W, H - FOOT, 0.0, c.bar, None)?;
        let (head, sub) = self.head();
        self.line(&head, (88.0, 24.0, wide - 60.0, 28.0), 20.0, true, c.text, DWRITE_TEXT_ALIGNMENT_LEADING)?;
        self.line(&sub, (88.0, 54.0, wide - 60.0, 20.0), 13.0, false, c.muted, DWRITE_TEXT_ALIGNMENT_LEADING)?;
        let text = self.text();
        if !text.is_empty() {
            let l = self.layout(text, 13.5, false, wide, 70.0)?;
            unsafe {
                l.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, 20.0, 15.5)?;
                self.target.DrawTextLayout(Vector2 { X, Y: 98.0 }, &l, &self.brush(c.text)?, D2D1_DRAW_TEXT_OPTIONS_NONE);
            }
        }
        let screen = self.screen.borrow().clone();
        if screen == Screen::Start && self.had.is_none() {
            // The check box itself is a control: see `button`.
            self.fill(X, 164.0, wide, 86.0, 8.0, c.card, Some(c.line))?;
            self.fill(X + 1.0, 207.0, wide - 2.0, 1.0, 0.0, c.line, None)?;
            self.line("Space it needs", (X + 16.0, 208.0, 200.0, 41.0), 13.5, false, c.text, DWRITE_TEXT_ALIGNMENT_LEADING)?;
            self.line("52 MB", (W - X - 116.0, 208.0, 100.0, 41.0), 12.5, false, c.muted, DWRITE_TEXT_ALIGNMENT_TRAILING)?;
        }
        let mut y = 98.0;
        if matches!(screen, Screen::Working { .. } | Screen::Removing) {
            let part = (self.done.get() / 100.0).clamp(0.0, 1.0);
            self.fill(X, y, wide, 6.0, 3.0, c.track, None)?;
            self.fill(X, y, (wide * part).max(6.0), 6.0, 3.0, c.now, None)?;
            self.line(&format!("{}%", self.done.get().round()), (X, y + 14.0, 100.0, 20.0), 12.5, false, c.muted, DWRITE_TEXT_ALIGNMENT_LEADING)?;
            y = 144.0;
        }
        let rows = self.rows();
        if !rows.is_empty() {
            self.fill(X, y, wide, 42.0 * rows.len() as f32, 8.0, c.card, Some(c.line))?;
        }
        for (i, (mark, a, b)) in rows.iter().enumerate() {
            if i > 0 {
                self.fill(X + 1.0, y, wide - 2.0, 1.0, 0.0, c.line, None)?;
            }
            let (mx, my) = (X + 16.0, y + 15.0);
            let ring = |color, w: f32| -> Result<()> {
                let r = 5.0 - w / 2.0 + 0.5;
                unsafe { self.target.DrawEllipse(&D2D1_ELLIPSE { point: Vector2 { X: mx + 6.0, Y: my + 6.0 }, radiusX: r, radiusY: r }, &self.brush(color)?, w, None) };
                Ok(())
            };
            match mark {
                Mark::Yes => self.stroke(&[(mx + 1.0, my + 6.0), (mx + 4.5, my + 9.5), (mx + 11.0, my + 2.0)], c.ok, 2.0)?,
                Mark::No => {
                    self.stroke(&[(mx + 2.0, my + 2.0), (mx + 10.0, my + 10.0)], c.bad, 2.0)?;
                    self.stroke(&[(mx + 10.0, my + 2.0), (mx + 2.0, my + 10.0)], c.bad, 2.0)?;
                }
                Mark::Now => ring(c.now, 2.0)?,
                Mark::Waits => ring(c.muted, 1.25)?,
                Mark::None => {}
            }
            let left = if *mark == Mark::None { X + 16.0 } else { X + 40.0 };
            self.line(a, (left, y, 230.0, 42.0), 13.5, false, if *mark == Mark::Waits { c.muted } else { c.text }, DWRITE_TEXT_ALIGNMENT_LEADING)?;
            self.line(b, (W - X - 216.0, y, 200.0, 42.0), 12.5, false, if *mark == Mark::No { c.bad } else { c.muted }, DWRITE_TEXT_ALIGNMENT_TRAILING)?;
            y += 42.0;
        }
        if let Screen::Failed { why, .. } = &screen {
            let l = self.layout(why, 12.5, false, wide - 32.0, 36.0)?;
            let mut m = DWRITE_TEXT_METRICS::default();
            unsafe {
                l.GetMetrics(&mut m)?;
                let sign = self.write.CreateEllipsisTrimmingSign(&l)?;
                l.SetTrimming(&DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_WORD, ..Default::default() }, &sign)?;
            }
            let h = m.height.min(36.0) + 18.0;
            self.fill(X, y + 8.0, wide, h, 8.0, c.bad_back, None)?;
            unsafe { self.target.DrawTextLayout(Vector2 { X: X + 16.0, Y: y + 17.0 }, &l, &self.brush(c.bad)?, D2D1_DRAW_TEXT_OPTIONS_CLIP) };
        }
        Ok(())
    }

    fn button(&self, _: &Self, id: usize, d: &NMCUSTOMDRAW) -> Result<()> {
        let c = self.colors.get();
        let has = |s: NMCUSTOMDRAW_DRAW_STATE_FLAGS| d.uItemState.0 & s.0 != 0;
        let scale = 96.0 / self.dpi.get() as f32;
        let (w, h) = (d.rc.right as f32 * scale, d.rc.bottom as f32 * scale);
        let ring = has(CDIS_FOCUS) && d.uItemState.0 & 0x200 /* CDIS_SHOWKEYBOARDCUES */ != 0;
        let mix = |a: u32, b: u32, part: f32| [16, 8, 0].iter().fold(0, |all, s| all | (((a >> s & 0xFF) as f32 * (1.0 - part) + (b >> s & 0xFF) as f32 * part) as u32) << s);
        if id == START {
            let on = self.autostart.get();
            self.fill(0.0, 0.0, w, h, 0.0, c.card, None)?;
            self.fill(14.0, 11.0, 18.0, 18.0, 4.0, if on { c.accent } else { c.card }, Some(if on { c.accent } else { c.muted }))?;
            if on {
                self.stroke(&[(18.5, 20.5), (22.0, 24.0), (28.0, 16.5)], 0xFFFFFF, 2.0)?;
            }
            self.line("Start with Windows", (42.0, 0.0, w - 50.0, h), 13.5, false, c.text, DWRITE_TEXT_ALIGNMENT_LEADING)?;
            if ring {
                self.edge(2.0, 2.0, w - 4.0, h - 4.0, c.now)?;
            }
            return Ok(());
        }
        self.fill(0.0, 0.0, w, h, 0.0, c.bar, None)?;
        let main = id == MAIN;
        let mut face = if main { c.accent } else { c.button };
        if has(CDIS_SELECTED) {
            face = mix(face, 0x000000, 0.14);
        } else if has(CDIS_HOT) {
            face = mix(face, if main { 0x000000 } else { c.text }, 0.07);
        }
        let off = has(CDIS_DISABLED);
        self.fill(0.0, 0.0, w, h, 6.0, face, if main { None } else { Some(c.line) })?;
        let mut label = [0u16; 40];
        let n = unsafe { GetWindowTextW(self.item(id), &mut label) } as usize;
        self.line(&String::from_utf16_lossy(&label[..n]), (0.0, 0.0, w, h - 1.0), 13.0, main, if main { 0xFFFFFF } else if off { mix(c.button, c.text, 0.4) } else { c.text }, DWRITE_TEXT_ALIGNMENT_CENTER)?;
        if ring {
            self.edge(2.5, 2.5, w - 5.0, h - 5.0, if main { 0xFFFFFF } else { c.now })?;
        }
        Ok(())
    }

    fn edge(&self, x: f32, y: f32, w: f32, h: f32, c: u32) -> Result<()> {
        unsafe { self.target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h }, radiusX: 4.0, radiusY: 4.0 }, &self.brush(c)?, 1.5, None) };
        Ok(())
    }
}
