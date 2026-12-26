//! Removal of terminal control sequences from untrusted text.

use std::sync::LazyLock;

use regex::Regex;

/// Node 22's `util.stripVTControlCharacters` pattern.
static CONTROL: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(concat!(
        r"[\x1B\u009B][\[\]()#;?]*",
        r"(?:(?:(?:(?:;[-a-zA-Z0-9/\#&.:=?%@~_]+)*",
        r"|[a-zA-Z0-9]+(?:;[-a-zA-Z0-9/\#&.:=?%@~_]*)*)?",
        r"(?:\x07|\x1B\x5C|\u009C))",
        r"|(?:(?:[0-9]{1,4}(?:;[0-9]{0,4})*)?",
        r"[0-9A-PR-TZcf-nq-uy=><~]))",
    ))
    .ok()
});

static MOUSE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"\x1B\[<[0-9]+;[0-9]+;[0-9]+[Mm]").ok());

/// `util.stripVTControlCharacters(value)`.
pub fn strip_vt_control(value: &str) -> String {
    replace(&CONTROL, value)
}

/// Remove complete mouse reports before the ordinary controls, which only
/// partially match their private prefix.
pub fn terminal_text(value: &str) -> String {
    strip_vt_control(&replace(&MOUSE, value))
}

fn replace(pattern: &LazyLock<Option<Regex>>, value: &str) -> String {
    match &**pattern {
        Some(pattern) => pattern.replace_all(value, "").into_owned(),
        // Unreachable for a constant pattern; dropping ESC still fails safe.
        None => value.replace(['\u{1b}', '\u{9b}'], ""),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Recorded from Node 22 `util.stripVTControlCharacters`.
    #[test]
    fn strips_like_node() {
        for (input, output) in [
            ("\u{1b}[31mred\u{1b}[0m", "red"),
            ("\u{1b}]8;;http://x\u{7}link\u{1b}]8;;\u{7}", "link"),
            ("\u{1b}]0;title\u{1b}\\after", "after"),
            ("a\u{7}b\u{1b}c", "a\u{7}b"),
            ("\u{9b}31mq", "q"),
            ("\u{1b}[200~p\u{1b}[201~", "p"),
            ("\u{1b}(Bx", "x"),
            ("\u{1b}[?25l.", "."),
            ("\u{1b}Pdcs\u{1b}\\z", "z"),
            ("\u{1b}7\u{1b}=\u{1b}M.", "."),
            ("\u{1b}[1;2", ""),
            ("\u{1b}", "\u{1b}"),
        ] {
            assert_eq!(strip_vt_control(input), output, "{input:?}");
        }
    }

    #[test]
    fn removes_complete_mouse_reports() {
        assert_eq!(terminal_text("a\u{1b}[<0;12;3Mb\u{1b}[<0;12;3m"), "ab");
    }
}
