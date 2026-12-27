//! A question answered with any number of several options.

use std::io::{self, Write};

use super::keymap::{BrowseAction, MultiSelectKeys};
use super::options::{Marks, Options};
use super::{Answers, Choice, Field, FieldPosition, KeyMap, Theme, Value, accessible};
use crate::internal::ui::style::{height, width};
use crate::internal::ui::tea::{Cmd, Key, Msg};
use crate::internal::ui::widget::binding::Binding;

type Check<T> = Box<dyn Fn(&[T]) -> Result<(), String>>;

pub struct MultiSelect<T> {
    value: Value<Vec<T>>,
    list: Options<T>,
    filterable: bool,
    validate: Check<T>,
    keys: MultiSelectKeys,
}

impl<T: Clone + PartialEq> Default for MultiSelect<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Clone + PartialEq> MultiSelect<T> {
    pub fn new() -> Self {
        MultiSelect {
            value: Value::new(Vec::new()),
            list: Options::new(Marks::Checks),
            filterable: true,
            validate: Box::new(|_| Ok(())),
            keys: MultiSelectKeys::default(),
        }
    }

    /// Selects the options that `value` has now, besides those that are
    /// already selected.
    pub fn value(mut self, value: &Value<Vec<T>>) -> Self {
        self.value = value.clone();
        self.select_values();
        self
    }

    pub fn title(mut self, title: &str) -> Self {
        self.list.title = title.to_string();
        self
    }

    pub fn description(mut self, description: &str) -> Self {
        self.list.description = description.to_string();
        self
    }

    pub fn options(mut self, choices: Vec<Choice<T>>) -> Self {
        if choices.is_empty() {
            return self;
        }
        self.list.set_choices(choices);
        self.select_values();
        if let Some(index) = self.list.choices.iter().position(|c| c.selected) {
            self.list.cursor = index as i64;
            self.list.show_cursor();
        }
        self.resize();
        self
    }

    pub fn filterable(mut self, filterable: bool) -> Self {
        self.filterable = filterable;
        self
    }

    /// Lines of the field, title and description included. Longer lists
    /// scroll.
    pub fn height(mut self, height: i64) -> Self {
        self.set_height(height);
        self
    }

    pub fn validate(mut self, check: impl Fn(&[T]) -> Result<(), String> + 'static) -> Self {
        self.validate = Box::new(check);
        self
    }

    fn select_values(&mut self) {
        let values = self.value.get();
        for choice in &mut self.list.choices {
            choice.selected |= values.contains(&choice.value);
        }
    }

    fn store(&mut self) {
        let chosen = self.list.choices.iter().filter(|choice| choice.selected);
        self.value.set(chosen.map(|c| c.value.clone()).collect());
        self.list.error = (self.validate)(&self.value.get()).err();
    }

    fn resize(&mut self) {
        let list = &mut self.list;
        let rows = list.rows_view();
        let lines = match list.height {
            1.. => list.height,
            _ => height(&rows) as i64,
        };
        // Without a height, the last options scroll below a title, as in Go.
        list.viewport.height = lines.max(1) - list.header_height();
        list.viewport.width = match list.width {
            1.. => list.width,
            _ => width(&rows) as i64,
        };
    }

    fn set_filtering(&mut self, filtering: bool) {
        self.list.set_filtering(filtering, &mut self.keys.browse);
        let moves = &mut self.keys.moves;
        for binding in [&mut moves.next, &mut moves.submit, &mut moves.prev] {
            binding.set_enabled(!filtering);
        }
    }

    fn all_shown_selected(&self) -> bool {
        let list = &self.list;
        list.shown.iter().all(|&index| list.choices[index].selected)
    }

    /// Offers either to select all or to select none.
    fn update_all_keys(&mut self) {
        let none = !self.list.shown.is_empty() && self.all_shown_selected();
        self.keys.select_all.set_enabled(!none);
        self.keys.select_none.set_enabled(none);
    }

    fn browse(&mut self, key: &Key, action: BrowseAction) -> Option<Cmd> {
        if self.list.types(key, action) {
            return None;
        }
        let browse = &mut self.keys.browse;
        match action {
            BrowseAction::Filter => {
                let command = self.list.start_filter(browse);
                self.set_filtering(true);
                return Some(command);
            }
            BrowseAction::SetFilter => {
                self.list.accept_filter(browse);
                self.set_filtering(false);
            }
            BrowseAction::ClearFilter => {
                self.list.clear_filter(browse);
                self.set_filtering(false);
            }
            BrowseAction::Up => {
                self.list.cursor = (self.list.cursor - 1).max(0);
                self.list.show_cursor();
            }
            BrowseAction::Down => {
                self.list.cursor = (self.list.cursor + 1).min(self.list.last_row());
                self.list.show_cursor();
            }
            BrowseAction::Top | BrowseAction::Bottom => {
                self.list.move_to_end(action == BrowseAction::Bottom);
            }
            BrowseAction::HalfPageUp | BrowseAction::HalfPageDown => self
                .list
                .move_half_page(action == BrowseAction::HalfPageDown),
        }
        None
    }

    fn toggle(&mut self) {
        if let Some(index) = self.list.current() {
            let choice = &mut self.list.choices[index];
            choice.selected = !choice.selected;
        }
        self.update_all_keys();
        self.store();
    }

    fn toggle_all(&mut self) {
        let selected = !self.all_shown_selected();
        for &index in &self.list.shown {
            self.list.choices[index].selected = selected;
        }
        self.update_all_keys();
        self.store();
    }

    fn leave(&mut self, msg: Msg) -> Cmd {
        self.store();
        match self.list.error {
            Some(_) => Cmd::None,
            None => Cmd::Send(msg),
        }
    }

    /// Returns a command when the key is dealt with completely.
    fn press(&mut self, key: &Key) -> Option<Cmd> {
        if let Some(action) = self.keys.browse.action(key) {
            return self.browse(key, action);
        }
        let keys = &self.keys;
        if keys.toggle.matches(key) && !self.list.filtering {
            self.toggle();
        } else if keys.select_all.matches(key) || keys.select_none.matches(key) {
            self.toggle_all();
        } else if keys.moves.prev.matches(key) {
            return Some(self.leave(Msg::PrevField));
        } else if keys.moves.next.matches(key) || keys.moves.submit.matches(key) {
            return Some(self.leave(Msg::NextField));
        }
        None
    }

    fn print_options(&self, out: &mut dyn Write) -> io::Result<()> {
        let style = &self.list.look.styles().selected_option;
        for (index, choice) in self.list.choices.iter().enumerate() {
            let number = index + 1;
            if choice.selected {
                let line = format!("{number}. ✓ {}", choice.key);
                writeln!(out, "{}", style.render(&line))?;
            } else {
                writeln!(out, "{number}.   {}", choice.key)?;
            }
        }
        writeln!(out, "0.   Confirm selection")
    }
}

impl<T: Clone + PartialEq> Field for MultiSelect<T> {
    fn update(&mut self, msg: &Msg) -> Cmd {
        self.resize();
        let mut command = Cmd::None;
        if self.list.filtering {
            command = self.list.filter.update(msg);
            self.update_all_keys();
        }
        if let Msg::Key(key) = msg {
            self.list.error = None;
            if let Some(command) = self.press(key) {
                return command;
            }
            if self.list.filtering {
                self.list.apply_filter();
            }
            self.list.show_cursor();
        }
        command
    }

    fn view(&mut self) -> String {
        self.list.view()
    }

    fn focus(&mut self) -> Cmd {
        self.store();
        self.list.look.focused = true;
        Cmd::None
    }

    fn blur(&mut self) {
        self.store();
        self.list.look.focused = false;
    }

    fn error(&self) -> Option<&str> {
        self.list.error.as_deref()
    }

    fn key_binds(&mut self) -> Vec<Binding> {
        self.update_all_keys();
        let (moves, browse) = (&self.keys.moves, &self.keys.browse);
        let mut bindings = vec![&self.keys.toggle, &browse.up, &browse.down];
        if self.filterable {
            bindings.extend([&browse.filter, &browse.set_filter, &browse.clear_filter]);
        }
        bindings.extend([
            &moves.prev,
            &moves.submit,
            &moves.next,
            &self.keys.select_all,
            &self.keys.select_none,
        ]);
        bindings.into_iter().cloned().collect()
    }

    fn run_accessible(&mut self, out: &mut dyn Write, answers: &mut Answers) -> io::Result<()> {
        let title = match self.list.title.as_str() {
            "" => "Select:",
            title => title,
        };
        let style = self.list.look.styles().title.clone().padding_right(1);
        writeln!(out, "{}", style.render(title))?;
        let count = self.list.choices.len();
        writeln!(out, "Select up to {count} options.")?;
        let prompt = format!("Enter a number between 0 and {count}: ");
        loop {
            self.print_options(out)?;
            let range = (0, count as i64);
            let number = accessible::prompt_int(out, answers, &prompt, range, None)?;
            if number <= 0 {
                self.store();
                match &self.list.error {
                    None => return Ok(()),
                    Some(message) => writeln!(out, "{message}")?,
                }
                continue;
            }
            // Input that ends after an invalid answer leaves no valid number.
            let choice = usize::try_from(number - 1)
                .ok()
                .and_then(|index| self.list.choices.get_mut(index))
                .ok_or(io::ErrorKind::UnexpectedEof)?;
            choice.selected = !choice.selected;
            writeln!(out)?;
        }
    }

    fn set_theme(&mut self, theme: &Theme) {
        if self.list.set_theme(theme) {
            self.resize();
        }
    }

    fn set_keymap(&mut self, keymap: &KeyMap) {
        self.keys = keymap.multi_select.clone();
        if !self.filterable {
            self.keys.browse.filter.set_enabled(false);
        }
    }

    fn set_width(&mut self, width: i64) {
        self.list.width = width;
        self.resize();
    }

    fn set_height(&mut self, height: i64) {
        self.list.height = height;
        self.resize();
    }

    fn set_position(&mut self, position: FieldPosition) {
        if !self.list.filtering {
            self.keys.moves.set_position(position);
        }
    }
}
