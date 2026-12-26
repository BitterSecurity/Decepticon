//! A one-line text field with a cursor.

mod cursor;
mod edit;

pub use cursor::Cursor;

use crate::internal::ui::ansi::{Color, char_width, string_width};
use crate::internal::ui::style::{Style, width};
use crate::internal::ui::tea::{Cmd, Key, Msg};

const ECHO_CHARACTER: &str = "*";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EchoMode {
    #[default]
    Normal,
    Password,
    None,
}

#[derive(Clone, Debug)]
pub struct StateStyles {
    pub prompt: Style,
    pub text: Style,
    pub placeholder: Style,
}

#[derive(Clone, Debug)]
pub struct TextInput {
    pub prompt: String,
    pub placeholder: String,
    pub echo: EchoMode,
    /// Columns for the text; zero means unlimited.
    pub width: i64,
    pub focused_styles: StateStyles,
    blurred_styles: StateStyles,
    cursor: Cursor,
    value: Vec<char>,
    focused: bool,
    position: usize,
    /// The part of the value that is shown.
    first: usize,
    last: usize,
}

impl Default for TextInput {
    fn default() -> Self {
        let blurred = StateStyles {
            prompt: Style::new().foreground("7"),
            text: Style::new().foreground("7"),
            placeholder: Style::new().foreground("240"),
        };
        TextInput {
            prompt: "> ".to_string(),
            placeholder: String::new(),
            echo: EchoMode::Normal,
            width: 0,
            focused_styles: StateStyles {
                text: Style::new(),
                ..blurred.clone()
            },
            blurred_styles: blurred,
            cursor: Cursor::new(Color::parse("7")),
            value: Vec::new(),
            focused: false,
            position: 0,
            first: 0,
            last: 0,
        }
    }
}

impl TextInput {
    pub fn value(&self) -> String {
        self.value.iter().collect()
    }

    pub fn set_value(&mut self, value: &str) {
        self.replace(edit::sanitize(value));
    }

    fn replace(&mut self, value: Vec<char>) {
        let was_empty = self.value.is_empty();
        self.value = value;
        if (self.position == 0 && was_empty) || self.position > self.value.len() {
            self.position = self.value.len();
        }
        self.scroll_to_cursor();
    }

    fn move_to(&mut self, position: usize) {
        self.position = position.min(self.value.len());
        self.scroll_to_cursor();
    }

    pub fn focus(&mut self) -> Cmd {
        self.focused = true;
        self.cursor.focus()
    }

    pub fn blur(&mut self) {
        self.focused = false;
        self.cursor.blur();
    }

    /// Applies new colours. This also shows a cursor that has just blinked off.
    pub fn set_styles(&mut self, focused: StateStyles, cursor: Option<Color>) {
        self.focused_styles = focused;
        self.cursor.restyle(cursor);
    }

    pub fn update(&mut self, msg: &Msg) -> Cmd {
        if !self.focused {
            return Cmd::None;
        }
        let before = self.position;
        match msg {
            Msg::Key(key) => {
                if key.name() == "ctrl+v" {
                    return Cmd::ReadClipboard;
                }
                self.press(key);
            }
            Msg::Paste(text) | Msg::Clipboard(text) => self.insert(text),
            _ => {}
        }
        let mut commands = vec![self.cursor.update(msg)];
        if before != self.position {
            commands.push(self.cursor.show());
        }
        self.scroll_to_cursor();
        Cmd::Batch(commands)
    }

    /// Chooses the part of a too long value that contains the cursor.
    fn scroll_to_cursor(&mut self) {
        let text = self.value();
        if self.width <= 0 || string_width(&text) as i64 <= self.width {
            self.first = 0;
            self.last = self.value.len();
            return;
        }
        let limit = self.width as usize;
        self.last = self.last.min(self.value.len());
        if self.position < self.first {
            self.first = self.position;
            let mut columns = 0;
            let mut count = 0;
            for &c in &self.value[self.first..] {
                columns += char_width(c);
                if columns > limit + 1 {
                    break;
                }
                count += 1;
                if columns > limit {
                    break;
                }
            }
            self.last = self.first + count;
        } else if self.position >= self.last {
            self.last = self.position;
            let mut columns = 0;
            let mut index = self.last.saturating_sub(1);
            while index > 0 && columns < limit {
                columns += char_width(self.value[index]);
                if columns <= limit {
                    index -= 1;
                }
            }
            self.first = index + usize::from(self.last > 0);
        }
    }

    fn echoed(&self, chars: &[char]) -> String {
        let text: String = chars.iter().collect();
        match self.echo {
            EchoMode::Normal => text,
            EchoMode::Password => ECHO_CHARACTER.repeat(string_width(&text)),
            EchoMode::None => String::new(),
        }
    }

    fn styles(&self) -> &StateStyles {
        if self.focused {
            &self.focused_styles
        } else {
            &self.blurred_styles
        }
    }

    pub fn view(&self) -> String {
        if self.value.is_empty() && !self.placeholder.is_empty() {
            return self.placeholder_view();
        }
        let text_style = self.styles().text.clone().inline(true);
        let shown = &self.value[self.first..self.last];
        let position = self.position.saturating_sub(self.first).min(shown.len());
        let (before, after) = shown.split_at(position);

        let mut out = self.styles().prompt.render(&self.prompt);
        out.push_str(&text_style.render(&self.echoed(before)));
        match after {
            [] => out.push_str(&self.cursor.view(" ", &Style::new())),
            [under, rest @ ..] => {
                let under = self.echoed(&[*under]);
                out.push_str(&self.cursor.view(&under, &Style::new()));
                out.push_str(&text_style.render(&self.echoed(rest)));
            }
        }
        let columns = string_width(&shown.iter().collect::<String>()) as i64;
        if self.width > 0 && columns <= self.width {
            let mut padding = self.width - columns;
            // The cursor takes a column of its own only after the last character.
            padding += i64::from(!after.is_empty());
            out.push_str(&text_style.render(&" ".repeat(padding as usize)));
        }
        out
    }

    fn placeholder_view(&self) -> String {
        let styles = self.styles();
        let columns = usize::try_from(self.width).unwrap_or(0);
        let mut chars: Vec<char> = self.placeholder.chars().take(columns + 1).collect();
        chars.resize(columns + 1, '\0');

        let mut out = styles.prompt.render(&self.prompt);
        out.push_str(
            &self
                .cursor
                .view(&chars[..1].iter().collect::<String>(), &styles.placeholder),
        );
        if columns == 0 {
            return out;
        }
        let wanted = width(&self.placeholder);
        let shown = wanted.clamp(1, columns + 1);
        let rest: String = chars[1..shown].iter().collect();
        out.push_str(&styles.placeholder.render(&rest));
        let blank = " ".repeat((columns + 1).saturating_sub(wanted));
        out.push_str(&styles.placeholder.render(&blank));
        out
    }

    fn press(&mut self, key: &Key) {
        match edit::action(key) {
            Some(action) => self.edit(action),
            None => self.insert(&key.text),
        }
    }
}
