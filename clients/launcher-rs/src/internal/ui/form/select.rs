//! A question answered with one of several options.

use std::io::{self, Write};

use super::keymap::{BrowseAction, SelectKeys};
use super::options::{Marks, Options};
use super::{Answers, Choice, Field, FieldPosition, KeyMap, Theme, Value, accessible};
use crate::internal::ui::style::{height, width};
use crate::internal::ui::tea::{Cmd, Key, Msg};
use crate::internal::ui::widget::binding::Binding;

pub struct Select<T> {
    value: Value<T>,
    /// Whether the caller gave the value, which then is the default answer.
    has_default: bool,
    list: Options<T>,
    keys: SelectKeys,
}

impl<T: Clone + Default + PartialEq> Default for Select<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Clone + Default + PartialEq> Select<T> {
    pub fn new() -> Self {
        Select {
            value: Value::default(),
            has_default: false,
            list: Options::new(Marks::Cursor),
            keys: SelectKeys::default(),
        }
    }

    /// Starts at the option that `value` has now.
    pub fn value(mut self, value: &Value<T>) -> Self {
        self.value = value.clone();
        self.has_default = true;
        let wanted = value.get();
        if let Some(index) = self.position(|choice| choice.value == wanted) {
            self.list.cursor = index;
        }
        self.store();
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
        self.move_to_default();
        self.resize();
        self.store();
        self
    }

    fn position(&self, matches: impl Fn(&Choice<T>) -> bool) -> Option<i64> {
        let index = self.list.choices.iter().position(matches)?;
        Some(index as i64)
    }

    fn move_to_default(&mut self) {
        let wanted = self.value.get();
        if let Some(index) = self.position(|choice| choice.value == wanted || choice.selected) {
            self.list.cursor = index;
        }
        self.list.show_cursor();
    }

    fn store(&self) {
        if let Some(index) = self.list.current() {
            self.value.set(self.list.choices[index].value.clone());
        }
    }

    fn resize(&mut self) {
        let list = &mut self.list;
        if list.height > 0 {
            list.viewport.height = (list.height - list.header_height()).max(1);
            list.show_cursor();
        } else {
            list.viewport.height = height(&list.rows_view()) as i64;
        }
        list.viewport.width = match list.width {
            1.. => list.width,
            _ => width(&list.rows_view()) as i64,
        };
    }

    /// Moves by one row and around the ends.
    fn step(&mut self, down: bool) {
        let list = &mut self.list;
        list.cursor += if down { 1 } else { -1 };
        if list.cursor < 0 {
            list.move_to_end(true);
        } else if list.cursor > list.last_row() {
            list.move_to_end(false);
        } else {
            list.show_cursor();
        }
        self.store();
    }

    fn browse(&mut self, key: &Key, action: BrowseAction) -> Option<Cmd> {
        if self.list.types(key, action) {
            return None;
        }
        let browse = &mut self.keys.browse;
        match action {
            BrowseAction::Filter => return Some(self.list.start_filter(browse)),
            BrowseAction::SetFilter => self.list.accept_filter(browse),
            BrowseAction::ClearFilter => self.list.clear_filter(browse),
            BrowseAction::Up => self.step(false),
            BrowseAction::Down => self.step(true),
            // Unlike the other moves, this one does not change the answer yet.
            BrowseAction::Bottom => self.list.move_to_end(true),
            BrowseAction::Top => {
                self.list.move_to_end(false);
                self.store();
            }
            BrowseAction::HalfPageUp | BrowseAction::HalfPageDown => {
                self.list
                    .move_half_page(action == BrowseAction::HalfPageDown);
                self.store();
            }
        }
        None
    }

    /// Leaves the field unless the filter matches nothing.
    fn leave(&mut self, msg: Msg) -> Option<Cmd> {
        if self.list.cursor > self.list.last_row() {
            return None;
        }
        if msg == Msg::NextField {
            self.list.set_filtering(false, &mut self.keys.browse);
        }
        self.store();
        Some(Cmd::Send(msg))
    }

    /// Returns a command when the key is dealt with completely.
    fn press(&mut self, key: &Key) -> Option<Cmd> {
        if let Some(action) = self.keys.browse.action(key) {
            return self.browse(key, action);
        }
        let moves = &self.keys.moves;
        if moves.prev.matches(key) {
            self.leave(Msg::PrevField)
        } else if moves.next.matches(key) || moves.submit.matches(key) {
            self.leave(Msg::NextField)
        } else {
            None
        }
    }
}

impl<T: Clone + Default + PartialEq> Field for Select<T> {
    fn update(&mut self, msg: &Msg) -> Cmd {
        self.resize();
        let command = match self.list.filtering {
            true => self.list.filter.update(msg),
            false => Cmd::None,
        };
        if let Msg::Key(key) = msg {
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
        self.list.look.focused = true;
        Cmd::None
    }

    fn blur(&mut self) {
        self.list.look.focused = false;
    }

    fn key_binds(&mut self) -> Vec<Binding> {
        let (moves, browse) = (&self.keys.moves, &self.keys.browse);
        vec![
            browse.up.clone(),
            browse.down.clone(),
            browse.filter.clone(),
            browse.set_filter.clone(),
            browse.clear_filter.clone(),
            moves.prev.clone(),
            moves.next.clone(),
            moves.submit.clone(),
        ]
    }

    fn run_accessible(&mut self, out: &mut dyn Write, answers: &mut Answers) -> io::Result<()> {
        let title = match self.list.title.as_str() {
            "" => "Select:",
            title => title,
        };
        let style = self.list.look.styles().title.clone().padding_right(1);
        writeln!(out, "{}", style.render(title))?;
        for (index, choice) in self.list.choices.iter().enumerate() {
            writeln!(out, "{}. {}", index + 1, choice.key)?;
        }
        let mut default = None;
        if self.has_default {
            self.move_to_default();
            default = Some(self.list.cursor + 1);
        }
        let count = self.list.choices.len() as i64;
        let prompt = match count {
            1 => "There is only one option available; enter the number 1:".to_string(),
            _ => format!("Enter a number between 1 and {count}: "),
        };
        let number = accessible::prompt_int(out, answers, &prompt, (1, count), default)?;
        // Input that ends after an invalid answer leaves no valid number.
        let choice = usize::try_from(number - 1)
            .ok()
            .and_then(|index| self.list.choices.get(index))
            .ok_or(io::ErrorKind::UnexpectedEof)?;
        self.value.set(choice.value.clone());
        Ok(())
    }

    fn set_theme(&mut self, theme: &Theme) {
        if self.list.set_theme(theme) {
            self.resize();
        }
    }

    fn set_keymap(&mut self, keymap: &KeyMap) {
        self.keys = keymap.select.clone();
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
