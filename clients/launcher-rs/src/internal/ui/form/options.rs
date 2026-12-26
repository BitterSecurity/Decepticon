//! The list of options that both select fields show, with its filter.

use super::keymap::{Browse, BrowseAction};
use super::{Appearance, Choice, Theme, wrap_words};
use crate::internal::ui::style::{Position, height, join_horizontal, width};
use crate::internal::ui::tea::{Cmd, Key};
use crate::internal::ui::widget::text_input::TextInput;
use crate::internal::ui::widget::viewport::Viewport;

/// How a row shows whether its option is chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Marks {
    /// The option under the cursor is the chosen one.
    Cursor,
    /// Every option has a check mark.
    Checks,
}

pub struct Options<T> {
    pub title: String,
    pub description: String,
    pub choices: Vec<Choice<T>>,
    pub error: Option<String>,
    pub width: i64,
    pub height: i64,
    pub look: Appearance,
    pub filter: TextInput,
    pub filtering: bool,
    pub viewport: Viewport,
    /// Row of the cursor. It is outside the rows when the filter matches
    /// nothing.
    pub cursor: i64,
    /// Indexes of the choices that match the filter.
    pub shown: Vec<usize>,
    marks: Marks,
}

impl<T> Options<T> {
    pub fn new(marks: Marks) -> Self {
        let mut filter = TextInput::default();
        filter.prompt = "/".to_string();
        Options {
            title: String::new(),
            description: String::new(),
            choices: Vec::new(),
            error: None,
            width: 0,
            height: 0,
            look: Appearance::default(),
            filter,
            filtering: false,
            viewport: Viewport::default(),
            cursor: 0,
            shown: Vec::new(),
            marks,
        }
    }

    pub fn set_choices(&mut self, choices: Vec<Choice<T>>) {
        self.choices = choices;
        self.show_all();
    }

    pub fn show_all(&mut self) {
        self.shown = (0..self.choices.len()).collect();
    }

    /// The choice under the cursor.
    pub fn current(&self) -> Option<usize> {
        let row = usize::try_from(self.cursor).ok()?;
        self.shown.get(row).copied()
    }

    pub fn last_row(&self) -> i64 {
        self.shown.len() as i64 - 1
    }

    pub fn set_theme(&mut self, theme: &Theme) -> bool {
        if !self.look.set_theme(theme) {
            return false;
        }
        let styles = self.look.focused_styles();
        self.filter
            .set_styles(styles.input.clone(), styles.input_cursor.get_foreground());
        true
    }

    pub fn set_filtering(&mut self, filtering: bool, keys: &mut Browse) {
        self.filtering = filtering;
        keys.set_filter.set_enabled(filtering);
        keys.filter.set_enabled(!filtering);
        let filtered = !self.filter.value().is_empty();
        keys.clear_filter.set_enabled(!filtering && filtered);
    }

    /// Shows the choices that match what is typed into the filter.
    pub fn apply_filter(&mut self) {
        let wanted = self.filter.value().to_lowercase();
        self.shown = (0..self.choices.len())
            .filter(|&index| self.choices[index].key.to_lowercase().contains(&wanted))
            .collect();
        if !self.shown.is_empty() {
            self.cursor = self.cursor.min(self.last_row());
        }
    }

    pub fn clear_filter(&mut self, keys: &mut Browse) {
        self.filter.set_value("");
        self.show_all();
        self.set_filtering(false, keys);
    }

    /// Leaves the filter, and drops it when it matches nothing.
    pub fn accept_filter(&mut self, keys: &mut Browse) {
        if self.shown.is_empty() {
            self.filter.set_value("");
            self.show_all();
        }
        self.set_filtering(false, keys);
    }

    pub fn start_filter(&mut self, keys: &mut Browse) -> Cmd {
        self.set_filtering(true, keys);
        self.filter.focus()
    }

    /// Whether the key is text for the filter although it also moves.
    pub fn types(&self, key: &Key, action: BrowseAction) -> bool {
        let ends = matches!(action, BrowseAction::Top | BrowseAction::Bottom);
        self.filtering && (ends || matches!(key.name(), "j" | "k"))
    }

    pub fn move_half_page(&mut self, down: bool) {
        let half = self.viewport.height / 2;
        self.cursor = if down {
            (self.cursor + half).min(self.last_row())
        } else {
            (self.cursor - half).max(0)
        };
        self.show_cursor();
    }

    pub fn move_to_end(&mut self, bottom: bool) {
        if bottom {
            self.cursor = self.last_row();
            self.viewport.goto_bottom();
        } else {
            self.cursor = 0;
            self.viewport.goto_top();
        }
    }

    pub fn show_cursor(&mut self) {
        let mut offset = 0;
        for (row, &index) in self.shown.iter().enumerate() {
            let lines = height(&self.row_view(row, index)) as i64;
            if row as i64 == self.cursor {
                self.viewport.ensure_visible(offset, lines);
                return;
            }
            offset += lines;
        }
    }

    pub fn title_view(&self) -> String {
        if self.marks == Marks::Checks && self.title.is_empty() {
            return String::new();
        }
        let styles = self.look.styles();
        let title = || {
            let columns = self.width - styles.base.horizontal_frame_size();
            styles.title.render(&wrap_words(&self.title, columns))
        };
        let filter = self.filter.value();
        let mut text = if self.filtering {
            self.filter.view()
        } else if filter.is_empty() {
            title()
        } else {
            let filter = styles.description.render(&format!("/{filter}"));
            match self.marks {
                Marks::Cursor => filter,
                Marks::Checks => title() + &filter,
            }
        };
        if self.error.is_some() {
            text.push_str(&styles.error_indicator.to_string());
        }
        text
    }

    pub fn description_view(&self) -> String {
        if self.description.is_empty() {
            return String::new();
        }
        let styles = self.look.styles();
        let columns = self.width - styles.base.horizontal_frame_size();
        styles
            .description
            .render(&wrap_words(&self.description, columns))
    }

    /// Lines of the title and the description.
    pub fn header_height(&self) -> i64 {
        [self.title_view(), self.description_view()]
            .iter()
            .filter(|text| !text.is_empty())
            .map(|text| height(text) as i64)
            .sum()
    }

    fn row_view(&self, row: usize, index: usize) -> String {
        let choice = &self.choices[index];
        let under_cursor = row as i64 == self.cursor;
        match self.marks {
            Marks::Cursor => self.cursor_row(choice, under_cursor),
            Marks::Checks => self.check_row(choice, under_cursor),
        }
    }

    fn cursor_row(&self, choice: &Choice<T>, under_cursor: bool) -> String {
        let styles = self.look.styles();
        let selector = styles.select_selector.to_string();
        let indent = width(&selector);
        let columns = self.width - styles.base.horizontal_frame_size() - indent as i64;
        let key = wrap_words(&choice.key, columns);
        let (left, text) = match under_cursor {
            true => (selector, styles.selected_option.render(&key)),
            false => (" ".repeat(indent), styles.unselected_option.render(&key)),
        };
        join_horizontal(Position::Start, &[&left, &text])
    }

    fn check_row(&self, choice: &Choice<T>, under_cursor: bool) -> String {
        let styles = self.look.styles();
        let selector = styles.multi_select_selector.to_string();
        let left = match under_cursor {
            true => selector,
            false => " ".repeat(width(&selector)),
        };
        let (prefix, text) = match choice.selected {
            true => (&styles.selected_prefix, &styles.selected_option),
            false => (&styles.unselected_prefix, &styles.unselected_option),
        };
        join_horizontal(
            Position::Start,
            &[&left, &prefix.to_string(), &text.render(&choice.key)],
        )
    }

    /// All rows. Blank lines stand for choices that the filter hides.
    pub fn rows_view(&self) -> String {
        let last = self.choices.len().saturating_sub(1);
        let mut out = String::new();
        for (row, &index) in self.shown.iter().enumerate() {
            out.push_str(&self.row_view(row, index));
            if row < last {
                out.push('\n');
            }
        }
        out.push_str(&"\n".repeat(last.saturating_sub(self.shown.len())));
        out
    }

    /// The whole field in its frame.
    pub fn view(&mut self) -> String {
        let rows = self.rows_view();
        self.viewport.set_content(&rows);
        let mut parts = Vec::new();
        if !self.title.is_empty() {
            parts.push(self.title_view());
        }
        if !self.description.is_empty() {
            parts.push(self.description_view());
        }
        parts.push(self.viewport.view());
        self.look
            .styles()
            .base
            .clone()
            .width(self.width)
            .height(self.height)
            .render(&parts.join("\n"))
    }
}
