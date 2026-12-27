//! Maps between terminal cells and positions in a draft.

use unicode_segmentation::UnicodeSegmentation;

use crate::ui::width::width;

fn cells(grapheme: &str) -> usize {
    width(grapheme).max(1)
}

/// The position shown at a cell, without splitting wide or joined characters.
pub fn cursor_at_cell(text: &str, columns: usize, x: i32, y: i32) -> usize {
    let limit = columns.max(1);
    let x = usize::try_from(x).unwrap_or(0);
    let y = usize::try_from(y).unwrap_or(0);
    let (mut row, mut column) = (0, 0);
    for (index, grapheme) in text.grapheme_indices(true) {
        if grapheme == "\n" {
            if row >= y {
                return index;
            }
            row += 1;
            column = 0;
            continue;
        }
        let size = cells(grapheme);
        if column + size > limit && column > 0 {
            if row == y {
                return index;
            }
            row += 1;
            column = 0;
        }
        if row > y || (row == y && x < column + size) {
            return index;
        }
        column += size;
    }
    text.len()
}

/// Where each display row starts.
fn wrapped_rows(text: &str, columns: usize) -> Vec<usize> {
    let limit = columns.max(1);
    let mut starts = vec![0];
    let mut column = 0;
    for (index, grapheme) in text.grapheme_indices(true) {
        if grapheme == "\n" {
            starts.push(index + 1);
            column = 0;
            continue;
        }
        let size = cells(grapheme);
        if column > 0 && column + size > limit {
            starts.push(index);
            column = 0;
        }
        column += size;
    }
    if column >= limit {
        starts.push(text.len());
    }
    starts
}

/// The part of a draft that is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DraftView<'a> {
    pub text: &'a str,
    /// Position of the cursor in `text`.
    pub cursor: usize,
    /// Display rows of the whole draft.
    pub rows: usize,
}

/// Five display rows around the cursor.
pub fn draft_view(text: &str, cursor: usize, columns: usize) -> DraftView<'_> {
    let starts = wrapped_rows(text, columns);
    let row = starts[1..].partition_point(|start| *start <= cursor);
    let first = row.saturating_sub(2);
    let offset = starts[first];
    let mut end = starts.get(first + 5).copied().unwrap_or(text.len());
    if end < text.len() && text[..end].ends_with('\n') {
        end -= 1;
    }
    DraftView {
        text: &text[offset..end],
        cursor: cursor - offset,
        rows: starts.len(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_wide_and_joined_characters_to_whole_graphemes() {
        let text = "한👩‍💻ab\nnext";
        let at = |x, y| cursor_at_cell(text, 12, x, y);
        assert_eq!(at(0, 0), 0);
        assert_eq!(at(2, 0), "한".len());
        assert_eq!(at(4, 0), "한👩‍💻".len());
        assert_eq!(at(2, 1), text.find("next").expect("next") + 2);
        assert_eq!(at(-3, -1), 0);
    }

    #[test]
    fn accounts_for_soft_wrap_and_clamps_clicks_beyond_the_last_line() {
        assert_eq!(cursor_at_cell("abcdef", 3, 1, 1), 4);
        assert_eq!(cursor_at_cell("ab", 3, 10, 5), 2);
        assert_eq!(cursor_at_cell("abcdef", 3, 9, 0), 3);
    }

    #[test]
    fn bounds_a_long_paragraph_around_the_cursor() {
        let text = "한글👩‍💻".repeat(200);
        let view = draft_view(&text, text.len(), 30);
        assert!(view.text.len() < text.len());
        assert_eq!(view.cursor, view.text.len());
        assert_eq!(view.rows, 41);
    }

    #[test]
    fn keeps_a_long_draft_cursor_inside_five_rows() {
        let lines: Vec<String> = (0..10).map(|index| format!("line{index}")).collect();
        let text = lines.join("\n");
        let view = draft_view(&text, text.len(), 40);
        assert_eq!(view.text, "line7\nline8\nline9");
        assert_eq!((view.cursor, view.rows), (17, 10));
        let view = draft_view(&text, 0, 40);
        assert_eq!(view.text, "line0\nline1\nline2\nline3\nline4");
    }
}
