//! The styled content of a text element, wrapped to the space it gets.

use ratatui::style::Color;

use super::ansi::sanitize;
use super::layout::Mode;
use super::node::{Span, Text};
use super::style::{Level, Style};
use super::width::widest;
use super::wrap;

pub(super) struct Content {
    /// Children with their own styles applied, but not this element's.
    text: String,
    width: usize,
    style: Style,
    truncate: bool,
    level: Level,
}

/// Join nested text, styling each part from the inside out.
fn squash(text: &Text, background: Option<Color>, level: Level) -> String {
    let mut joined = String::new();
    for span in &text.spans {
        match span {
            Span::Str(content) => joined.push_str(content),
            Span::Text(nested) => {
                let content = squash(nested, background, level);
                joined.push_str(&style(nested, background).paint(content, level));
            }
        }
    }
    sanitize(&joined)
}

fn style(text: &Text, background: Option<Color>) -> Style {
    Style {
        background: text.style.background.or(background),
        ..text.style
    }
}

fn rows(text: &str) -> usize {
    text.split('\n').count()
}

impl Content {
    pub fn new(text: &Text, background: Option<Color>, level: Level) -> Self {
        let content = squash(text, background, level);
        Self {
            width: widest(&content),
            text: content,
            style: style(text, background),
            truncate: text.truncate,
            level,
        }
    }

    fn wrap(&self, columns: f64) -> String {
        if self.truncate {
            wrap::truncate(&self.text, columns)
        } else {
            wrap::wrap(&self.text, columns)
        }
    }

    fn measure(&self, columns: f64) -> [f32; 2] {
        if self.text.is_empty() {
            return [0.0; 2];
        }
        let width = self.width as f64;
        if width <= columns || (width >= 1.0 && columns > 0.0 && columns < 1.0) {
            return [self.width as f32, rows(&self.text) as f32];
        }
        let wrapped = self.wrap(columns);
        if wrapped.is_empty() {
            return [0.0; 2];
        }
        [widest(&wrapped) as f32, rows(&wrapped) as f32]
    }

    /// The size taken inside the given limits.
    pub(super) fn fit(&self, size: [f32; 2], mode: [Mode; 2]) -> [f32; 2] {
        if mode == [Mode::Exact; 2] {
            return size.map(|size| size.max(0.0));
        }
        let columns = if mode[0] == Mode::Unlimited {
            f32::NAN
        } else {
            size[0].max(0.0)
        };
        let measured = self.measure(f64::from(columns));
        [0, 1].map(|axis| match mode[axis] {
            Mode::Exact => size[axis].max(0.0),
            _ => measured[axis],
        })
    }

    /// Styled lines at the final width.
    pub fn lines(&self, columns: i32) -> Vec<String> {
        if self.text.is_empty() {
            return Vec::new();
        }
        let columns = f64::from(columns);
        let text = if self.width as f64 > columns {
            self.wrap(columns)
        } else {
            self.text.clone()
        };
        if text.is_empty() {
            return Vec::new();
        }
        text.split('\n')
            .map(|line| self.style.paint(line.into(), self.level))
            .collect()
    }
}
