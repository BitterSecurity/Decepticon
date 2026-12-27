//! Text without a question.

use std::io::{self, Write};

use super::keymap::Moves;
use super::{Answers, Appearance, Field, FieldPosition, KeyMap, Theme, wrap_words};
use crate::internal::ui::tea::{Cmd, Msg};
use crate::internal::ui::widget::binding::Binding;

pub struct Note {
    title: String,
    description: String,
    skip: bool,
    width: i64,
    height: i64,
    look: Appearance,
    keys: Moves,
}

impl Default for Note {
    fn default() -> Self {
        Self::new()
    }
}

impl Note {
    pub fn new() -> Self {
        Note {
            title: String::new(),
            description: String::new(),
            skip: true,
            width: 0,
            height: 0,
            look: Appearance::default(),
            keys: Moves::default(),
        }
    }

    pub fn title(mut self, title: &str) -> Self {
        self.title = title.to_string();
        self
    }

    /// `_` switches italics, `*` bold and `` ` `` code on and off; `\` keeps
    /// the next character as it is.
    pub fn description(mut self, description: &str) -> Self {
        self.description = description.to_string();
        self
    }
}

impl Field for Note {
    fn update(&mut self, msg: &Msg) -> Cmd {
        match msg {
            Msg::Key(key) if self.keys.prev.matches(key) => Cmd::Send(Msg::PrevField),
            Msg::Key(_) => Cmd::Send(Msg::NextField),
            _ => Cmd::None,
        }
    }

    fn view(&mut self) -> String {
        let styles = self.look.styles();
        let width = self.width - styles.card.horizontal_frame_size();
        let mut text = String::new();
        if !self.title.is_empty() {
            text.push_str(&styles.note_title.render(&wrap_words(&self.title, width)));
        }
        if !self.description.is_empty() {
            let description = wrap_words(&render_markup(&self.description), width);
            text.push_str(&format!("\n{description}\n"));
        }
        styles
            .card
            .clone()
            .height(self.height)
            .width(self.width)
            .render(&text)
    }

    fn focus(&mut self) -> Cmd {
        self.look.focused = true;
        Cmd::None
    }

    fn blur(&mut self) {
        self.look.focused = false;
    }

    fn skip(&self) -> bool {
        self.skip
    }

    fn key_binds(&mut self) -> Vec<Binding> {
        let keys = &self.keys;
        vec![keys.prev.clone(), keys.submit.clone(), keys.next.clone()]
    }

    fn run_accessible(&mut self, out: &mut dyn Write, _answers: &mut Answers) -> io::Result<()> {
        if !self.title.is_empty() {
            writeln!(out, "{}", self.look.styles().title.render(&self.title))?;
        }
        if !self.description.is_empty() {
            writeln!(out, "{}", self.description)?;
        }
        Ok(())
    }

    fn set_theme(&mut self, theme: &Theme) {
        self.look.set_theme(theme);
    }

    fn set_keymap(&mut self, keymap: &KeyMap) {
        self.keys = keymap.note.clone();
    }

    fn set_width(&mut self, width: i64) {
        self.width = width;
    }

    fn set_height(&mut self, height: i64) {
        self.height = height;
    }

    fn set_position(&mut self, position: FieldPosition) {
        if position.is_only {
            self.skip = false;
        }
        self.keys.set_position(position);
    }
}

#[derive(Default)]
struct Markup {
    italic: bool,
    bold: bool,
    code: bool,
    escaped: bool,
}

fn render_markup(text: &str) -> String {
    let mut out = String::new();
    let mut state = Markup::default();
    for c in text.chars() {
        if state.escaped || state.code {
            // Go never looks for the end of code, so it runs to the end.
            out.push(c);
            state.escaped = false;
            continue;
        }
        match c {
            '\\' => state.escaped = true,
            '_' => {
                state.italic = !state.italic;
                out.push_str(if state.italic { "\x1b[3m" } else { "\x1b[23m" });
            }
            '*' => {
                state.bold = !state.bold;
                out.push_str(if state.bold { "\x1b[1m" } else { "\x1b[22m" });
            }
            '`' => {
                state.code = true;
                out.push_str("\x1b[0;37;40m ");
            }
            _ => out.push(c),
        }
    }
    out.push_str("\x1b[0m");
    out
}
