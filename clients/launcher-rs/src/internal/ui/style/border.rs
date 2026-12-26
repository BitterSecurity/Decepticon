//! Borders round a block.

use super::layout::split_lines;
use super::{Style, styled};
use crate::internal::ui::ansi::{char_width, color::Color};

/// The characters of a border, clockwise from the top edge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Border {
    pub top: char,
    pub right: char,
    pub bottom: char,
    pub left: char,
    pub top_left: char,
    pub top_right: char,
    pub bottom_right: char,
    pub bottom_left: char,
}

impl Border {
    const fn new(edges: [char; 2], corners: [char; 4]) -> Self {
        Border {
            top: edges[0],
            right: edges[1],
            bottom: edges[0],
            left: edges[1],
            top_left: corners[0],
            top_right: corners[1],
            bottom_right: corners[2],
            bottom_left: corners[3],
        }
    }

    pub const NORMAL: Border = Border::new(['─', '│'], ['┌', '┐', '┘', '└']);
    pub const ROUNDED: Border = Border::new(['─', '│'], ['╭', '╮', '╯', '╰']);
    pub const THICK: Border = Border::new(['━', '┃'], ['┏', '┓', '┛', '┗']);
    pub const HIDDEN: Border = Border::new([' ', ' '], [' '; 4]);
}

impl Style {
    /// Which sides are drawn: top, right, bottom, left.
    fn drawn_sides(&self) -> [bool; 4] {
        if self.props.border.is_none() {
            return [false; 4];
        }
        if self.props.border_sides == Default::default() {
            return [true; 4];
        }
        self.props.border_sides.values()
    }

    pub(super) fn border_sizes(&self) -> [i64; 4] {
        self.drawn_sides().map(i64::from)
    }

    pub(super) fn add_border(&self, text: &str) -> String {
        let Some(border) = self.props.border else {
            return text.to_string();
        };
        let [top, right, bottom, left] = self.drawn_sides();
        if ![top, right, bottom, left].contains(&true) {
            return text.to_string();
        }
        let color = self.props.border_foreground.flatten();
        let codes: Vec<String> = color.map(Color::foreground_code).into_iter().collect();
        let (lines, width) = split_lines(text);
        let edge = |start: char, middle: char, end: char| {
            let mut line = String::new();
            line.extend(left.then_some(start));
            let inner = width / char_width(middle).max(1);
            line.extend(std::iter::repeat_n(middle, inner));
            line.extend(right.then_some(end));
            styled(&codes, &line)
        };
        let side = |on: bool, c: char| match on {
            true => styled(&codes, c.encode_utf8(&mut [0; 4])),
            false => String::new(),
        };
        let (left_side, right_side) = (side(left, border.left), side(right, border.right));

        let mut out = Vec::with_capacity(lines.len() + 2);
        if top {
            out.push(edge(border.top_left, border.top, border.top_right));
        }
        out.extend(
            lines
                .iter()
                .map(|line| format!("{left_side}{line}{right_side}")),
        );
        if bottom {
            out.push(edge(border.bottom_left, border.bottom, border.bottom_right));
        }
        out.join("\n")
    }
}
