//! Mouse selection, as in Claude Code: drag over any text (double-click a
//! word, triple-click a line) and it is copied when you let go. A selection
//! stays inside the panel it started in (the open chat, or one beside it).

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;

/// Selection background.
pub const SELECT: Color = Color::Rgb(0x2A, 0x5C, 0x48);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Chars,
    Word,
    Line,
}

#[derive(Clone, Copy, Debug)]
pub struct Selection {
    /// The panel it started in; the ends stay inside it.
    pub area: Rect,
    pub a: (u16, u16),
    pub b: (u16, u16),
    pub kind: Kind,
    pub dragging: bool,
    pub moved: bool,
    /// Copy at the next draw (the text is read from the drawn screen).
    pub copy: bool,
}

impl Selection {
    pub fn start(area: Rect, x: u16, y: u16, kind: Kind) -> Selection {
        let p = clamp(area, x, y);
        Selection { area, a: p, b: p, kind, dragging: kind == Kind::Chars, moved: false, copy: kind != Kind::Chars }
    }

    pub fn drag_to(&mut self, x: u16, y: u16) {
        let p = clamp(self.area, x, y);
        if p != self.b {
            self.b = p;
            self.moved = true;
        }
    }

    /// Start and end in reading order.
    pub fn ordered(&self) -> ((u16, u16), (u16, u16)) {
        let (a, b) = (self.a, self.b);
        if (a.1, a.0) <= (b.1, b.0) { (a, b) } else { (b, a) }
    }

    pub fn contains(&self, x: u16, y: u16) -> bool {
        let ((sx, sy), (ex, ey)) = self.ordered();
        let r = self.area;
        if x < r.x || x >= r.x + r.width || y < sy || y > ey {
            return false;
        }
        (y > sy || x >= sx) && (y < ey || x <= ex)
    }

    /// Turn a word or line pick into the cells it covers, using the screen.
    pub fn resolve(&mut self, buf: &Buffer) {
        let r = self.area;
        let (x, y) = self.a;
        let blank = |x: u16| buf.cell((x, y)).is_none_or(|c| c.symbol().trim().is_empty());
        match self.kind {
            Kind::Chars => return,
            Kind::Word => {
                if blank(x) {
                    self.b = self.a;
                } else {
                    let (mut s, mut e) = (x, x);
                    while s > r.x && !blank(s - 1) {
                        s -= 1;
                    }
                    while e + 1 < r.x + r.width && !blank(e + 1) {
                        e += 1;
                    }
                    self.a = (s, y);
                    self.b = (e, y);
                }
            }
            Kind::Line => {
                let cells: Vec<u16> = (r.x..r.x + r.width).filter(|&x| !blank(x)).collect();
                match (cells.first(), cells.last()) {
                    (Some(&s), Some(&e)) => {
                        self.a = (s, y);
                        self.b = (e, y);
                    }
                    _ => self.b = self.a,
                }
            }
        }
        self.kind = Kind::Chars;
        self.moved = self.a != self.b || !blank(self.a.0);
    }

    /// The selected text as shown, one line per row, trailing spaces cut.
    pub fn text(&self, buf: &Buffer) -> String {
        let ((sx, sy), (ex, ey)) = self.ordered();
        let r = self.area;
        let mut lines = Vec::new();
        for y in sy..=ey {
            let x0 = if y == sy { sx } else { r.x };
            let x1 = if y == ey { ex } else { r.x + r.width.saturating_sub(1) };
            let mut line = String::new();
            for x in x0..=x1 {
                if let Some(c) = buf.cell((x, y)) {
                    line.push_str(c.symbol());
                }
            }
            lines.push(line.trim_end().to_string());
        }
        lines.join("\n").trim_end_matches('\n').to_string()
    }

    pub fn highlight(&self, buf: &mut Buffer) {
        let ((_, sy), (_, ey)) = self.ordered();
        let r = self.area;
        for y in sy..=ey {
            for x in r.x..r.x + r.width {
                if self.contains(x, y) {
                    if let Some(c) = buf.cell_mut((x, y)) {
                        c.set_bg(SELECT);
                    }
                }
            }
        }
    }
}

fn clamp(r: Rect, x: u16, y: u16) -> (u16, u16) {
    let x = x.clamp(r.x, (r.x + r.width).saturating_sub(1).max(r.x));
    let y = y.clamp(r.y, (r.y + r.height).saturating_sub(1).max(r.y));
    (x, y)
}

/// Put text on the Windows clipboard.
#[cfg(windows)]
pub fn copy(text: &str) -> bool {
    use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
    use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
    const CF_UNICODETEXT: u32 = 13;
    let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    unsafe {
        if OpenClipboard(None).is_err() {
            return false;
        }
        let ok = (|| -> Option<()> {
            EmptyClipboard().ok()?;
            let h: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2).ok()?;
            let p = GlobalLock(h) as *mut u16;
            if p.is_null() {
                let _ = GlobalFree(Some(h));
                return None;
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), p, wide.len());
            let _ = GlobalUnlock(h);
            if SetClipboardData(CF_UNICODETEXT, Some(HANDLE(h.0))).is_err() {
                let _ = GlobalFree(Some(h));
                return None;
            }
            Some(())
        })()
        .is_some();
        let _ = CloseClipboard();
        ok
    }
}

#[cfg(not(windows))]
pub fn copy(_text: &str) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Style;

    /// Writes the real clipboard: run by hand (`cargo test -- --ignored clipboard`).
    #[test]
    #[ignore]
    fn clipboard_takes_unicode() {
        assert!(copy("relay copy ✓ ⎇ main\nsecond line"));
    }

    fn screen() -> Buffer {
        let mut b = Buffer::empty(Rect::new(0, 0, 30, 4));
        b.set_string(0, 0, "sidebar", Style::default());
        b.set_string(10, 0, "hello brave world", Style::default());
        b.set_string(10, 1, "  second line  ", Style::default());
        b.set_string(10, 2, "third", Style::default());
        b
    }

    #[test]
    fn drag_keeps_to_its_panel() {
        let main = Rect::new(10, 0, 20, 4);
        let mut s = Selection::start(main, 16, 0, Kind::Chars);
        s.drag_to(4, 2); // left into the sidebar: clamped to the panel
        assert_eq!(s.text(&screen()), "brave world\n  second line\nt");
        let mut s = Selection::start(main, 16, 0, Kind::Chars);
        s.drag_to(14, 2);
        assert_eq!(s.text(&screen()), "brave world\n  second line\nthird");
        // backwards gives the same text
        let mut s2 = Selection::start(main, 14, 2, Kind::Chars);
        s2.drag_to(16, 0);
        assert_eq!(s2.text(&screen()), s.text(&screen()));
        assert!(s.contains(29, 1) && !s.contains(5, 1) && !s.contains(15, 0));
    }

    #[test]
    fn word_and_line() {
        let main = Rect::new(10, 0, 20, 4);
        let mut w = Selection::start(main, 18, 0, Kind::Word);
        w.resolve(&screen());
        assert_eq!(w.text(&screen()), "brave");
        assert!(w.copy && w.moved);
        let mut l = Selection::start(main, 11, 1, Kind::Line);
        l.resolve(&screen());
        assert_eq!(l.text(&screen()), "second line");
        let mut e = Selection::start(main, 12, 3, Kind::Word);
        e.resolve(&screen());
        assert!(!e.moved, "a blank cell selects nothing");
    }
}
