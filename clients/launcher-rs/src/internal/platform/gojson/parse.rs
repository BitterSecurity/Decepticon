use super::UNEXPECTED_END;
use crate::internal::platform::go::{Error, quote};

const MAX_DEPTH: usize = 10_000;
/// Deeper values are checked but not kept: no decoded type looks that far, and
/// copying or dropping them would exhaust the stack.
const KEPT_DEPTH: usize = 100;

/// A parsed JSON value. Objects keep duplicate keys and numbers their text.
#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    Null,
    Bool(bool),
    Number(String),
    String(String),
    Array(Vec<Node>),
    Object(Vec<(String, Node)>),
}

pub struct Parser<'a> {
    data: &'a [u8],
    at: usize,
}

type Result<T> = std::result::Result<T, Error>;

/// An array or object whose end has not been read yet.
enum Open {
    Array(Vec<Node>),
    Object(Vec<(String, Node)>, String),
}

impl<'a> Parser<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, at: 0 }
    }

    pub fn at_end(&mut self) -> bool {
        self.skip_space();
        self.at >= self.data.len()
    }

    /// The only value of the input.
    pub fn document(&mut self) -> Result<Node> {
        let value = self.first_value()?;
        if self.at_end() {
            return Ok(value);
        }
        Err(self.invalid("after top-level value"))
    }

    /// Nested values are kept on a list, so that depth cannot exhaust the stack.
    pub fn first_value(&mut self) -> Result<Node> {
        let mut open = Vec::new();
        loop {
            let Some(mut value) = self.start_value(&mut open)? else {
                continue;
            };
            loop {
                let kept = open.len() <= KEPT_DEPTH;
                match open.pop() {
                    None => return Ok(value),
                    Some(container) => match self.add(container, value, kept)? {
                        Added::Closed(done) => value = done,
                        Added::Open(container) => {
                            open.push(container);
                            break;
                        }
                    },
                }
            }
        }
    }

    /// Reads a scalar or an empty container; a container with content is opened
    /// instead and gives `None`.
    fn start_value(&mut self, open: &mut Vec<Open>) -> Result<Option<Node>> {
        self.skip_space();
        match self.peek()? {
            b'[' => {
                self.enter(open.len())?;
                if self.take(b']')? {
                    return Ok(Some(Node::Array(Vec::new())));
                }
                open.push(Open::Array(Vec::new()));
            }
            b'{' => {
                self.enter(open.len())?;
                if self.take(b'}')? {
                    return Ok(Some(Node::Object(Vec::new())));
                }
                open.push(Open::Object(Vec::new(), self.key()?));
            }
            first => return self.scalar(first).map(Some),
        }
        Ok(None)
    }

    fn scalar(&mut self, first: u8) -> Result<Node> {
        match first {
            b'n' => self.literal("null", Node::Null),
            b't' => self.literal("true", Node::Bool(true)),
            b'f' => self.literal("false", Node::Bool(false)),
            b'"' => self.string().map(Node::String),
            b'-' | b'0'..=b'9' => self.number().map(Node::Number),
            _ => Err(self.invalid("looking for beginning of value")),
        }
    }

    fn enter(&mut self, depth: usize) -> Result<()> {
        if depth >= MAX_DEPTH {
            return Err(Error::new("exceeded max depth"));
        }
        self.at += 1;
        Ok(())
    }

    fn add(&mut self, container: Open, value: Node, kept: bool) -> Result<Added> {
        match container {
            Open::Array(mut items) => {
                items.extend(kept.then_some(value));
                if self.take(b',')? {
                    return Ok(Added::Open(Open::Array(items)));
                }
                if self.take(b']')? {
                    return Ok(Added::Closed(Node::Array(items)));
                }
                Err(self.invalid("after array element"))
            }
            Open::Object(mut members, key) => {
                members.extend(kept.then_some((key, value)));
                if self.take(b',')? {
                    let key = self.key()?;
                    return Ok(Added::Open(Open::Object(members, key)));
                }
                if self.take(b'}')? {
                    return Ok(Added::Closed(Node::Object(members)));
                }
                Err(self.invalid("after object key:value pair"))
            }
        }
    }

    fn key(&mut self) -> Result<String> {
        self.skip_space();
        if self.peek()? != b'"' {
            return Err(self.invalid("looking for beginning of object key string"));
        }
        let key = self.string()?;
        if self.take(b':')? {
            return Ok(key);
        }
        Err(self.invalid("after object key"))
    }

    fn literal(&mut self, word: &str, value: Node) -> Result<Node> {
        for expected in word.chars() {
            if char::from(self.peek()?) != expected {
                let place = format!("in literal {word} (expecting '{expected}')");
                return Err(self.invalid(&place));
            }
            self.at += 1;
        }
        Ok(value)
    }

    fn number(&mut self) -> Result<String> {
        let start = self.at;
        if self.data[self.at] == b'-' {
            self.at += 1;
        }
        if self.peek()? == b'0' {
            self.at += 1;
        } else {
            self.digits()?;
        }
        if self.data.get(self.at) == Some(&b'.') {
            self.at += 1;
            self.digits()?;
        }
        if matches!(self.data.get(self.at), Some(b'e' | b'E')) {
            self.at += 1;
            if matches!(self.peek()?, b'+' | b'-') {
                self.at += 1;
            }
            self.digits()?;
        }
        Ok(String::from_utf8_lossy(&self.data[start..self.at]).into_owned())
    }

    fn digits(&mut self) -> Result<()> {
        if !self.peek()?.is_ascii_digit() {
            return Err(self.invalid("in numeric literal"));
        }
        while self.data.get(self.at).is_some_and(u8::is_ascii_digit) {
            self.at += 1;
        }
        Ok(())
    }

    fn string(&mut self) -> Result<String> {
        self.at += 1;
        let mut text = String::new();
        loop {
            let start = self.at;
            while !matches!(self.peek()?, b'"' | b'\\' | 0..0x20) {
                self.at += 1;
            }
            push_text(&mut text, &self.data[start..self.at]);
            match self.data[self.at] {
                b'"' => {
                    self.at += 1;
                    return Ok(text);
                }
                b'\\' => text.push(self.escape()?),
                _ => return Err(self.invalid("in string")),
            }
        }
    }

    fn escape(&mut self) -> Result<char> {
        let start = self.at;
        self.at += 1;
        let escaped = match self.peek()? {
            b'b' => '\u{8}',
            b'f' => '\u{c}',
            b'n' => '\n',
            b'r' => '\r',
            b't' => '\t',
            c @ (b'"' | b'\\' | b'/') => char::from(c),
            b'u' => return self.unicode_escape(start),
            _ => return Err(invalid_escape(&self.data[start..start + 2])),
        };
        self.at += 1;
        Ok(escaped)
    }

    /// Half of a surrogate pair without the other becomes U+FFFD.
    fn unicode_escape(&mut self, start: usize) -> Result<char> {
        let first = self.hex_unit(start)?;
        if let Some(c) = char::from_u32(first) {
            return Ok(c);
        }
        let second = self.data.get(self.at..self.at + 6).and_then(unit);
        if let (0xD800..0xDC00, Some(low @ 0xDC00..0xE000)) = (first, second) {
            self.at += 6;
            let code = 0x10000 + ((first - 0xD800) << 10) + (low - 0xDC00);
            return Ok(char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER));
        }
        Ok(char::REPLACEMENT_CHARACTER)
    }

    fn hex_unit(&mut self, start: usize) -> Result<u32> {
        let end = (start + 6).min(self.data.len());
        let escape = &self.data[start..end];
        if let Some(value) = unit(escape) {
            self.at = end;
            return Ok(value);
        }
        if end < start + 6 && escape[2..].iter().all(u8::is_ascii_hexdigit) {
            return Err(Error::new(UNEXPECTED_END));
        }
        Err(invalid_escape(escape))
    }

    fn skip_space(&mut self) {
        while matches!(self.data.get(self.at), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.at += 1;
        }
    }

    /// Skips space, then `wanted` if it is next.
    fn take(&mut self, wanted: u8) -> Result<bool> {
        self.skip_space();
        let found = self.peek()? == wanted;
        self.at += usize::from(found);
        Ok(found)
    }

    fn peek(&self) -> Result<u8> {
        let next = self.data.get(self.at).copied();
        next.ok_or_else(|| Error::new(UNEXPECTED_END))
    }

    fn invalid(&self, place: &str) -> Error {
        let shown = quote_first(&self.data[self.at..]);
        Error::new(format!("invalid character {shown} {place}"))
    }
}

enum Added {
    Closed(Node),
    Open(Open),
}

fn unit(escape: &[u8]) -> Option<u32> {
    let digits = escape.strip_prefix(b"\\u").filter(|hex| hex.len() == 4)?;
    if !digits.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    u32::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()
}

/// Every byte that is not part of a character becomes U+FFFD, as in Go.
fn push_text(text: &mut String, bytes: &[u8]) {
    for chunk in bytes.utf8_chunks() {
        text.push_str(chunk.valid());
        text.extend(chunk.invalid().iter().map(|_| char::REPLACEMENT_CHARACTER));
    }
}

fn invalid_escape(escape: &[u8]) -> Error {
    let text = String::from_utf8_lossy(escape);
    let shown = if text.contains('`') || text.chars().any(char::is_control) {
        quote(&text)
    } else {
        format!("`{text}`")
    };
    Error::new(format!("invalid escape sequence {shown} in string"))
}

/// `strconv.QuoteRune` of the first character.
fn quote_first(rest: &[u8]) -> String {
    let first = rest.utf8_chunks().next();
    let Some(c) = first
        .as_ref()
        .and_then(|chunk| chunk.valid().chars().next())
    else {
        let byte = rest.first().copied().unwrap_or_default();
        return format!("'\\x{byte:x}'");
    };
    match c {
        '\'' => "'\\''".to_owned(),
        '"' => "'\"'".to_owned(),
        c => {
            let quoted = quote(c.encode_utf8(&mut [0; 4]));
            format!("'{}'", quoted.trim_matches('"'))
        }
    }
}
