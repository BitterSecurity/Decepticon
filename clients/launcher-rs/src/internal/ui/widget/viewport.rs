//! A window onto lines of text that may be longer than the screen.

use crate::internal::ui::ansi::{cut, string_width};
use crate::internal::ui::style::Style;

#[derive(Clone, Debug, Default)]
pub struct Viewport {
    pub width: i64,
    pub height: i64,
    offset: i64,
    lines: Vec<String>,
    longest: i64,
}

impl Viewport {
    pub fn set_content(&mut self, text: &str) {
        let text = text.replace("\r\n", "\n");
        let one_blank_line = !text.contains('\n') && string_width(&text) == 0;
        self.lines = match one_blank_line {
            true => Vec::new(),
            false => text.split('\n').map(str::to_string).collect(),
        };
        let longest = self.lines.iter().map(|line| string_width(line)).max();
        self.longest = longest.unwrap_or(0) as i64;
        if self.offset > self.last_offset() {
            self.goto_bottom();
        }
    }

    fn last_offset(&self) -> i64 {
        (self.lines.len() as i64 - self.height).max(0)
    }

    pub fn set_offset(&mut self, offset: i64) {
        self.offset = offset.clamp(0, self.last_offset());
    }

    pub fn goto_top(&mut self) {
        if self.offset > 0 {
            self.offset = 0;
        }
    }

    pub fn goto_bottom(&mut self) {
        self.offset = self.last_offset();
    }

    /// Scrolls just far enough to show `height` lines from line `start`.
    pub fn ensure_visible(&mut self, start: i64, height: i64) {
        if height <= 0 || self.lines.is_empty() {
            return;
        }
        if start < self.offset {
            if self.offset > 0 {
                self.set_offset(start);
            }
        } else if start + height > self.offset + self.height && self.offset < self.last_offset() {
            self.set_offset(start + height - self.height);
        }
    }

    pub fn view(&self) -> String {
        if self.width == 0 || self.height == 0 {
            return String::new();
        }
        Style::new()
            .width(self.width)
            .height(self.height)
            .render(&self.visible_lines().join("\n"))
    }

    fn visible_lines(&self) -> Vec<String> {
        let height = usize::try_from(self.height).unwrap_or(0);
        let width = usize::try_from(self.width).unwrap_or(0);
        if width == 0 {
            return Vec::new();
        }
        let lines = self.lines.iter().skip(self.offset as usize).take(height);
        if self.longest <= self.width {
            return lines.cloned().collect();
        }
        lines.map(|line| cut(line, 0, width)).collect()
    }
}
