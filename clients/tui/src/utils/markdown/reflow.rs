//! Wraps paragraphs. Words are measured in UTF-16 units, and links count with
//! their address, as in the original.

use super::patterns::TEXT;
use crate::js;

#[derive(Default)]
struct Lines {
    done: Vec<String>,
    line: String,
    column: usize,
    width: usize,
}

impl Lines {
    fn word(&mut self, word: &str, after_code: bool) {
        let space = usize::from(self.column != 0 && !after_code);
        let length = js::len(word);
        if self.column + length + space <= self.width {
            if space == 1 {
                self.line.push(' ');
            }
            self.line.push_str(word);
            self.column += length + space;
        } else if length <= self.width {
            self.done
                .push(std::mem::replace(&mut self.line, word.into()));
            self.column = length;
        } else {
            self.split(word, space);
        }
    }

    /// Cut a word that is longer than a line.
    fn split(&mut self, word: &str, space: usize) {
        if space == 1 {
            self.line.push(' ');
        }
        let mut start = self.width.saturating_sub(self.column + space);
        self.line.push_str(&js::slice(word, 0, start));
        self.done.push(std::mem::take(&mut self.line));
        self.column = 0;
        loop {
            let part = js::slice(word, start, start + self.width);
            let length = js::len(&part);
            if length < self.width {
                self.column = length;
                self.line = part;
                return;
            }
            start += length;
            self.done.push(part);
        }
    }
}

/// Text and the styles between it, without empty parts. An empty part still
/// ends the effect of the style before it.
fn fragments(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    for range in TEXT.style.ranges(text) {
        parts.push(&text[start..range.start]);
        parts.push(&text[range.clone()]);
        start = range.end;
    }
    parts.push(&text[start..]);
    parts
}

fn words(text: &str) -> Vec<&str> {
    let is_space = |ch: char| matches!(ch, ' ' | '\t' | '\n');
    let mut words = Vec::new();
    let mut rest = text;
    while let Some(index) = rest.find(is_space) {
        words.push(&rest[..index]);
        rest = rest[index..].trim_start_matches(is_space);
    }
    words.push(rest);
    words
}

fn is_invisible(text: &str) -> bool {
    TEXT.escape.remove(text).is_empty()
}

pub fn reflow(text: &str, width: usize) -> String {
    let mut lines = Lines {
        width,
        ..Lines::default()
    };
    for section in text.split('\r').flat_map(|part| part.split("<br />")) {
        lines.column = 0;
        let mut after_code = false;
        for fragment in fragments(section) {
            if fragment.is_empty() {
                after_code = false;
            } else if is_invisible(fragment) {
                lines.line.push_str(fragment);
                after_code = true;
            } else {
                for word in words(fragment) {
                    lines.word(word, std::mem::take(&mut after_code));
                }
            }
        }
        let line = std::mem::take(&mut lines.line);
        if !is_invisible(&line) {
            lines.done.push(line);
        }
    }
    lines.done.join("\n")
}
