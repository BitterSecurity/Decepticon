//! Cursor movement in a draft. Positions are byte offsets on character
//! boundaries.

use std::sync::LazyLock;

use regex::Regex;
use unicode_segmentation::UnicodeSegmentation;

use crate::js;

static FORWARD_DELETE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^\x1b\[3(?:(?:;[0-9]+(?::[123])?)?~|[$^])$").ok());

/// The start of the character before the cursor.
pub fn previous_grapheme(text: &str, cursor: usize) -> usize {
    let starts = text.grapheme_indices(true).map(|(start, _)| start);
    starts
        .take_while(|start| *start < cursor)
        .last()
        .unwrap_or(0)
}

/// The start of the character after the cursor.
pub fn next_grapheme(text: &str, cursor: usize) -> usize {
    let mut starts = text.grapheme_indices(true).map(|(start, _)| start);
    starts.find(|start| *start > cursor).unwrap_or(text.len())
}

/// Remove one character; returns the text and cursor.
pub fn delete_at_cursor(text: &str, cursor: usize, forward: bool) -> (String, usize) {
    let (start, end) = if forward {
        (cursor, next_grapheme(text, cursor))
    } else {
        (previous_grapheme(text, cursor), cursor)
    };
    (format!("{}{}", &text[..start], &text[end..]), start)
}

/// Whether the terminal sent Delete. Both it and Backspace arrive as `delete`.
pub fn is_forward_delete(sequence: &str) -> bool {
    let pattern = FORWARD_DELETE.as_ref();
    pattern.is_some_and(|pattern| pattern.is_match(sequence))
}

/// The start of the cursor's line.
pub fn line_start(text: &str, cursor: usize) -> usize {
    text[..cursor].rfind('\n').map_or(0, |at| at + 1)
}

/// The end of the cursor's line.
pub fn line_end(text: &str, cursor: usize) -> usize {
    text[cursor..]
        .find('\n')
        .map_or(text.len(), |at| cursor + at)
}

/// The character in `line` at a column counted in UTF-16 units.
fn at_column(line: &str, column: usize) -> usize {
    let mut units = 0;
    for (index, ch) in line.char_indices() {
        units += ch.len_utf16();
        if units > column {
            return index;
        }
    }
    line.len()
}

/// Move to the same column of the next line up or down; `None` at the edge.
pub fn vertical_cursor(text: &str, cursor: usize, up: bool) -> Option<usize> {
    let start = line_start(text, cursor);
    // The original's search from before the text still finds a newline there, so
    // the cursor cannot leave an empty first line.
    if cursor == 0 && text.starts_with('\n') {
        return Some(0);
    }
    let column = js::len(&text[start..cursor]);
    let (from, to) = if up {
        let end = start.checked_sub(1)?;
        (line_start(text, end), end)
    } else {
        let end = line_end(text, cursor);
        if end == text.len() {
            return None;
        }
        (end + 1, line_end(text, end + 1))
    };
    let target = from + at_column(&text[from..to], column);
    Some(if target == text.len() {
        target
    } else {
        previous_grapheme(text, target + 1)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_terminal_backspace_from_forward_delete() {
        for sequence in ["\u{7f}", "\u{1b}[127u"] {
            assert!(!is_forward_delete(sequence));
        }
        for sequence in ["\u{1b}[3~", "\u{1b}[3;1:1~", "\u{1b}[3$"] {
            assert!(is_forward_delete(sequence));
        }
        assert_eq!(delete_at_cursor("abcd", 2, false), ("acd".into(), 1));
        assert_eq!(delete_at_cursor("abcd", 2, true), ("abd".into(), 2));
    }

    #[test]
    fn moves_and_deletes_whole_korean_and_emoji_graphemes() {
        let draft = "A👨‍👩‍👧‍👦한글";
        let after = next_grapheme(draft, 1);
        assert_eq!(&draft[after..], "한글");
        assert_eq!(previous_grapheme(draft, after), 1);
        assert_eq!(delete_at_cursor(draft, after, false).0, "A한글");
        assert_eq!(delete_at_cursor("한글", "한".len(), false).0, "글");
    }

    #[test]
    fn moves_vertically_within_a_draft_before_yielding_to_history() {
        let text = "first\nsecond\nthird";
        assert_eq!(vertical_cursor(text, 9, true), Some(3));
        assert_eq!(vertical_cursor(text, 9, false), Some(16));
        assert_eq!(vertical_cursor(text, 3, true), None);
        assert_eq!(vertical_cursor(text, 15, false), None);
        assert_eq!(vertical_cursor("\nabc", 0, false), Some(0));
        assert_eq!(vertical_cursor("\nabc", 2, true), Some(0));
        assert_eq!(vertical_cursor("한글\n👍ab", 6, false), Some(11));
    }
}
