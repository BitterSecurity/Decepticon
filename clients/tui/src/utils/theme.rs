//! Icons, glyphs and the neutral color ramp shared with the launcher.

use ratatui::style::Color;

pub const GLYPH_DOT: &str = "\u{25CF}";
pub const GLYPH_HOOK: &str = "\u{23BF}";
pub const GLYPH_SEP: &str = " \u{00B7} ";
pub const GLYPH_ELLIPSIS: &str = "\u{2026}";

pub const TREE_BRANCH: &str = "\u{251C}\u{2500}";
pub const TREE_LAST: &str = "\u{2514}\u{2500}";
pub const TREE_PIPE: &str = "\u{2502}";
pub const TREE_BLANK: &str = " ";

const fn gray(level: u8) -> Color {
    Color::Rgb(level, level, level)
}

pub const GROUND: Color = gray(0x10);
pub const SURFACE: Color = gray(0x1c);
pub const RAISED: Color = gray(0x2a);
pub const BORDER: Color = gray(0x66);
pub const MUTED: Color = gray(0xa0);
pub const TEXT: Color = gray(0xd4);
pub const FOCUS: Color = gray(0xee);
pub const SUCCESS: Color = gray(0xc4);
pub const WARNING: Color = gray(0xde);
pub const ERROR: Color = gray(0xf4);
pub const INFO: Color = gray(0xb8);

/// Objective status icon and color.
pub fn status_icon(status: &str) -> Option<(&'static str, Color)> {
    Some(match status {
        "completed" => ("\u{2713}", SUCCESS),
        "in-progress" => ("\u{25FC}", WARNING),
        "blocked" => ("\u{2717}", ERROR),
        "pending" => ("\u{25FB}", MUTED),
        _ => return None,
    })
}

/// Todo status icon and color.
pub fn todo_icon(status: &str) -> Option<(&'static str, Color)> {
    Some(match status {
        "completed" => ("\u{2713}", SUCCESS),
        "in_progress" => ("\u{2610}", TEXT),
        "pending" => ("\u{2610}", MUTED),
        _ => return None,
    })
}

pub fn agent_color(name: &str) -> Option<Color> {
    Some(match name {
        "decepticon" => TEXT,
        "recon" => INFO,
        "exploit" => ERROR,
        "postexploit" => MUTED,
        "soundwave" => WARNING,
        _ => return None,
    })
}
