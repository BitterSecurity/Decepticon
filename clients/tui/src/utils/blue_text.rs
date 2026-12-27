//! Bounded display text for untrusted Blue observations.

use super::terminal_text::strip_vt_control;
use crate::js;

/// Strip controls and bidirectional overrides, and bound to `max` UTF-16 units.
pub fn blue_display_text(value: &str, max: usize) -> String {
    let bounded = strip_vt_control(&js::slice(value, 0, max + 1));
    let spaced: String = bounded
        .chars()
        .map(|ch| {
            if ch.is_control() || is_bidi_control(ch) {
                ' '
            } else {
                ch
            }
        })
        .collect();
    let text = js::trim(&spaced);
    if js::len(value) > max {
        format!("{}…", js::slice(text, 0, max))
    } else {
        text.into()
    }
}

fn is_bidi_control(ch: char) -> bool {
    matches!(ch, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neutralizes_and_bounds_untrusted_text() {
        assert_eq!(blue_display_text("\u{1b}[31ma\u{202e}b\n", 10), "a b");
        assert_eq!(blue_display_text("abcdef", 3), "abc…");
        assert_eq!(blue_display_text("", 3), "");
    }
}
