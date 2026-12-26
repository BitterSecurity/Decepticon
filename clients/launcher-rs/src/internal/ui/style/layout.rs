//! Measuring, aligning and joining blocks of text.

use super::styled;
use crate::internal::ui::ansi::{self, sgr, string_width};

/// Where something sits along an axis.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Position {
    /// Left or top.
    #[default]
    Start,
    Center,
    /// Right or bottom.
    End,
}

/// Splits into lines and gives the width of the widest one.
pub fn split_lines(text: &str) -> (Vec<String>, usize) {
    let text = text.replace('\t', "    ").replace("\r\n", "\n");
    let widest = width(&text);
    (text.split('\n').map(str::to_string).collect(), widest)
}

/// Columns of the widest line.
pub fn width(text: &str) -> usize {
    text.split('\n').map(string_width).max().unwrap_or(0)
}

/// Number of lines.
pub fn height(text: &str) -> usize {
    text.matches('\n').count() + 1
}

/// Wraps `text` so that every line carries its own complete style.
pub fn wrap(text: &str, limit: i64, breakpoints: &str) -> String {
    sgr::reopen_on_newlines(&ansi::wrap(text, limit, breakpoints))
}

pub(super) fn pad(text: &str, left: i64, right: i64, codes: &[String]) -> String {
    if left <= 0 && right <= 0 {
        return text.to_string();
    }
    let spaces = |count: i64| match count {
        1.. => styled(codes, &" ".repeat(count as usize)),
        _ => String::new(),
    };
    let (left, right) = (spaces(left), spaces(right));
    let lines: Vec<String> = text
        .split('\n')
        .map(|line| format!("{left}{line}{right}"))
        .collect();
    lines.join("\n")
}

pub(super) fn align_horizontal(
    text: &str,
    position: Position,
    width: i64,
    codes: &[String],
) -> String {
    let (lines, widest) = split_lines(text);
    let target = widest.max(usize::try_from(width).unwrap_or(0));
    let aligned: Vec<String> = lines
        .iter()
        .map(|line| {
            let short = target.saturating_sub(string_width(line));
            if short == 0 {
                return line.clone();
            }
            let spaces = |count: usize| styled(codes, &" ".repeat(count));
            match position {
                Position::Start => format!("{line}{}", spaces(short)),
                Position::End => format!("{}{line}", spaces(short)),
                Position::Center => {
                    let left = short / 2;
                    format!("{}{line}{}", spaces(left), spaces(left + short % 2))
                }
            }
        })
        .collect();
    aligned.join("\n")
}

pub(super) fn align_vertical(text: String, position: Position, target: i64) -> String {
    let missing = target - height(&text) as i64;
    if missing <= 0 {
        return text;
    }
    let missing = missing as usize;
    let above = match position {
        Position::Start => 0,
        Position::Center => missing / 2,
        Position::End => missing,
    };
    format!(
        "{}{text}{}",
        "\n".repeat(above),
        "\n".repeat(missing - above)
    )
}

/// Puts blocks next to each other; `position` places the shorter ones.
pub fn join_horizontal(position: Position, blocks: &[&str]) -> String {
    if let [only] = blocks {
        return only.to_string();
    }
    let blocks: Vec<(Vec<String>, usize)> = blocks.iter().map(|b| split_lines(b)).collect();
    let tallest = blocks.iter().map(|(lines, _)| lines.len()).max();
    let rows = (0..tallest.unwrap_or(0)).map(|row| {
        blocks
            .iter()
            .map(|(lines, width)| {
                let missing = tallest.unwrap_or(0) - lines.len();
                let above = match position {
                    Position::Start => 0,
                    // Go rounds the lower half up and then swaps the halves.
                    Position::Center => missing.div_ceil(2),
                    Position::End => missing,
                };
                let line = row.checked_sub(above).and_then(|index| lines.get(index));
                let line = line.map_or("", String::as_str);
                format!("{line}{}", " ".repeat(width - string_width(line)))
            })
            .collect::<String>()
    });
    rows.collect::<Vec<_>>().join("\n")
}

/// Puts blocks above each other; `position` places the narrower ones.
pub fn join_vertical(position: Position, blocks: &[&str]) -> String {
    if let [only] = blocks {
        return only.to_string();
    }
    let blocks: Vec<(Vec<String>, usize)> = blocks.iter().map(|b| split_lines(b)).collect();
    let widest = blocks.iter().map(|(_, width)| *width).max().unwrap_or(0);
    let rows = blocks.iter().flat_map(|(lines, _)| lines).map(|line| {
        let missing = widest - string_width(line);
        let left = match position {
            Position::Start => 0,
            Position::Center => missing.div_ceil(2),
            Position::End => missing,
        };
        format!("{}{line}{}", " ".repeat(left), " ".repeat(missing - left))
    });
    rows.collect::<Vec<_>>().join("\n")
}
