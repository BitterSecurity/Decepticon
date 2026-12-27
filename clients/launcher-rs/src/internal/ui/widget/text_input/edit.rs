//! Editing keys of a text field.

use super::{EchoMode, TextInput};
use crate::internal::ui::tea::Key;

#[derive(Clone, Copy, Debug)]
pub enum Action {
    DeleteWordBackward,
    DeleteBackward,
    WordBackward,
    Backward,
    WordForward,
    Forward,
    LineStart,
    LineEnd,
    DeleteForward,
    DeleteAfter,
    DeleteBefore,
    DeleteWordForward,
    /// A key that selects suggestions, of which these fields have none.
    Nothing,
}

const ACTIONS: [(Action, &[&str]); 13] = [
    (Action::DeleteWordBackward, &["alt+backspace", "ctrl+w"]),
    (Action::DeleteBackward, &["backspace", "ctrl+h"]),
    (Action::WordBackward, &["alt+left", "ctrl+left", "alt+b"]),
    (Action::Backward, &["left", "ctrl+b"]),
    (Action::WordForward, &["alt+right", "ctrl+right", "alt+f"]),
    (Action::Forward, &["right", "ctrl+f"]),
    (Action::LineStart, &["home", "ctrl+a"]),
    (Action::DeleteForward, &["delete", "ctrl+d"]),
    (Action::LineEnd, &["end", "ctrl+e"]),
    (Action::DeleteAfter, &["ctrl+k"]),
    (Action::DeleteBefore, &["ctrl+u"]),
    (Action::DeleteWordForward, &["alt+delete", "alt+d"]),
    (Action::Nothing, &["down", "ctrl+n", "up", "ctrl+p"]),
];

pub fn action(key: &Key) -> Option<Action> {
    ACTIONS
        .iter()
        .find(|(_, names)| names.contains(&key.name()))
        .map(|(action, _)| *action)
}

/// Makes text fit on one line: tabs and line ends become spaces, other control
/// characters go away.
pub fn sanitize(text: &str) -> Vec<char> {
    text.chars()
        .filter_map(|c| match c {
            '\r' | '\n' | '\t' => Some(' '),
            char::REPLACEMENT_CHARACTER => None,
            c if c.is_control() => None,
            c => Some(c),
        })
        .collect()
}

impl TextInput {
    pub(super) fn insert(&mut self, text: &str) {
        let added = sanitize(text);
        let mut value = self.value.clone();
        value.splice(self.position..self.position, added.iter().copied());
        self.position += added.len();
        self.replace(value);
    }

    pub(super) fn edit(&mut self, action: Action) {
        match action {
            Action::DeleteWordBackward => self.delete_word_backward(),
            Action::DeleteBackward => {
                if self.position > 0 {
                    self.value.remove(self.position - 1);
                    self.move_to(self.position - 1);
                }
            }
            Action::WordBackward => self.word_backward(),
            Action::Backward => self.move_to(self.position.saturating_sub(1)),
            Action::WordForward => self.word_forward(),
            Action::Forward => self.move_to(self.position + 1),
            Action::LineStart => self.move_to(0),
            Action::LineEnd => self.move_to(self.value.len()),
            Action::DeleteForward => {
                if self.position < self.value.len() {
                    self.value.remove(self.position);
                }
            }
            Action::DeleteAfter => {
                self.value.truncate(self.position);
                self.move_to(self.value.len());
            }
            Action::DeleteBefore => self.delete_before(),
            Action::DeleteWordForward => self.delete_word_forward(),
            Action::Nothing => {}
        }
    }

    fn delete_before(&mut self) {
        self.value.drain(..self.position);
        self.first = 0;
        self.move_to(0);
    }

    /// Whether the character at `index` is a space; nothing is there past the
    /// end.
    fn is_space(&self, index: usize) -> Option<bool> {
        self.value.get(index).map(|c| c.is_whitespace())
    }

    /// Hidden text does not show where its words end, so word keys act on the
    /// whole line.
    fn hides_words(&self) -> bool {
        self.echo != EchoMode::Normal
    }

    fn delete_word_backward(&mut self) {
        if self.position == 0 {
            return;
        }
        if self.hides_words() {
            self.delete_before();
            return;
        }
        let end = self.position;
        self.move_to(end - 1);
        while self.position > 0 && self.is_space(self.position) == Some(true) {
            self.move_to(self.position - 1);
        }
        while self.position > 0 {
            if self.is_space(self.position) == Some(true) {
                self.move_to(self.position + 1);
                break;
            }
            self.move_to(self.position - 1);
        }
        self.value.drain(self.position..end);
    }

    fn delete_word_forward(&mut self) {
        if self.position >= self.value.len() {
            return;
        }
        if self.hides_words() {
            self.edit(Action::DeleteAfter);
            return;
        }
        let start = self.position;
        self.move_to(start + 1);
        while self.is_space(self.position) == Some(true) {
            self.move_to(self.position + 1);
        }
        while self.is_space(self.position) == Some(false) {
            self.move_to(self.position + 1);
        }
        self.value.drain(start..self.position);
        self.move_to(start);
    }

    fn word_backward(&mut self) {
        if self.hides_words() {
            self.move_to(0);
            return;
        }
        while self.position > 0 && self.is_space(self.position - 1) == Some(true) {
            self.move_to(self.position - 1);
        }
        while self.position > 0 && self.is_space(self.position - 1) == Some(false) {
            self.move_to(self.position - 1);
        }
    }

    fn word_forward(&mut self) {
        if self.hides_words() {
            self.move_to(self.value.len());
            return;
        }
        while self.is_space(self.position) == Some(true) {
            self.move_to(self.position + 1);
        }
        while self.is_space(self.position) == Some(false) {
            self.move_to(self.position + 1);
        }
    }
}
