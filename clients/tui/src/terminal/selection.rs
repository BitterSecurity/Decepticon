//! Text selection inside the conversation. Mouse tracking takes the mouse from
//! the terminal, so the client selects and copies itself.

use crate::js;

/// Columns are UTF-16 offsets into the drawn line, escape codes included.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    pub start_line: usize,
    pub start_column: usize,
    pub end_line: usize,
    pub end_column: usize,
}

impl Selection {
    /// From two ends given as line and column, in any order.
    pub fn between(first: (usize, usize), second: (usize, usize)) -> Self {
        let (start, end) = if first <= second {
            (first, second)
        } else {
            (second, first)
        };
        Self {
            start_line: start.0,
            start_column: start.1,
            end_line: end.0,
            end_column: end.1,
        }
    }

    pub fn contains_line(&self, line: usize) -> bool {
        (self.start_line..=self.end_line).contains(&line)
    }

    /// The selected part of one line.
    pub fn slice(&self, text: &str, line: usize) -> String {
        if !self.contains_line(line) {
            String::new()
        } else if self.start_line == self.end_line {
            js::slice(text, self.start_column, self.end_column + 1)
        } else if line == self.start_line {
            js::slice_from(text, self.start_column)
        } else if line == self.end_line {
            js::slice(text, 0, self.end_column)
        } else {
            text.into()
        }
    }
}

fn base64(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let byte = |index: usize| u32::from(chunk.get(index).copied().unwrap_or(0));
        let group = byte(0) << 16 | byte(1) << 8 | byte(2);
        for index in 0..4 {
            let digit = group >> (18 - 6 * index) & 63;
            let used = index <= chunk.len();
            out.push(if used {
                DIGITS[digit as usize] as char
            } else {
                '='
            });
        }
    }
    out
}

/// The sequence that puts text on the terminal's clipboard.
pub fn clipboard_sequence(text: &str) -> String {
    format!("\u{1b}]52;c;{}\u{7}", base64(text.as_bytes()))
}

/// Windows' own clipboard program, for terminals on WSL without that sequence.
/// Failure is ignored: the sequence already covers supporting terminals.
pub fn copy_with_clip_exe(env: &crate::env::Env, text: &str) {
    use std::io::Write;
    use std::process::{Command, Stdio};
    if env.non_empty("WSL_DISTRO_NAME").is_none() {
        return;
    }
    let child = Command::new("clip.exe")
        .env_clear()
        .envs(env.pairs())
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    if let Ok(mut child) = child {
        let text = text.to_owned();
        std::thread::spawn(move || {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes());
            }
            let _ = child.wait();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orders_both_ends_regardless_of_drag_direction() {
        let expected = Selection {
            start_line: 5,
            start_column: 3,
            end_line: 9,
            end_column: 7,
        };
        assert_eq!(Selection::between((5, 3), (9, 7)), expected);
        assert_eq!(Selection::between((9, 7), (5, 3)), expected);
    }

    #[test]
    fn slices_the_selected_part_of_each_line() {
        let range = Selection::between((5, 3), (9, 7));
        assert_eq!(range.slice("abcdefgh", 5), "defgh");
        assert_eq!(range.slice("abcdefgh", 9), "abcdefg");
        assert_eq!(range.slice("middle", 7), "middle");
        assert_eq!(range.slice("abcdefgh", 4), "");
        assert_eq!(range.slice("abcdefgh", 10), "");
        let single = Selection::between((5, 2), (5, 5));
        assert_eq!(single.slice("abcdefgh", 5), "cdef");
    }

    #[test]
    fn encodes_the_clipboard_sequence() {
        let encoded = |text: &str| clipboard_sequence(text);
        assert_eq!(encoded("abc"), "\u{1b}]52;c;YWJj\u{7}");
        assert_eq!(encoded("한"), "\u{1b}]52;c;7ZWc\u{7}");
        assert_eq!(encoded("a"), "\u{1b}]52;c;YQ==\u{7}");
        assert_eq!(encoded("ab~?"), "\u{1b}]52;c;YWJ+Pw==\u{7}");
    }
}
