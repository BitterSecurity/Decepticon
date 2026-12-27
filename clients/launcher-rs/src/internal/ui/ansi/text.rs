//! Width, truncation and wrapping of text that carries escape sequences.

use super::parser::{Action, State, transition};
use super::width::first_cluster;

const NO_BREAK_SPACE: char = '\u{a0}';

/// One step through styled text.
enum Token<'a> {
    /// A grapheme cluster that starts with a multi-byte character.
    Cluster(&'a str, usize),
    /// One byte outside such a cluster and what the state machine does with it.
    Byte(u8, Action),
}

struct Tokens<'a> {
    text: &'a str,
    index: usize,
    state: State,
}

impl<'a> Tokens<'a> {
    fn new(text: &'a str) -> Self {
        Tokens {
            text,
            index: 0,
            state: State::Ground,
        }
    }

    /// The text not read yet; empty when the position is inside a character.
    fn rest(&self) -> &'a str {
        self.text.get(self.index..).unwrap_or_default()
    }
}

impl<'a> Iterator for Tokens<'a> {
    type Item = Token<'a>;

    fn next(&mut self) -> Option<Token<'a>> {
        let byte = *self.text.as_bytes().get(self.index)?;
        let (state, action) = transition(self.state, byte);
        if state == State::Utf8 {
            let (cluster, width) = first_cluster(self.rest());
            self.index += cluster.len().max(1);
            self.state = State::Ground;
            return Some(Token::Cluster(cluster, width));
        }
        self.index += 1;
        self.state = state;
        Some(Token::Byte(byte, action))
    }
}

/// Removes escape sequences and keeps text and control characters.
#[cfg(test)]
pub fn strip(text: &str) -> String {
    String::from_utf8_lossy(&strip_bytes(text.as_bytes())).into_owned()
}

pub fn strip_bytes(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut state = State::Ground;
    let mut index = 0;
    while index < bytes.len() {
        let (next, action) = transition(state, bytes[index]);
        if next == State::Utf8 && action == Action::Collect {
            let end = (index + utf8_len(bytes[index])).min(bytes.len());
            out.extend_from_slice(&bytes[index..end]);
            index = end;
            state = State::Ground;
            continue;
        }
        if matches!(action, Action::Print | Action::Execute) {
            out.push(bytes[index]);
        }
        state = next;
        index += 1;
    }
    out
}

fn utf8_len(first: u8) -> usize {
    match first {
        0xf0.. => 4,
        0xe0..=0xef => 3,
        _ => 2,
    }
}

/// Columns `text` takes without its escape sequences.
pub fn string_width(text: &str) -> usize {
    let bytes = text.as_bytes();
    let mut state = State::Ground;
    let mut width = 0;
    let mut index = 0;
    while index < bytes.len() {
        let (next, action) = transition(state, bytes[index]);
        if action == Action::Print || next == State::Utf8 {
            let (cluster, columns) = first_cluster(text.get(index..).unwrap_or_default());
            width += columns;
            index += cluster.len().max(1);
            state = State::Ground;
            continue;
        }
        state = next;
        index += 1;
    }
    width
}

/// Cuts `text` to `length` columns and puts `tail` where it was cut. Escape
/// sequences after the cut stay in.
pub fn truncate(text: &str, length: usize, tail: &str) -> String {
    if string_width(text) <= length {
        return text.to_string();
    }
    let Some(length) = length.checked_sub(string_width(tail)) else {
        return String::new();
    };
    let mut out = Vec::with_capacity(text.len());
    let mut width = 0;
    let mut ignoring = false;
    for token in Tokens::new(text) {
        match token {
            Token::Cluster(cluster, columns) => {
                width += columns;
                if ignoring {
                    continue;
                }
                if width > length {
                    ignoring = true;
                    out.extend_from_slice(tail.as_bytes());
                    continue;
                }
                out.extend_from_slice(cluster.as_bytes());
            }
            Token::Byte(byte, action) => {
                if action == Action::Print && width >= length && !ignoring {
                    ignoring = true;
                    out.extend_from_slice(tail.as_bytes());
                }
                if matches!(action, Action::Print | Action::Execute) {
                    if ignoring {
                        continue;
                    }
                    width += usize::from(action == Action::Print);
                }
                out.push(byte);
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Drops the first `count` columns of `text`. Escape sequences among them stay
/// in.
pub fn truncate_left(text: &str, count: usize) -> String {
    if count == 0 {
        return text.to_string();
    }
    let mut out = Vec::with_capacity(text.len());
    let mut width = 0;
    let mut tokens = Tokens::new(text);
    while let Some(token) = tokens.next() {
        match token {
            Token::Cluster(cluster, columns) => {
                width += columns;
                if width > count {
                    out.extend_from_slice(cluster.as_bytes());
                }
            }
            Token::Byte(byte, action) => {
                width += usize::from(action == Action::Print);
                let hidden = matches!(action, Action::Print | Action::Execute);
                if !hidden || width > count {
                    out.push(byte);
                }
            }
        }
        if width > count {
            out.extend_from_slice(&text.as_bytes()[tokens.index..]);
            break;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Columns `left` up to but not including `right`.
pub fn cut(text: &str, left: usize, right: usize) -> String {
    if right <= left {
        return String::new();
    }
    let head = truncate(text, right, "");
    if left == 0 {
        return head;
    }
    truncate_left(&head, left)
}

/// Wraps at words, then hard at `limit` columns. `breakpoints` are characters,
/// besides the hyphen, after which a line may break.
pub fn wrap(text: &str, limit: i64, breakpoints: &str) -> String {
    let limit = match usize::try_from(limit) {
        Ok(limit) if limit > 0 => limit,
        _ => return text.to_string(),
    };
    let mut wrapper = Wrapper::new(limit, breakpoints);
    for token in Tokens::new(text) {
        match token {
            Token::Cluster(cluster, width) => wrapper.cluster(cluster, width),
            Token::Byte(byte, Action::Print | Action::Execute) => wrapper.byte(byte),
            Token::Byte(byte, _) => wrapper.word.push(byte),
        }
    }
    wrapper.finish()
}

struct Wrapper<'a> {
    limit: usize,
    breakpoints: &'a str,
    out: Vec<u8>,
    word: Vec<u8>,
    space: Vec<u8>,
    space_width: usize,
    line_width: usize,
    word_width: usize,
}

impl<'a> Wrapper<'a> {
    fn new(limit: usize, breakpoints: &'a str) -> Self {
        Wrapper {
            limit,
            breakpoints,
            out: Vec::new(),
            word: Vec::new(),
            space: Vec::new(),
            space_width: 0,
            line_width: 0,
            word_width: 0,
        }
    }

    fn add_space(&mut self) {
        self.line_width += self.space_width;
        self.out.append(&mut self.space);
        self.space_width = 0;
    }

    fn add_word(&mut self) {
        if self.word.is_empty() {
            return;
        }
        self.add_space();
        self.line_width += self.word_width;
        self.out.append(&mut self.word);
        self.word_width = 0;
    }

    fn add_newline(&mut self) {
        self.out.push(b'\n');
        self.line_width = 0;
        self.space.clear();
        self.space_width = 0;
    }

    /// Keeps trailing blanks that still fit on the line.
    fn end_line(&mut self) {
        if self.word_width == 0 {
            if self.line_width + self.space_width > self.limit {
                self.line_width = 0;
            } else {
                self.out.extend_from_slice(&self.space);
            }
            self.space.clear();
            self.space_width = 0;
        }
        self.add_word();
    }

    fn cluster(&mut self, cluster: &str, width: usize) {
        let first = cluster
            .chars()
            .next()
            .unwrap_or(char::REPLACEMENT_CHARACTER);
        if first.is_whitespace() && first != NO_BREAK_SPACE {
            self.add_word();
            let mut buffer = [0; 4];
            self.space
                .extend_from_slice(first.encode_utf8(&mut buffer).as_bytes());
            self.space_width += width;
        } else if cluster.contains(|c| self.breakpoints.contains(c)) {
            self.breakpoint(cluster.as_bytes(), width);
        } else {
            self.word_cluster(cluster, width);
        }
    }

    fn word_cluster(&mut self, cluster: &str, width: usize) {
        if self.word_width + width > self.limit {
            self.add_word();
        }
        self.word.extend_from_slice(cluster.as_bytes());
        self.word_width += width;
        if self.line_width + self.word_width + self.space_width > self.limit {
            self.add_newline();
        }
        if self.word_width == self.limit {
            self.add_word();
        }
    }

    fn breakpoint(&mut self, bytes: &[u8], width: usize) {
        self.add_space();
        if self.line_width + self.word_width + width > self.limit {
            self.word.extend_from_slice(bytes);
            self.word_width += width;
        } else {
            self.add_word();
            self.out.extend_from_slice(bytes);
            self.line_width += width;
        }
    }

    fn byte(&mut self, byte: u8) {
        let c = char::from(byte);
        if byte == b'\n' {
            self.end_line();
            self.add_newline();
        } else if c.is_whitespace() {
            self.add_word();
            self.push_latin1_space(c);
        } else if byte == b'-' || self.breakpoints.contains(c) {
            self.breakpoint(&[byte], 1);
        } else {
            self.word_byte(c);
        }
    }

    fn push_latin1_space(&mut self, c: char) {
        let mut buffer = [0; 4];
        self.space
            .extend_from_slice(c.encode_utf8(&mut buffer).as_bytes());
        self.space_width += 1;
    }

    fn word_byte(&mut self, c: char) {
        if self.line_width == self.limit {
            self.add_newline();
        }
        let mut buffer = [0; 4];
        self.word
            .extend_from_slice(c.encode_utf8(&mut buffer).as_bytes());
        self.word_width += 1;
        if self.word_width == self.limit {
            self.add_word();
        }
        if self.line_width + self.word_width + self.space_width > self.limit {
            self.add_newline();
        }
    }

    fn finish(mut self) -> String {
        self.end_line();
        String::from_utf8_lossy(&self.out).into_owned()
    }
}
