//! Block styles for terminal text, laid out byte for byte like the Lip Gloss
//! version the Go launcher uses.

mod border;
mod layout;

pub use border::Border;
pub use layout::{Position, height, join_horizontal, join_vertical, width, wrap};

use super::ansi::color::Color;
use super::ansi::sgr;
use layout::{align_horizontal, pad};

const TAB: &str = "    ";

/// Setting a value, even to its default, turns the block layout on, so every
/// property records whether it was set.
#[derive(Clone, Debug, Default, PartialEq)]
struct Properties {
    bold: Option<bool>,
    reverse: Option<bool>,
    foreground: Option<Option<Color>>,
    background: Option<Option<Color>>,
    width: Option<i64>,
    height: Option<i64>,
    align: Option<Position>,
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

    flags!(bold, reverse, inline);

    lengths!(
        width => width,
        height => height,
        padding_top => padding.top,
        padding_right => padding.right,
        padding_bottom => padding.bottom,
        padding_left => padding.left,
        margin_right => margin.right,
        margin_bottom => margin.bottom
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

    /// Columns taken by margins, padding and borders on the left and right.
    pub fn horizontal_frame_size(&self) -> i64 {
        let [_, margin_right, _, _] = self.props.margin.values();
        let [_, padding_right, _, padding_left] = self.props.padding.values();
        let [_, border_right, _, border_left] = self.border_sizes();
        margin_right + padding_right + padding_left + border_right + border_left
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
            let missing = height - layout::height(&text) as i64;
            text.push_str(&newlines(missing));
        }
        if text.contains('\n') || width != 0 {
            let position = props.align.unwrap_or_default();
            text = align_horizontal(&text, position, width, &whitespace);
        }
        if !inline {
            text = self.add_margins(self.add_border(&text));
        }
        text
    }

    fn text_codes(&self) -> Vec<String> {
        let props = &self.props;
        let mut codes = Vec::new();
        let mut flag = |on: Option<bool>, code: &str| {
            if on.unwrap_or(false) {
                codes.push(code.to_string());
            }
        };
        flag(props.bold, "1");
        flag(props.reverse, "7");
        codes.extend(self.get_foreground().map(Color::foreground_code));
        codes.extend(self.get_background().map(Color::background_code));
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

    fn render_lines(&self, text: &str) -> String {
        let codes = self.text_codes();
        let lines: Vec<String> = text.split('\n').map(|line| styled(&codes, line)).collect();
        lines.join("\n")
    }

    fn add_padding(&self, text: String, whitespace: &[String]) -> String {
        let [top, right, bottom, left] = self.props.padding.values();
        let text = pad(&text, left, 0, whitespace);
        let text = pad(&text, 0, right, whitespace);
        format!("{}{text}{}", newlines(top), newlines(bottom))
    }

    fn add_margins(&self, text: String) -> String {
        let [_, right, bottom, _] = self.props.margin.values();
        let mut text = pad(&text, 0, right, &[]);
        let blank = " ".repeat(width(&text));
        text.push_str(&format!("\n{blank}").repeat(usize::try_from(bottom).unwrap_or(0)));
        text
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
