//! The prompt: a multiline draft with history, search and completion.

pub mod completion;
pub mod cursor;
pub mod draft;
pub mod editor;
pub mod keys;
pub mod pointer;
pub mod storage;
mod view;
pub mod words;

use std::rc::Rc;

use tokio::time::Instant;

use crate::commands::registry::commands;
use crate::error::Result;
use crate::host::Host;
use crate::ui::Slot;
use completion::{Completion, completions};
use draft::Draft;

/// What the screen must do after a key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Send the input. The screen decides whether it must wait.
    Submit(String),
    /// Open the draft in the user's editor, then call [`Composer::edited`].
    OpenEditor,
}

/// The incremental history search.
#[derive(Clone, Debug, Default)]
struct Search {
    query: String,
    index: usize,
}

pub struct Composer {
    host: Rc<Host>,
    engagement: String,
    pub draft: Draft,
    /// Highlighted menu entry.
    selected: usize,
    /// The menu was closed with Escape.
    dismissed: bool,
    /// The text was recalled, so it must not open the menu.
    recalled: bool,
    help: bool,
    killed: String,
    search: Option<Search>,
    paste: Option<String>,
    input_box: Slot,
    menu_box: Slot,
}

impl Composer {
    pub fn new(host: Rc<Host>, engagement: &str) -> Self {
        Self {
            draft: Draft::open(&host, engagement),
            host,
            engagement: engagement.into(),
            selected: 0,
            dismissed: false,
            recalled: false,
            help: false,
            killed: String::new(),
            search: None,
            paste: None,
            input_box: Slot::default(),
            menu_box: Slot::default(),
        }
    }

    pub fn engagement(&self) -> &str {
        &self.engagement
    }

    fn choices(&self) -> Vec<Completion> {
        if self.dismissed || self.recalled {
            Vec::new()
        } else {
            completions(&self.host, self.draft.text(), commands())
        }
    }

    /// Matching history entries, newest first.
    fn matches(&self) -> Vec<&String> {
        let Some(search) = &self.search else {
            return Vec::new();
        };
        let history = self.draft.history.iter().rev();
        history
            .filter(|item| item.contains(&search.query))
            .collect()
    }

    /// A menu, search or the help needs the keys that work elsewhere.
    pub fn is_modal(&self) -> bool {
        self.search.is_some() || self.help || !self.choices().is_empty()
    }

    /// Run a change, then reset the menu if the text is different.
    fn change<T>(&mut self, edit: impl FnOnce(&mut Self) -> T) -> T {
        let before = self.draft.text().to_owned();
        let result = edit(self);
        if self.draft.text() != before {
            self.selected = 0;
            self.dismissed = false;
        }
        result
    }

    pub fn clear(&mut self) {
        self.change(|composer| composer.draft.replace(String::new()));
    }

    /// Take over the text from the user's editor.
    pub fn edited(&mut self, result: Result<String>) {
        match result {
            Ok(text) => self.change(|composer| composer.draft.replace(text)),
            Err(error) => self.draft.error = error.message,
        }
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.draft.deadline()
    }

    pub fn tick(&mut self, now: Instant) {
        self.draft.tick(now);
    }
}

impl Drop for Composer {
    /// Unsent text is kept for the next time the prompt is shown.
    fn drop(&mut self) {
        if let Err(error) = self.draft.close() {
            eprintln!("Unable to save prompt draft: {error}");
        }
    }
}
