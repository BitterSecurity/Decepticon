//! The text being written, with undo and input history.

use std::path::PathBuf;
use std::time::Duration;

use tokio::time::Instant;

use super::storage;
use crate::host::Host;

const MAX_HISTORY: usize = 200;
const MAX_UNDO: usize = 100;
const SAVE_DELAY: Duration = Duration::from_millis(200);

pub struct Draft {
    path: PathBuf,
    text: String,
    cursor: usize,
    edits: Vec<(String, usize)>,
    pub history: Vec<String>,
    /// Entry being shown; the history's length means the draft itself.
    position: usize,
    /// The draft while history is being shown.
    saved: String,
    pub error: String,
    save_at: Option<Instant>,
}

impl Draft {
    /// Load the draft saved for this engagement.
    pub fn open(host: &Host, engagement: &str) -> Self {
        let path = storage::composer_path(&host.env, engagement);
        let (memory, error) = match storage::load(&path) {
            Ok(memory) => (memory, String::new()),
            Err(error) => (storage::Memory::default(), error.message),
        };
        Self {
            path,
            cursor: memory.draft.len(),
            text: memory.draft,
            edits: Vec::new(),
            position: memory.history.len(),
            history: memory.history,
            saved: String::new(),
            error,
            save_at: Some(Instant::now() + SAVE_DELAY),
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn move_to(&mut self, cursor: usize) {
        self.cursor = cursor.min(self.text.len());
    }

    /// Replace the whole text and move to its end.
    pub fn replace(&mut self, text: String) {
        if text == self.text {
            self.cursor = text.len();
            return;
        }
        if self.edits.len() == MAX_UNDO {
            self.edits.remove(0);
        }
        let cursor = std::mem::replace(&mut self.cursor, text.len());
        let before = std::mem::replace(&mut self.text, text);
        self.edits.push((before, cursor));
        self.save_at = Some(Instant::now() + SAVE_DELAY);
    }

    pub fn insert(&mut self, text: &str) {
        self.splice(self.cursor, self.cursor, text);
    }

    /// Remove a range and return it.
    pub fn cut(&mut self, start: usize, end: usize) -> String {
        let cut = self.text[start..end].to_owned();
        self.splice(start, end, "");
        cut
    }

    /// Replace a range and move to the end of the new text.
    pub fn splice(&mut self, start: usize, end: usize, text: &str) {
        let (before, after) = (&self.text[..start], &self.text[end..]);
        self.replace(format!("{before}{text}{after}"));
        self.move_to(start + text.len());
    }

    pub fn undo(&mut self) {
        if let Some((text, cursor)) = self.edits.pop() {
            self.text = text;
            self.cursor = cursor;
            self.save_at = Some(Instant::now() + SAVE_DELAY);
        }
    }

    /// Add sent input to the history and start a new draft.
    pub fn remember(&mut self, text: &str) {
        self.history.retain(|item| item != text);
        self.history.push(text.into());
        let extra = self.history.len().saturating_sub(MAX_HISTORY);
        self.history.drain(..extra);
        self.position = self.history.len();
        self.saved.clear();
        self.replace(String::new());
        self.edits.clear();
    }

    /// Show the previous or next history entry, or the draft again.
    pub fn recall(&mut self, back: bool) {
        if self.position == self.history.len() {
            self.saved.clone_from(&self.text);
        }
        self.position = if back {
            self.position.saturating_sub(1)
        } else {
            (self.position + 1).min(self.history.len())
        };
        let entry = self.history.get(self.position).unwrap_or(&self.saved);
        self.replace(entry.clone());
    }

    /// When the draft is next written to disk.
    pub fn deadline(&self) -> Option<Instant> {
        self.save_at
    }

    /// Write the draft if it is due.
    pub fn tick(&mut self, now: Instant) {
        if self.save_at.is_some_and(|at| at <= now) {
            self.save_at = None;
            if let Err(error) = storage::save(&self.path, &self.text, &self.history) {
                self.error = error.message;
            }
        }
    }

    /// Write the draft before the prompt goes away.
    pub fn close(&self) -> crate::error::Result<()> {
        storage::save(&self.path, &self.text, &self.history)
    }
}
