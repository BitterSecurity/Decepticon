//! A yes or no question.

use std::io::{self, Write};

use super::keymap::ConfirmKeys;
use super::{
    Answers, Appearance, Field, FieldPosition, KeyMap, Theme, Validator, Value, accessible,
    wrap_words,
};
use crate::internal::ui::style::{Position, Style, join_horizontal, width};
use crate::internal::ui::tea::{Cmd, Msg};
use crate::internal::ui::widget::binding::Binding;

pub struct Confirm {
    value: Value<bool>,
    title: String,
    description: String,
    affirmative: String,
    negative: String,
    validate: Validator<bool>,
    error: Option<String>,
    width: i64,
    height: i64,
    look: Appearance,
    keys: ConfirmKeys,
}

impl Default for Confirm {
    fn default() -> Self {
        Self::new()
    }
}

impl Confirm {
    pub fn new() -> Self {
        Confirm {
            value: Value::default(),
            title: String::new(),
            description: String::new(),
            affirmative: "Yes".to_string(),
            negative: "No".to_string(),
            validate: Box::new(|_| Ok(())),
            error: None,
            width: 0,
            height: 0,
            look: Appearance::default(),
            keys: ConfirmKeys::default(),
        }
    }

    pub fn value(mut self, value: &Value<bool>) -> Self {
        self.value = value.clone();
        self
    }

    pub fn title(mut self, title: &str) -> Self {
        self.title = title.to_string();
        self
    }

    pub fn description(mut self, description: &str) -> Self {
        self.description = description.to_string();
        self
    }

    pub fn affirmative(mut self, label: &str) -> Self {
        self.affirmative = label.to_string();
        self
    }

    /// An empty label leaves only the affirmative button.
    pub fn negative(mut self, label: &str) -> Self {
        self.negative = label.to_string();
        self
    }

    /// Runs when the focus leaves the field.
    pub fn validate(mut self, check: impl Fn(&bool) -> Result<(), String> + 'static) -> Self {
        self.validate = Box::new(check);
        self
    }

    /// Title, error mark and description above the buttons.
    fn header(&self) -> String {
        let styles = self.look.styles();
        let width = self.width - styles.base.horizontal_frame_size();
        let mut text = String::new();
        if !self.title.is_empty() {
            text.push_str(&styles.title.render(&wrap_words(&self.title, width)));
        }
        if self.error.is_some() {
            text.push_str(&styles.error_indicator.to_string());
        }
        if !self.description.is_empty() {
            let description = wrap_words(&self.description, width);
            text.push('\n');
            text.push_str(&styles.description.render(&description));
        }
        let empty = self.title.is_empty() && self.error.is_none() && self.description.is_empty();
        if !empty {
            text.push_str("\n\n");
        }
        text
    }

    fn buttons(&mut self) -> String {
        let styles = self.look.styles();
        self.keys.accept.help_key = "y".to_string();
        self.keys.accept.help_text = self.affirmative.clone();
        if self.negative.is_empty() {
            self.keys.reject.set_enabled(false);
            let button = styles.focused_button.render(&self.affirmative);
            return join_horizontal(Position::Center, &[&button, ""]);
        }
        self.keys.reject.help_key = "n".to_string();
        self.keys.reject.help_text = self.negative.clone();
        let (yes, no) = match self.value.get() {
            true => (&styles.focused_button, &styles.blurred_button),
            false => (&styles.blurred_button, &styles.focused_button),
        };
        join_horizontal(
            Position::Center,
            &[&yes.render(&self.affirmative), &no.render(&self.negative)],
        )
    }
}

impl Field for Confirm {
    fn update(&mut self, msg: &Msg) -> Cmd {
        let Msg::Key(key) = msg else {
            return Cmd::None;
        };
        self.error = None;
        let keys = &self.keys;
        if keys.toggle.matches(key) {
            if !self.negative.is_empty() {
                self.value.set(!self.value.get());
            }
        } else if keys.moves.prev.matches(key) {
            return Cmd::Send(Msg::PrevField);
        } else if keys.moves.next.matches(key) || keys.moves.submit.matches(key) {
            return Cmd::Send(Msg::NextField);
        } else if keys.accept.matches(key) || keys.reject.matches(key) {
            self.value.set(keys.accept.matches(key));
            return Cmd::Send(Msg::NextField);
        }
        Cmd::None
    }

    fn view(&mut self) -> String {
        let mut text = self.header();
        let buttons = self.buttons();
        let columns = width(&buttons).max(width(&text));
        let row = Style::new()
            .width(columns as i64)
            .align(Position::Center)
            .render(&buttons);
        text.push_str(&row);
        let base = self.look.styles().base.clone();
        base.width(self.width).height(self.height).render(&text)
    }

    fn focus(&mut self) -> Cmd {
        self.look.focused = true;
        Cmd::None
    }

    fn blur(&mut self) {
        self.look.focused = false;
        self.error = (self.validate)(&self.value.get()).err();
    }

    fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    fn key_binds(&mut self) -> Vec<Binding> {
        let keys = &self.keys;
        vec![
            keys.toggle.clone(),
            keys.moves.prev.clone(),
            keys.moves.submit.clone(),
            keys.moves.next.clone(),
            keys.accept.clone(),
            keys.reject.clone(),
        ]
    }

    fn run_accessible(&mut self, out: &mut dyn Write, answers: &mut Answers) -> io::Result<()> {
        let default = self.value.get();
        let title = match self.title.as_str() {
            "" => "Choose",
            title => title,
        };
        let choices = if default { "[Y/n]" } else { "[y/N]" };
        let style = self.look.styles().title.clone().padding_right(1);
        let prompt = style.render(&format!("{title} {choices}"));
        self.value
            .set(accessible::prompt_bool(out, answers, &prompt, default)?);
        Ok(())
    }

    fn set_theme(&mut self, theme: &Theme) {
        self.look.set_theme(theme);
    }

    fn set_keymap(&mut self, keymap: &KeyMap) {
        self.keys = keymap.confirm.clone();
    }

    fn set_width(&mut self, width: i64) {
        self.width = width;
    }

    fn set_height(&mut self, height: i64) {
        self.height = height;
    }

    fn set_position(&mut self, position: FieldPosition) {
        self.keys.moves.set_position(position);
    }
}
