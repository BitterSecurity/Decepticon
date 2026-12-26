//! Block styles for terminal text, laid out byte for byte like the Lip Gloss
//! version the Go launcher uses.

mod border;
mod layout;

pub use border::Border;
pub use layout::{Position, height, join_horizontal, join_vertical, width, wrap};

use super::ansi::color::Color;
use super::ansi::{sgr, truncate};
use layout::{align_horizontal, align_vertical, pad, split_lines};

const TAB: &str = "    ";

/// Setting a value, even to its default, turns the block layout on, so every
/// property records whether it was set.
#[derive(Clone, Debug, Default, PartialEq)]
struct Properties {
    bold: Option<bool>,
    italic: Option<bool>,
    underline: Option<bool>,
    reverse: Option<bool>,
    faint: Option<bool>,
    foreground: Option<Option<Color>>,
    background: Option<Option<Color>>,
    margin_background: Option<Option<Color>>,
    width: Option<i64>,
    height: Option<i64>,
    max_width: Option<i64>,
    align: Option<Position>,
    align_vertical: Option<Position>,
    inline: Option<bool>,
    padding: Sides<i64>,
    margin: Sides<i64>,
    border: Option<Border>,
    border_sides: Sides<bool>,
    border_foreground: Option<Option<Color>>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Sides<T> {
    top: Option<T>,
    right: Option<T>,
    bottom: Option<T>,
    left: Option<T>,
}

impl<T: Copy + Default> Sides<T> {
    fn values(self) -> [T; 4] {
        [self.top, self.right, self.bottom, self.left].map(Option::unwrap_or_default)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Style {
    value: String,
    props: Properties,
}

macro_rules! flags {
    ($($name:ident),*) => {
        $(pub fn $name(mut self, on: bool) -> Self {
            self.props.$name = Some(on);
            self
        })*
    };
}

macro_rules! lengths {
    ($($name:ident => $($field:ident).+),*) => {
        $(pub fn $name(mut self, columns: i64) -> Self {
            self.props.$($field).+ = Some(columns.max(0));
            self
        })*
    };
}

impl Style {
    pub fn new() -> Self {
        Self::default()
    }

    flags!(bold, italic, underline, reverse, faint, inline);

    lengths!(
        width => width,
        height => height,
        max_width => max_width,
        padding_top => padding.top,
        padding_right => padding.right,
        padding_bottom => padding.bottom,
        padding_left => padding.left,
        margin_top => margin.top,
        margin_right => margin.right,
        margin_bottom => margin.bottom,
        margin_left => margin.left
    );

    /// `color` is `#rrggbb` or a palette number; anything else is no colour.
    pub fn foreground(self, color: &str) -> Self {
        self.foreground_color(Color::parse(color))
    }

    pub fn foreground_color(mut self, color: Option<Color>) -> Self {
        self.props.foreground = Some(color);
        self
    }

    pub fn background(mut self, color: &str) -> Self {
        self.props.background = Some(Color::parse(color));
        self
    }

    pub fn padding(self, vertical: i64, horizontal: i64) -> Self {
        self.padding_top(vertical)
            .padding_right(horizontal)
            .padding_bottom(vertical)
            .padding_left(horizontal)
    }

    pub fn align(mut self, position: Position) -> Self {
        self.props.align = Some(position);
        self
    }

    pub fn align_vertical(mut self, position: Position) -> Self {
        self.props.align_vertical = Some(position);
        self
    }

    /// Without any side switched on, a border goes round the whole block.
    pub fn border_style(mut self, border: Border) -> Self {
        self.props.border = Some(border);
        self
    }

    pub fn border_left(mut self, on: bool) -> Self {
        self.props.border_sides.left = Some(on);
        self
    }

    /// Switches each side on or off: top, right, bottom, left.
    pub fn border_sides(mut self, [top, right, bottom, left]: [bool; 4]) -> Self {
        self.props.border_sides = Sides {
            top: Some(top),
            right: Some(right),
            bottom: Some(bottom),
            left: Some(left),
        };
        self
    }

    pub fn border_foreground(mut self, color: &str) -> Self {
        self.props.border_foreground = Some(Color::parse(color));
        self
    }

    /// Text that comes before whatever is rendered.
    pub fn set_string(mut self, value: &str) -> Self {
        self.value = value.to_string();
        self
    }

    pub fn get_foreground(&self) -> Option<Color> {
        self.props.foreground.flatten()
    }

    pub fn get_background(&self) -> Option<Color> {
        self.props.background.flatten()
    }

    /// Takes the properties of `other` that this style leaves unset, except
    /// margins and padding.
    pub fn inherit(mut self, other: &Style) -> Self {
        let mine = &mut self.props;
        let theirs = &other.props;
        if theirs.background.is_some() && theirs.margin_background.is_none() {
            mine.margin_background = mine.margin_background.or(theirs.background);
        }
        mine.margin_background = mine.margin_background.or(theirs.margin_background);
        mine.bold = mine.bold.or(theirs.bold);
        mine.italic = mine.italic.or(theirs.italic);
        mine.underline = mine.underline.or(theirs.underline);
        mine.reverse = mine.reverse.or(theirs.reverse);
        mine.faint = mine.faint.or(theirs.faint);
        mine.foreground = mine.foreground.or(theirs.foreground);
        mine.background = mine.background.or(theirs.background);
        mine.width = mine.width.or(theirs.width);
        mine.height = mine.height.or(theirs.height);
        mine.max_width = mine.max_width.or(theirs.max_width);
        mine.align = mine.align.or(theirs.align);
        mine.align_vertical = mine.align_vertical.or(theirs.align_vertical);
        mine.inline = mine.inline.or(theirs.inline);
        self
    }

    /// Columns taken by margins, padding and borders on the left and right.
    pub fn horizontal_frame_size(&self) -> i64 {
        let [_, margin_right, _, margin_left] = self.props.margin.values();
        let [_, padding_right, _, padding_left] = self.props.padding.values();
        let [_, border_right, _, border_left] = self.border_sizes();
        margin_right + margin_left + padding_right + padding_left + border_right + border_left
    }

    pub fn vertical_frame_size(&self) -> i64 {
        let [margin_top, _, margin_bottom, _] = self.props.margin.values();
        let [padding_top, _, padding_bottom, _] = self.props.padding.values();
        let [border_top, _, border_bottom, _] = self.border_sizes();
        margin_top + margin_bottom + padding_top + padding_bottom + border_top + border_bottom
    }

    pub fn render(&self, text: &str) -> String {
        if self.value.is_empty() {
            return self.render_text(text);
        }
        self.render_text(&format!("{} {text}", self.value))
    }

    fn render_text(&self, text: &str) -> String {
        let text = text.replace('\t', TAB);
        let props = &self.props;
        if *props == Properties::default() {
            return text;
        }
        let [border_top, border_right, border_bottom, border_left] = self.border_sizes();
        let width = props.width.unwrap_or(0) - border_left - border_right;
        let height = props.height.unwrap_or(0) - border_top - border_bottom;
        let inline = props.inline.unwrap_or(false);
        let whitespace = self.whitespace_codes();

        let mut text = text.replace("\r\n", "\n");
        if inline {
            text = text.replace('\n', "");
        } else if width > 0 {
            let [_, right, _, left] = props.padding.values();
            text = wrap(&text, width - left - right, "");
        }
        text = self.render_lines(&text);
        if !inline {
            text = self.add_padding(text, &whitespace);
        }
        if height > 0 {
            let position = props.align_vertical.unwrap_or_default();
            text = align_vertical(text, position, height);
        }
        if text.contains('\n') || width != 0 {
            let position = props.align.unwrap_or_default();
            text = align_horizontal(&text, position, width, &whitespace);
        }
        if !inline {
            text = self.add_margins(self.add_border(&text));
        }
        self.limit_width(text)
    }

    fn text_codes(&self) -> Vec<String> {
        let props = &self.props;
        let underline = props.underline.unwrap_or(false);
        let mut codes = Vec::new();
        let mut flag = |on: Option<bool>, code: &str| {
            if on.unwrap_or(false) {
                codes.push(code.to_string());
            }
        };
        flag(props.bold, "1");
        flag(props.italic, "3");
        flag(props.underline, "4");
        flag(props.reverse, "7");
        flag(props.faint, "2");
        codes.extend(self.get_foreground().map(Color::foreground_code));
        codes.extend(self.get_background().map(Color::background_code));
        if underline {
            codes.push("4".to_string());
        }
        codes
    }

    /// Codes for the spaces that padding and alignment add.
    fn whitespace_codes(&self) -> Vec<String> {
        let mut codes = Vec::new();
        if self.props.reverse.unwrap_or(false) {
            codes.push("7".to_string());
            codes.extend(self.get_foreground().map(Color::foreground_code));
        }
        codes.extend(self.get_background().map(Color::background_code));
        codes
    }

    /// Codes for the spaces inside underlined text.
    fn underlined_space_codes(&self) -> Vec<String> {
        let mut codes = Vec::new();
        codes.extend(self.get_foreground().map(Color::foreground_code));
        codes.extend(self.get_background().map(Color::background_code));
        codes.push("4".to_string());
        codes
    }

    fn render_lines(&self, text: &str) -> String {
        let codes = self.text_codes();
        let style_line = |line: &str| {
            if !self.props.underline.unwrap_or(false) {
                return styled(&codes, line);
            }
            let spaces = self.underlined_space_codes();
            line.chars()
                .map(|c| {
                    let codes = if c.is_whitespace() { &spaces } else { &codes };
                    styled(codes, c.encode_utf8(&mut [0; 4]))
                })
                .collect()
        };
        let lines: Vec<String> = text.split('\n').map(style_line).collect();
        lines.join("\n")
    }

    fn add_padding(&self, text: String, whitespace: &[String]) -> String {
        let [top, right, bottom, left] = self.props.padding.values();
        let text = pad(&text, left, 0, whitespace);
        let text = pad(&text, 0, right, whitespace);
        format!("{}{text}{}", newlines(top), newlines(bottom))
    }

    fn add_margins(&self, text: String) -> String {
        let [top, right, bottom, left] = self.props.margin.values();
        let color = self.props.margin_background.flatten();
        let codes: Vec<String> = color.map(Color::background_code).into_iter().collect();
        let text = pad(&text, left, 0, &codes);
        let mut text = pad(&text, 0, right, &codes);
        let (_, width) = split_lines(&text);
        let blank = " ".repeat(width);
        if top > 0 {
            let above = format!("{blank}\n").repeat(top as usize);
            text.insert_str(0, &styled(&codes, &above));
        }
        if bottom > 0 {
            let below = format!("\n{blank}").repeat(bottom as usize);
            text.push_str(&styled(&codes, &below));
        }
        text
    }

    fn limit_width(&self, text: String) -> String {
        match self.props.max_width {
            Some(limit) if limit > 0 => {
                let lines: Vec<String> = text
                    .split('\n')
                    .map(|line| truncate(line, limit as usize, ""))
                    .collect();
                lines.join("\n")
            }
            _ => text,
        }
    }
}

/// The style's own text, as set with [`Style::set_string`].
impl std::fmt::Display for Style {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.render_text(&self.value))
    }
}

fn newlines(count: i64) -> String {
    "\n".repeat(count.max(0) as usize)
}

fn styled(codes: &[String], text: &str) -> String {
    if codes.is_empty() {
        return text.to_string();
    }
    format!("{}{text}{}", sgr::sequence(codes), sgr::RESET)
}

/// Renders the characters at `indexes` with one style and the rest with
/// another.
pub fn style_runes(text: &str, indexes: &[usize], matched: &Style, unmatched: &Style) -> String {
    let mut out = String::new();
    let mut group = String::new();
    let mut chars = text.chars().enumerate().peekable();
    while let Some((index, c)) = chars.next() {
        group.push(c);
        let matches = indexes.contains(&index);
        if matches != indexes.contains(&(index + 1)) || chars.peek().is_none() {
            let style = if matches { matched } else { unmatched };
            out.push_str(&style.render(&group));
            group.clear();
        }
    }
    out
}
