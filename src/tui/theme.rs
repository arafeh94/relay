//! The one palette of the terminal screen (from the FigCraft design
//! Designs\relay-cli\Relay CLI.figcraft). Backgrounds stay the terminal's own.

use ratatui::style::{Color, Modifier, Style};

pub const TEXT: Color = Color::Rgb(0xE6, 0xE8, 0xEE);
pub const MUTED: Color = Color::Rgb(0x8B, 0x93, 0xA3);
pub const DIM: Color = Color::Rgb(0x5C, 0x63, 0x70);
pub const BORDER: Color = Color::Rgb(0x3A, 0x3F, 0x4B);
pub const SURFACE: Color = Color::Rgb(0x1F, 0x23, 0x2B);
pub const CODE_BG: Color = Color::Rgb(0x1A, 0x1D, 0x23);
pub const ACCENT: Color = Color::Rgb(0x5E, 0xB3, 0xF0);
pub const OK: Color = Color::Rgb(0x6C, 0xC5, 0x8A);
pub const ERR: Color = Color::Rgb(0xEF, 0x6B, 0x6B);
pub const WARN: Color = Color::Rgb(0xE3, 0xB5, 0x5B);
pub const KEYWORD: Color = Color::Rgb(0xC7, 0x92, 0xEA);

pub const GIT: &str = "⎇";

pub fn fg(c: Color) -> Style {
    Style::default().fg(c)
}

pub fn bold(c: Color) -> Style {
    Style::default().fg(c).add_modifier(Modifier::BOLD)
}

/// Icon and colour of a task state.
pub fn state_icon(state: &str) -> (&'static str, Color) {
    match state {
        "running" | "queued" => ("●", WARN),
        "needs_input" => ("?", ACCENT),
        "done" => ("✓", OK),
        "failed" => ("✗", ERR),
        "cancelled" => ("–", DIM),
        "draft" => ("+", ACCENT),
        _ => (" ", DIM),
    }
}
