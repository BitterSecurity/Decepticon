//! The one-line answer field, with the behavior of @inkjs/ui's `TextInput`.

use crate::components::plain;
use crate::terminal::Key;
use crate::ui::Text;

const PLACEHOLDER: (&str, &str) = ("T", "ype your answer");

/// Edits by UTF-16 unit, as the original does.
#[derive(Debug, Default)]
pub struct TextInput {
    value: Vec<u16>,
    cursor: usize,
}

impl TextInput {
    /// Returns the value on Enter.
    pub fn key(&mut self, input: &str, key: Key) -> Option<String> {
        if key.up || key.down || key.tab || (key.ctrl && input == "c") {
            return None;
        }
        if key.enter {
            return Some(String::from_utf16_lossy(&self.value));
        }
        if key.left {
            self.cursor = self.cursor.saturating_sub(1);
        } else if key.right {
            self.cursor = (self.cursor + 1).min(self.value.len());
        } else if key.backspace || key.delete {
            self.cursor = self.cursor.saturating_sub(1);
            if self.cursor < self.value.len() {
                self.value.remove(self.cursor);
            }
        } else {
            let text: Vec<u16> = input.encode_utf16().collect();
            let end = self.cursor + text.len();
            self.value.splice(self.cursor..self.cursor, text);
            self.cursor = end;
        }
        None
    }

    pub fn node(&self) -> Text {
        if self.value.is_empty() {
            let (first, rest) = PLACEHOLDER;
            return plain(crate::ui::text(first).inverse()).span(crate::ui::text(rest).dim());
        }
        let mut node = plain("");
        // The original compares a character count with a UTF-16 position.
        for (index, unit) in char::decode_utf16(self.value.iter().copied()).enumerate() {
            let text = unit.unwrap_or(char::REPLACEMENT_CHARACTER).to_string();
            node = if index == self.cursor {
                node.span(crate::ui::text(text).inverse())
            } else {
                node.span(text)
            };
        }
        if self.cursor == self.value.len() {
            node = node.span(crate::ui::text(" ").inverse());
        }
        node
    }
}
