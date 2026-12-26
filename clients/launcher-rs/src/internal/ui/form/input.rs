//! A question answered with one line of text.

use std::io::{self, Write};

use super::keymap::Moves;
use super::{
    Answers, Appearance, EchoMode, Field, FieldPosition, KeyMap, Theme, Value, accessible,
    wrap_words,
};
use crate::internal::ui::style::width;
use crate::internal::ui::tea::{Cmd, Msg};
use crate::internal::ui::widget::binding::Binding;
use crate::internal::ui::widget::text_input::TextInput;

type Check = Box<dyn Fn(&str) -> Result<(), String>>;

pub struct Input {
    value: Value<String>,
    title: String,
    description: String,
    text: TextInput,
    validate: Check,
    error: Option<String>,
    width: i64,
    height: i64,
    look: Appearance,
    keys: Moves,
}

impl Default for Input {
    fn default() -> Self {
        Self::new()
    }
}

impl Input {
    pub fn new() -> Self {
        Input {
            value: Value::default(),
            title: String::new(),
            description: String::new(),
            text: TextInput::default(),
            validate: Box::new(|_| Ok(())),
            error: None,
            width: 0,
            height: 0,
            look: Appearance::default(),
            keys: Moves::default(),
        }
    }

    /// Starts with the text that `value` has now.
    pub fn value(mut self, value: &Value<String>) -> Self {
        self.value = value.clone();
        self.text.set_value(&value.get());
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

    pub fn placeholder(mut self, placeholder: &str) -> Self {
        self.text.placeholder = placeholder.to_string();
        self
    }

    pub fn echo_mode(mut self, mode: EchoMode) -> Self {
        self.text.echo = mode;
        self
    }

    pub fn validate(mut self, check: impl Fn(&str) -> Result<(), String> + 'static) -> Self {
        self.validate = Box::new(check);
        self
    }

    fn store(&self) {
        self.value.set(self.text.value());
    }
}

impl Field for Input {
    fn init(&mut self) -> Cmd {
        self.text.blur();
        Cmd::None
    }

    fn update(&mut self, msg: &Msg) -> Cmd {
        if *msg == Msg::UpdateField {
            return Cmd::None;
        }
        let mut commands = Vec::new();
        if let Msg::Key(key) = msg {
            self.error = None;
            if self.keys.prev.matches(key) {
                commands.push(Cmd::Send(Msg::PrevField));
            } else if self.keys.next.matches(key) || self.keys.submit.matches(key) {
                self.error = (self.validate)(&self.text.value()).err();
                if self.error.is_some() {
                    return Cmd::None;
                }
                commands.push(Cmd::Send(Msg::NextField));
            }
        }
        commands.push(self.text.update(msg));
        self.store();
        Cmd::Batch(commands)
    }

    fn view(&mut self) -> String {
        let styles = self.look.styles();
        let width = self.width - styles.base.horizontal_frame_size();
        self.text
            .set_styles(styles.input.clone(), styles.input_cursor.get_foreground());
        let mut out = String::new();
        for (text, style) in [
            (&self.title, &styles.title),
            (&self.description, &styles.description),
        ] {
            if !text.is_empty() {
                out.push_str(&style.render(&wrap_words(text, width)));
                out.push('\n');
            }
        }
        out.push_str(&self.text.view());
        styles
            .base
            .clone()
            .width(self.width)
            .height(self.height)
            .render(&out)
    }

    fn focus(&mut self) -> Cmd {
        self.look.focused = true;
        self.text.focus()
    }

    fn blur(&mut self) {
        self.look.focused = false;
        self.store();
        self.text.blur();
        self.error = (self.validate)(&self.value.get()).err();
    }

    fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    fn key_binds(&mut self) -> Vec<Binding> {
        let keys = &self.keys;
        vec![keys.prev.clone(), keys.submit.clone(), keys.next.clone()]
    }

    fn run_accessible(&mut self, out: &mut dyn Write, answers: &mut Answers) -> io::Result<()> {
        let hidden = self.text.echo != EchoMode::Normal;
        let title = match (self.title.as_str(), hidden) {
            ("", false) => "Input:",
            ("", true) => "Password:",
            (title, _) => title,
        };
        let prompt = self
            .look
            .styles()
            .title
            .clone()
            .padding_right(1)
            .render(title);
        let answer = if hidden {
            accessible::prompt_password(out, answers, &prompt, &self.validate)?
        } else {
            let default = self.value.get();
            accessible::prompt_string(out, answers, &prompt, &default, &self.validate)?
        };
        self.value.set(answer);
        Ok(())
    }

    fn set_theme(&mut self, theme: &Theme) {
        self.look.set_theme(theme);
    }

    fn set_keymap(&mut self, keymap: &KeyMap) {
        self.keys = keymap.input.clone();
    }

    fn set_width(&mut self, columns: i64) {
        self.width = columns;
        let frame = self.look.styles().base.horizontal_frame_size();
        let prompt = self.text.focused_styles.prompt.render(&self.text.prompt);
        self.text.width = columns - frame - width(&prompt) as i64 - 1;
    }

    fn set_height(&mut self, height: i64) {
        self.height = height;
    }

    fn set_position(&mut self, position: FieldPosition) {
        self.keys.set_position(position);
    }
}
