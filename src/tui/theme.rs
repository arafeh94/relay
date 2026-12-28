//! The one palette of the terminal screen (from the FigCraft design
//! Designs\relay-cli\Relay CLI.figcraft, page "Side by side · all states").

use ratatui::style::{Color, Modifier, Style};

const fn rgb(c: u32) -> Color {
    Color::Rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

pub const BG: Color = rgb(0x0F1714);
pub const TEXT: Color = rgb(0xEAF4EE);
pub const SOFT: Color = rgb(0xB9CBC1);
pub const MUTED: Color = rgb(0x7F968A);
pub const BORDER: Color = rgb(0x2E4138);
pub const SURFACE: Color = rgb(0x1B2822);
pub const CODE_BG: Color = rgb(0x0A100E);
pub const ACCENT: Color = rgb(0x5FD6A2);
/// Text on the accent, on red and on yellow.
pub const ON_ACCENT: Color = rgb(0x0A100E);
pub const OK: Color = rgb(0x7BC98F);
pub const ERR: Color = rgb(0xF07A72);
pub const WARN: Color = rgb(0xF0C36A);
/// Behind the lines a diff adds and takes out.
pub const ADDED: Color = rgb(0x1D2F24);
pub const REMOVED: Color = rgb(0x31221F);
/// The end of the logo's fade, which starts at the accent.
pub const LOGO_END: (u8, u8, u8) = (0xC9, 0xEE, 0x8B);
pub const LOGO_START: (u8, u8, u8) = (0x5F, 0xD6, 0xA2);

pub fn fg(c: Color) -> Style {
    Style::default().fg(c)
}

pub fn bold(c: Color) -> Style {
    Style::default().fg(c).add_modifier(Modifier::BOLD)
}

/// Icon, colour and word of a task state.
pub fn state_look(state: &str) -> (&'static str, Color, &'static str) {
    match state {
        "queued" => ("●", WARN, "Waiting"),
        "running" => ("●", WARN, "Working"),
        "needs_input" => ("?", ACCENT, "Needs you"),
        "done" => ("✓", OK, "Done"),
        "failed" => ("!", ERR, "Failed"),
        "cancelled" => ("–", MUTED, "Stopped"),
        _ => ("+", ACCENT, "New"),
    }
}
