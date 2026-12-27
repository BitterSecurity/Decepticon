//! What each key does in the prompt.

use super::completion::completed_input;
use super::cursor::{
    delete_at_cursor, is_forward_delete, line_end, line_start, next_grapheme, previous_grapheme,
    vertical_cursor,
};
use super::words::{next_word, previous_word};
use super::{Action, Composer, Search};
use crate::js;
use crate::terminal::Key;
use crate::utils::terminal_text::terminal_text;

const SHIFT_ENTER: &str = "\u{1b}[27;2;13~";

/// One key press: its text, its meaning and the bytes it came from.
#[derive(Clone, Copy, Debug)]
pub struct Press<'a> {
    pub input: &'a str,
    pub key: Key,
    pub raw: &'a str,
}

impl Press<'_> {
    fn ctrl(&self, letter: &str) -> bool {
        self.key.ctrl && self.input == letter
    }

    fn meta(&self, letter: &str) -> bool {
        self.key.meta && self.input == letter
    }

    fn is_newline(&self) -> bool {
        let Self { input, key, raw } = self;
        *input == SHIFT_ENTER
            || (*input == &SHIFT_ENTER[1..] && *raw == SHIFT_ENTER)
            || self.ctrl("j")
            || ((key.meta || key.shift) && key.enter)
    }

    fn is_forward_delete(&self) -> bool {
        self.key.delete && is_forward_delete(self.raw)
    }
}

fn is_erase(ch: char) -> bool {
    matches!(ch, '\u{8}' | '\u{7f}')
}

fn unix_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

impl Composer {
    pub fn key(&mut self, press: Press<'_>) -> Option<Action> {
        self.change(|composer| composer.press(press))
    }

    fn press(&mut self, press: Press<'_>) -> Option<Action> {
        if !press.key.up && !press.key.down {
            self.recalled = false;
        }
        if self.pasting(press) {
            return None;
        }
        if press.input.len() > 1 && press.input.contains(is_erase) {
            return self.mixed(press);
        }
        if self.search.is_some() {
            self.search_key(press);
            return None;
        }
        if self.help_key(press) || self.shortcut(press) {
            return None;
        }
        if press.ctrl("g") {
            return Some(Action::OpenEditor);
        }
        if self.newline(press) || self.menu(press) {
            return None;
        }
        if press.key.enter {
            return self.submit();
        }
        if !(self.movement(press) || self.cutting(press) || self.deletion(press)) {
            self.typing(press);
        }
        None
    }

    /// Collect everything between the bracketed paste markers.
    fn pasting(&mut self, press: Press<'_>) -> bool {
        match press.input {
            "[200~" => self.paste = Some(String::new()),
            "[201~" => {
                if let Some(text) = self.paste.take() {
                    self.draft.insert(&terminal_text(&unix_newlines(&text)));
                }
            }
            input => {
                let Some(paste) = &mut self.paste else {
                    return false;
                };
                let newline = press.key.enter || press.ctrl("j");
                paste.push_str(if newline { "\n" } else { input });
            }
        }
        true
    }

    /// Text and Backspace that arrived in one read.
    fn mixed(&mut self, press: Press<'_>) -> Option<Action> {
        let mut rest = press.input;
        while let Some(first) = rest.chars().next() {
            let erase = is_erase(first);
            let end = if erase {
                first.len_utf8()
            } else {
                rest.find(is_erase).unwrap_or(rest.len())
            };
            let (part, tail) = rest.split_at(end);
            let press = if erase {
                let key = Key {
                    backspace: true,
                    delete: false,
                    ..press.key
                };
                Press {
                    input: "",
                    key,
                    ..press
                }
            } else {
                Press {
                    input: part,
                    ..press
                }
            };
            // A single letter or erase never submits.
            self.press(press);
            rest = tail;
        }
        None
    }

    fn search_key(&mut self, press: Press<'_>) {
        let Press { input, key, .. } = press;
        let found = self.matches().len();
        let Some(search) = &mut self.search else {
            return;
        };
        if key.escape || press.ctrl("c") {
            self.search = None;
        } else if key.enter {
            let index = search.index;
            let entry = self.matches().get(index).map(|entry| (*entry).clone());
            if let Some(entry) = entry {
                self.draft.replace(entry);
            }
            self.search = None;
        } else if press.ctrl("r") || key.down {
            search.index = (search.index + 1).min(found.saturating_sub(1));
        } else if key.up {
            search.index = search.index.saturating_sub(1);
        } else {
            if key.backspace || key.delete {
                let end = previous_grapheme(&search.query, search.query.len());
                search.query.truncate(end);
            } else if !key.ctrl && !key.meta {
                search.query.push_str(input);
            }
            search.index = 0;
        }
    }

    /// `?` in an empty prompt toggles the help; other keys close it and count.
    fn help_key(&mut self, press: Press<'_>) -> bool {
        let Press { input, key, .. } = press;
        if self.help {
            self.help = false;
            return input == "?" || key.escape || key.enter || press.ctrl("c");
        }
        self.help = input == "?" && self.draft.text().is_empty() && !key.ctrl && !key.meta;
        self.help
    }

    fn shortcut(&mut self, press: Press<'_>) -> bool {
        if press.ctrl("r") {
            self.search = Some(Search::default());
        } else if press.ctrl("c") && !self.choices().is_empty() {
            self.draft.replace(String::new());
        } else if press.input == "\u{1f}" || press.ctrl("_") || press.ctrl("/") {
            self.draft.undo();
        } else if press.ctrl("y") {
            let killed = self.killed.clone();
            self.draft.insert(&killed);
        } else {
            return false;
        }
        true
    }

    fn newline(&mut self, press: Press<'_>) -> bool {
        let cursor = self.draft.cursor();
        if press.is_newline() {
            self.draft.insert("\n");
        } else if press.key.enter && self.draft.text()[..cursor].ends_with('\\') {
            self.draft.splice(cursor - 1, cursor, "\n");
        } else {
            return false;
        }
        true
    }

    /// Escape, Tab and the arrows, which act on the menu when it is open.
    fn menu(&mut self, press: Press<'_>) -> bool {
        let key = press.key;
        if key.escape {
            self.dismissed = true;
        } else if key.tab {
            let choices = self.choices();
            let exact = choices
                .iter()
                .find(|choice| choice.value == self.draft.text());
            if let Some(choice) = exact.or_else(|| choices.get(self.selected)) {
                self.draft.replace(choice.accepted());
            }
        } else if key.up || key.down {
            self.vertical(key.up);
        } else {
            return false;
        }
        true
    }

    fn vertical(&mut self, up: bool) {
        let count = self.choices().len();
        if count > 0 {
            let step = if up { count - 1 } else { 1 };
            self.selected = (self.selected + step) % count;
        } else if let Some(cursor) = vertical_cursor(self.draft.text(), self.draft.cursor(), up) {
            self.draft.move_to(cursor);
        } else {
            self.recalled = true;
            self.draft.recall(up);
        }
    }

    fn submit(&mut self) -> Option<Action> {
        let text = completed_input(self.draft.text(), &self.choices(), self.selected);
        if js::trim(&text).is_empty() {
            return None;
        }
        self.draft.remember(&text);
        Some(Action::Submit(text))
    }

    fn movement(&mut self, press: Press<'_>) -> bool {
        let key = press.key;
        let (text, cursor) = (self.draft.text(), self.draft.cursor());
        let by_word = key.ctrl || key.meta;
        let target = if (by_word && key.left) || press.meta("b") {
            previous_word(text, cursor)
        } else if (by_word && key.right) || press.meta("f") {
            next_word(text, cursor)
        } else if key.left || press.ctrl("b") {
            previous_grapheme(text, cursor)
        } else if key.right || press.ctrl("f") {
            next_grapheme(text, cursor)
        } else if key.home || press.ctrl("a") {
            line_start(text, cursor)
        } else if key.end || press.ctrl("e") {
            line_end(text, cursor)
        } else {
            return false;
        };
        self.draft.move_to(target);
        true
    }

    /// Deletions that Ctrl+Y brings back.
    fn cutting(&mut self, press: Press<'_>) -> bool {
        let Some((start, end)) = self.cut_range(press) else {
            return false;
        };
        if start < end {
            self.killed = self.draft.cut(start, end);
        }
        true
    }

    fn cut_range(&self, press: Press<'_>) -> Option<(usize, usize)> {
        let key = press.key;
        let (text, cursor) = (self.draft.text(), self.draft.cursor());
        let erases_word = (key.ctrl || key.meta) && (key.backspace || key.delete);
        if press.meta("d") || (erases_word && press.is_forward_delete()) {
            return Some((cursor, next_word(text, cursor)));
        }
        if erases_word {
            return Some((previous_word(text, cursor), cursor));
        }
        if !key.ctrl {
            return None;
        }
        match press.input {
            "u" => {
                let start = line_start(text, cursor);
                // At the start of a line, join it to the one above.
                let joins = usize::from(start == cursor && cursor > 0);
                Some((start - joins, cursor))
            }
            "k" => {
                let end = line_end(text, cursor);
                let joins = usize::from(end == cursor && end < text.len());
                Some((cursor, end + joins))
            }
            "w" => {
                let before = js::trim_end(&text[..cursor]);
                let word = before.char_indices().rev();
                let start = word
                    .take_while(|(_, ch)| !js::is_space(*ch))
                    .last()
                    .map_or(cursor, |(start, _)| start);
                Some((start, cursor))
            }
            _ => None,
        }
    }

    fn deletion(&mut self, press: Press<'_>) -> bool {
        let key = press.key;
        if !(key.delete || key.backspace || press.ctrl("d")) {
            return false;
        }
        let forward = press.is_forward_delete() || press.ctrl("d");
        let (text, cursor) = delete_at_cursor(self.draft.text(), self.draft.cursor(), forward);
        self.draft.replace(text);
        self.draft.move_to(cursor);
        true
    }

    fn typing(&mut self, press: Press<'_>) {
        if press.key.ctrl || press.key.meta || press.input.is_empty() {
            return;
        }
        let text = press
            .input
            .replace("\u{1b}[200~", "")
            .replace("\u{1b}[201~", "");
        self.draft.insert(&unix_newlines(&text));
    }
}
