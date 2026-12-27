//! JSON with the reading and writing rules of JavaScript.
//!
//! Texts are UTF-16, because the schema limits count those units and because
//! JavaScript lets a text hold half of a surrogate pair.

use std::collections::BTreeMap;
use std::fmt::Write;

/// Containers nested deeper than this are checked but read as empty. No valid
/// batch has more than five levels, and a body can hold very many.
const KEPT_DEPTH: usize = 8;

pub type Text = Vec<u16>;

#[derive(Clone, Debug, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Number(f64),
    Text(Text),
    List(Vec<Json>),
    /// A repeated name keeps its last value. The order does not matter here.
    Object(BTreeMap<Text, Json>),
}

pub fn utf16(text: &str) -> Text {
    text.encode_utf16().collect()
}

/// The text is not JSON.
#[derive(Debug, PartialEq)]
pub struct Malformed;

enum Open {
    List(Vec<Json>),
    Object(BTreeMap<Text, Json>, Text),
}

struct Parser<'a> {
    text: &'a str,
    at: usize,
    open: Vec<Open>,
}

/// JavaScript `JSON.parse(text)`.
pub fn parse(text: &str) -> Result<Json, Malformed> {
    let mut parser = Parser {
        text,
        at: 0,
        open: Vec::new(),
    };
    let value = parser.value()?;
    parser.skip_space();
    if parser.at == text.len() {
        Ok(value)
    } else {
        Err(Malformed)
    }
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.at).copied()
    }

    fn skip_space(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.at += 1;
        }
    }

    /// Skips spaces and takes `byte` if it is next.
    fn takes(&mut self, byte: u8) -> bool {
        self.skip_space();
        let found = self.peek() == Some(byte);
        self.at += usize::from(found);
        found
    }

    fn needs(&mut self, byte: u8) -> Result<(), Malformed> {
        if self.takes(byte) {
            Ok(())
        } else {
            Err(Malformed)
        }
    }

    /// Reads a value without recursion, so nesting cannot exhaust the stack.
    fn value(&mut self) -> Result<Json, Malformed> {
        loop {
            let mut value = if self.takes(b'[') {
                if !self.takes(b']') {
                    self.open.push(Open::List(Vec::new()));
                    continue;
                }
                Json::List(Vec::new())
            } else if self.takes(b'{') {
                if !self.takes(b'}') {
                    let name = self.name()?;
                    self.open.push(Open::Object(BTreeMap::new(), name));
                    continue;
                }
                Json::Object(BTreeMap::new())
            } else {
                self.scalar()?
            };
            // Closes every container that ends here.
            loop {
                let Some(open) = self.open.pop() else {
                    return Ok(value);
                };
                match self.add(open, value)? {
                    Some(closed) => value = closed,
                    None => break,
                }
            }
        }
    }

    /// Puts `value` into the innermost container. Gives that container when it
    /// ends, or nothing when another value follows.
    fn add(&mut self, open: Open, value: Json) -> Result<Option<Json>, Malformed> {
        let kept = self.open.len() < KEPT_DEPTH;
        match open {
            Open::List(mut items) => {
                if kept {
                    items.push(value);
                }
                if self.takes(b',') {
                    self.open.push(Open::List(items));
                    return Ok(None);
                }
                self.needs(b']')?;
                Ok(Some(Json::List(items)))
            }
            Open::Object(mut fields, name) => {
                if kept {
                    fields.insert(name, value);
                }
                if self.takes(b',') {
                    let name = self.name()?;
                    self.open.push(Open::Object(fields, name));
                    return Ok(None);
                }
                self.needs(b'}')?;
                Ok(Some(Json::Object(fields)))
            }
        }
    }

    fn name(&mut self) -> Result<Text, Malformed> {
        self.needs(b'"')?;
        let name = self.string()?;
        self.needs(b':')?;
        Ok(name)
    }

    fn scalar(&mut self) -> Result<Json, Malformed> {
        self.skip_space();
        let rest = &self.text[self.at..];
        let words = [
            ("null", Json::Null),
            ("true", Json::Bool(true)),
            ("false", Json::Bool(false)),
        ];
        for (word, value) in words {
            if rest.starts_with(word) {
                self.at += word.len();
                return Ok(value);
            }
        }
        if self.takes(b'"') {
            return Ok(Json::Text(self.string()?));
        }
        self.number()
    }

    fn digits(&mut self) -> Result<(), Malformed> {
        let start = self.at;
        while self.peek().is_some_and(|byte| byte.is_ascii_digit()) {
            self.at += 1;
        }
        if self.at > start {
            Ok(())
        } else {
            Err(Malformed)
        }
    }

    fn number(&mut self) -> Result<Json, Malformed> {
        let start = self.at;
        self.at += usize::from(self.peek() == Some(b'-'));
        if self.peek() == Some(b'0') {
            self.at += 1;
        } else {
            self.digits()?;
        }
        if self.peek() == Some(b'.') {
            self.at += 1;
            self.digits()?;
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.at += 1;
            self.at += usize::from(matches!(self.peek(), Some(b'+' | b'-')));
            self.digits()?;
        }
        let number = self.text[start..self.at].parse();
        number.map(Json::Number).map_err(|_| Malformed)
    }

    /// Reads a string after its opening quote.
    fn string(&mut self) -> Result<Text, Malformed> {
        let mut text = Text::new();
        loop {
            let rest = &self.text[self.at..];
            let end = rest.find(['"', '\\']).ok_or(Malformed)?;
            if rest.as_bytes()[..end].iter().any(|byte| *byte < 0x20) {
                return Err(Malformed);
            }
            text.extend(rest[..end].encode_utf16());
            self.at += end + 1;
            if rest.as_bytes()[end] == b'"' {
                return Ok(text);
            }
            text.push(self.escape()?);
        }
    }

    fn escape(&mut self) -> Result<u16, Malformed> {
        let kind = self.peek().ok_or(Malformed)?;
        self.at += 1;
        Ok(match kind {
            b'"' | b'\\' | b'/' => u16::from(kind),
            b'b' => 0x08,
            b'f' => 0x0c,
            b'n' => 0x0a,
            b'r' => 0x0d,
            b't' => 0x09,
            b'u' => {
                let end = self.at + 4;
                let code = self.text.get(self.at..end).ok_or(Malformed)?;
                if !code.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                    return Err(Malformed);
                }
                self.at = end;
                u16::from_str_radix(code, 16).map_err(|_| Malformed)?
            }
            _ => return Err(Malformed),
        })
    }
}

/// Appends JavaScript `JSON.stringify(text)`.
pub fn write_text(out: &mut String, text: &[u16]) {
    out.push('"');
    for unit in char::decode_utf16(text.iter().copied()) {
        match unit {
            Ok('"') => out.push_str("\\\""),
            Ok('\\') => out.push_str("\\\\"),
            Ok('\u{8}') => out.push_str("\\b"),
            Ok('\u{c}') => out.push_str("\\f"),
            Ok('\n') => out.push_str("\\n"),
            Ok('\r') => out.push_str("\\r"),
            Ok('\t') => out.push_str("\\t"),
            Ok(control) if control < ' ' => write_code(out, control as u16),
            Ok(other) => out.push(other),
            Err(half) => write_code(out, half.unpaired_surrogate()),
        }
    }
    out.push('"');
}

fn write_code(out: &mut String, code: u16) {
    // Writing to a `String` cannot fail.
    write!(out, "\\u{code:04x}").unwrap_or_default();
}

/// JavaScript `String(number)` for a finite number.
pub fn number_text(number: f64) -> String {
    if number == 0.0 {
        return "0".into();
    }
    let shortest = format!("{:e}", number.abs());
    let (digits, exponent) = shortest.split_once('e').unwrap_or((&shortest, "0"));
    let digits = digits.replace('.', "");
    let point = exponent.parse::<i32>().unwrap_or(0) + 1;
    let count = i32::try_from(digits.len()).unwrap_or(i32::MAX);
    let zeros = |count: i32| "0".repeat(usize::try_from(count).unwrap_or(0));
    let text = if (count..=21).contains(&point) {
        format!("{digits}{}", zeros(point - count))
    } else if (1..=21).contains(&point) {
        let (whole, fraction) = digits.split_at(usize::try_from(point).unwrap_or(0));
        format!("{whole}.{fraction}")
    } else if (-5..=0).contains(&point) {
        format!("0.{}{digits}", zeros(-point))
    } else {
        let (first, rest) = digits.split_at(1);
        let dot = if rest.is_empty() { "" } else { "." };
        format!("{first}{dot}{rest}e{:+}", point - 1)
    };
    let sign = if number < 0.0 { "-" } else { "" };
    format!("{sign}{text}")
}

/// Appends JavaScript `JSON.stringify(value)`.
pub fn write_value(out: &mut String, value: &Json) {
    match value {
        Json::Null => out.push_str("null"),
        Json::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
        Json::Number(number) if !number.is_finite() => out.push_str("null"),
        Json::Number(number) => out.push_str(&number_text(*number)),
        Json::Text(text) => write_text(out, text),
        Json::List(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_value(out, item);
            }
            out.push(']');
        }
        Json::Object(fields) => {
            out.push('{');
            for (index, (name, value)) in fields.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_text(out, name);
                out.push(':');
                write_value(out, value);
            }
            out.push('}');
        }
    }
}
