//! Python `json.loads`, `json.dumps`, `repr` and the container operations that
//! ported tools apply to loaded values.
//!
//! Numbers are stored in Python's text form, so `1e5` prints as `100000.0`.
//! `NaN`, infinities and floats that overflow to them become `null`, because a
//! JSON value cannot hold them, and lone surrogate escapes become U+FFFD.

use std::fmt;

use quantum_agent_harness::prelude::Fail;
use quantum_agent_harness::quantum_agent::pycompat::py_float;
use serde_json::{Map, Number, Value};
use unicode_general_category::{GeneralCategory, get_general_category};

use crate::python_tool::{python_error, type_name};

/// Nesting that `loads` accepts, chosen to fit a 2 MiB worker stack.
const MAX_DEPTH: usize = 500;
/// Python refuses to convert longer integers.
const MAX_INT_DIGITS: usize = 4300;

#[derive(Debug, PartialEq)]
pub(crate) struct JsonError {
    /// The Python exception type.
    pub(crate) kind: &'static str,
    message: String,
}

impl fmt::Display for JsonError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl JsonError {
    pub(crate) fn is_decode_error(&self) -> bool {
        self.kind == "JSONDecodeError"
    }
}

impl From<JsonError> for Fail {
    fn from(error: JsonError) -> Self {
        python_error(error.kind, error.message)
    }
}

type Parsed<T> = Result<T, JsonError>;

struct Parser<'a> {
    text: &'a str,
    bytes: &'a [u8],
    at: usize,
    non_finite: bool,
}

/// Python `json.loads(text)`.
pub(crate) fn loads(text: &str) -> Parsed<Value> {
    Parser::new(text).document()
}

/// `loads` that fails with `ValueError` on numbers `json.dumps(allow_nan=False)`
/// refuses to write.
pub(crate) fn loads_finite(text: &str) -> Parsed<Value> {
    let mut parser = Parser::new(text);
    let value = parser.document()?;
    if parser.non_finite {
        return Err(JsonError {
            kind: "ValueError",
            message: "Out of range float values are not JSON compliant".into(),
        });
    }
    Ok(value)
}

/// Python `json.loads(data)` for a UTF-8 body.
pub(crate) fn loads_bytes(data: &[u8]) -> Parsed<Value> {
    let data = data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(data);
    let text = std::str::from_utf8(data).map_err(|error| JsonError {
        kind: "UnicodeDecodeError",
        message: error.to_string(),
    })?;
    loads(text)
}

impl<'a> Parser<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            text,
            bytes: text.as_bytes(),
            at: 0,
            non_finite: false,
        }
    }

    fn error<T>(&self, message: &str, at: usize) -> Parsed<T> {
        let before = &self.text[..at];
        let line = before.matches('\n').count() + 1;
        let column = before.rsplit('\n').next().unwrap_or("").chars().count() + 1;
        let position = before.chars().count();
        Err(JsonError {
            kind: "JSONDecodeError",
            message: format!("{message}: line {line} column {column} (char {position})"),
        })
    }

    fn document(&mut self) -> Parsed<Value> {
        if self.text.starts_with('\u{feff}') {
            return self.error("Unexpected UTF-8 BOM (decode using utf-8-sig)", 0);
        }
        self.space();
        let value = self.value(0)?;
        self.space();
        if self.at != self.bytes.len() {
            return self.error("Extra data", self.at);
        }
        Ok(value)
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.at).copied()
    }

    fn space(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.at += 1;
        }
    }

    fn value(&mut self, depth: usize) -> Parsed<Value> {
        if depth > MAX_DEPTH {
            return Err(JsonError {
                kind: "RecursionError",
                message: "maximum recursion depth exceeded while decoding JSON".into(),
            });
        }
        match self.peek() {
            Some(b'"') => self.string().map(Value::String),
            Some(b'{') => self.object(depth),
            Some(b'[') => self.array(depth),
            _ => self.scalar(),
        }
    }

    fn scalar(&mut self) -> Parsed<Value> {
        let rest = &self.bytes[self.at..];
        for (word, value) in [
            ("null", Value::Null),
            ("true", Value::Bool(true)),
            ("false", Value::Bool(false)),
        ] {
            if rest.starts_with(word.as_bytes()) {
                self.at += word.len();
                return Ok(value);
            }
        }
        for word in ["NaN", "Infinity", "-Infinity"] {
            if rest.starts_with(word.as_bytes()) {
                self.at += word.len();
                self.non_finite = true;
                return Ok(Value::Null);
            }
        }
        self.number()
    }

    fn digits(&self, mut at: usize) -> usize {
        while self.bytes.get(at).is_some_and(u8::is_ascii_digit) {
            at += 1;
        }
        at
    }

    fn number(&mut self) -> Parsed<Value> {
        let start = self.at;
        let first = start + usize::from(self.peek() == Some(b'-'));
        let whole = match self.bytes.get(first) {
            Some(b'0') => first + 1,
            Some(b'1'..=b'9') => self.digits(first),
            _ => return self.error("Expecting value", start),
        };
        let mut end = whole;
        if self.bytes.get(end) == Some(&b'.') && self.digits(end + 1) > end + 1 {
            end = self.digits(end + 1);
        }
        if matches!(self.bytes.get(end), Some(b'e' | b'E')) {
            let sign = usize::from(matches!(self.bytes.get(end + 1), Some(b'+' | b'-')));
            let exponent = end + 1 + sign;
            if self.digits(exponent) > exponent {
                end = self.digits(exponent);
            }
        }
        self.at = end;
        let text = &self.text[start..end];
        if end == whole {
            return self.integer(text, whole - first);
        }
        Ok(self.float(text))
    }

    fn integer(&self, text: &str, digits: usize) -> Parsed<Value> {
        if digits > MAX_INT_DIGITS {
            return Err(JsonError {
                kind: "ValueError",
                message: format!(
                    "Exceeds the limit ({MAX_INT_DIGITS} digits) for integer string conversion: value has {digits} digits; use sys.set_int_max_str_digits() to increase the limit"
                ),
            });
        }
        let text = if text == "-0" { "0" } else { text };
        match text.parse::<Number>() {
            Ok(number) => Ok(Value::Number(number)),
            Err(_) => self.error("Expecting value", self.at - text.len()),
        }
    }

    fn float(&mut self, text: &str) -> Value {
        let number = text
            .parse::<f64>()
            .ok()
            .filter(|value| value.is_finite())
            .and_then(|value| py_float(value).parse::<Number>().ok());
        match number {
            Some(number) => Value::Number(number),
            None => {
                self.non_finite = true;
                Value::Null
            }
        }
    }

    fn object(&mut self, depth: usize) -> Parsed<Value> {
        let mut map = Map::new();
        self.at += 1;
        self.space();
        if self.peek() == Some(b'}') {
            self.at += 1;
            return Ok(Value::Object(map));
        }
        loop {
            if self.peek() != Some(b'"') {
                return self.error("Expecting property name enclosed in double quotes", self.at);
            }
            let key = self.string()?;
            self.space();
            if self.peek() != Some(b':') {
                return self.error("Expecting ':' delimiter", self.at);
            }
            self.at += 1;
            self.space();
            let value = self.value(depth + 1)?;
            map.insert(key, value);
            if self.closes(b'}', "Illegal trailing comma before end of object")? {
                return Ok(Value::Object(map));
            }
        }
    }

    fn array(&mut self, depth: usize) -> Parsed<Value> {
        let mut items = Vec::new();
        self.at += 1;
        self.space();
        if self.peek() == Some(b']') {
            self.at += 1;
            return Ok(Value::Array(items));
        }
        loop {
            items.push(self.value(depth + 1)?);
            if self.closes(b']', "Illegal trailing comma before end of array")? {
                return Ok(Value::Array(items));
            }
        }
    }

    /// Consumes what follows a member: the closing bracket (`true`) or a comma.
    fn closes(&mut self, bracket: u8, trailing: &str) -> Parsed<bool> {
        self.space();
        let at = self.at;
        match self.peek() {
            Some(byte) if byte == bracket => {
                self.at += 1;
                return Ok(true);
            }
            Some(b',') => self.at += 1,
            _ => return self.error("Expecting ',' delimiter", at),
        }
        self.space();
        if self.peek() == Some(bracket) {
            return self.error(trailing, at);
        }
        Ok(false)
    }

    fn string(&mut self) -> Parsed<String> {
        let begin = self.at;
        self.at += 1;
        let mut out = String::new();
        loop {
            let start = self.at;
            while !matches!(self.peek(), None | Some(b'"' | b'\\' | 0..=0x1f)) {
                self.at += 1;
            }
            out.push_str(&self.text[start..self.at]);
            match self.peek() {
                None => return self.error("Unterminated string starting at", begin),
                Some(b'"') => {
                    self.at += 1;
                    return Ok(out);
                }
                Some(b'\\') => {
                    let ch = self.escape(begin)?;
                    out.push(ch);
                }
                Some(_) => return self.error("Invalid control character at", self.at),
            }
        }
    }

    fn escape(&mut self, begin: usize) -> Parsed<char> {
        let slash = self.at;
        let ch = match self.bytes.get(slash + 1) {
            None => return self.error("Unterminated string starting at", begin),
            Some(b'"') => '"',
            Some(b'\\') => '\\',
            Some(b'/') => '/',
            Some(b'b') => '\u{8}',
            Some(b'f') => '\u{c}',
            Some(b'n') => '\n',
            Some(b'r') => '\r',
            Some(b't') => '\t',
            Some(b'u') => return self.unicode_escape(slash + 1),
            Some(_) => return self.error("Invalid \\escape", slash),
        };
        self.at = slash + 2;
        Ok(ch)
    }

    /// The four hex digits after the `u` at `at`.
    fn hex4(&self, at: usize) -> Parsed<u32> {
        let digits = self
            .bytes
            .get(at + 1..at + 5)
            .filter(|digits| digits.iter().all(u8::is_ascii_hexdigit));
        let Some(digits) = digits else {
            return self.error("Invalid \\uXXXX escape", at);
        };
        Ok(digits.iter().fold(0, |code, digit| {
            code * 16 + (*digit as char).to_digit(16).unwrap_or(0)
        }))
    }

    fn unicode_escape(&mut self, at: usize) -> Parsed<char> {
        let code = self.hex4(at)?;
        self.at = at + 5;
        let pair = (0xd800..0xdc00).contains(&code)
            && self.bytes[self.at..].starts_with(b"\\u")
            && self.bytes.len() > self.at + 6;
        if pair {
            let low = self.hex4(self.at + 1)?;
            if (0xdc00..0xe000).contains(&low) {
                self.at += 6;
                let joined = 0x10000 + ((code - 0xd800) << 10) + (low - 0xdc00);
                return Ok(char::from_u32(joined).unwrap_or('\u{fffd}'));
            }
        }
        Ok(char::from_u32(code).unwrap_or('\u{fffd}'))
    }
}

/// Python `json.dumps(value, ensure_ascii=False)`.
pub(crate) fn dumps(value: &Value) -> String {
    let mut out = String::new();
    write_json(value, (", ", ": "), false, &mut out);
    out
}

/// Python `json.dumps(value)`, which escapes everything outside ASCII.
pub(crate) fn dumps_ascii(value: &Value) -> String {
    let mut out = String::new();
    write_json(value, (", ", ": "), true, &mut out);
    out
}

fn write_json(value: &Value, separators: (&str, &str), ascii: bool, out: &mut String) {
    match value {
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push_str(separators.0);
                }
                write_json(item, separators, ascii, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            for (index, (key, item)) in map.iter().enumerate() {
                if index > 0 {
                    out.push_str(separators.0);
                }
                write_scalar(&Value::String(key.clone()), ascii, out);
                out.push_str(separators.1);
                write_json(item, separators, ascii, out);
            }
            out.push('}');
        }
        scalar => write_scalar(scalar, ascii, out),
    }
}

fn write_scalar(value: &Value, ascii: bool, out: &mut String) {
    let text = value.to_string();
    if ascii {
        escape_non_ascii(&text, out);
    } else {
        out.push_str(&text);
    }
}

fn escape_non_ascii(text: &str, out: &mut String) {
    for ch in text.chars() {
        if ch.is_ascii() && ch != '\u{7f}' {
            out.push(ch);
        } else {
            let mut units = [0; 2];
            for unit in ch.encode_utf16(&mut units) {
                out.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
}

/// Python `json.dumps(value, indent=2)`.
pub(crate) fn pretty_ascii(value: &Value) -> String {
    let mut out = String::new();
    escape_non_ascii(&format!("{value:#}"), &mut out);
    out
}

/// Python `str(value)`.
pub(crate) fn text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => repr(other),
    }
}

/// Python `repr(value)`.
pub(crate) fn repr(value: &Value) -> String {
    match value {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => str_repr(text),
        Value::Array(items) => {
            let items: Vec<_> = items.iter().map(repr).collect();
            format!("[{}]", items.join(", "))
        }
        Value::Object(map) => {
            let items: Vec<_> = map
                .iter()
                .map(|(key, item)| format!("{}: {}", str_repr(key), repr(item)))
                .collect();
            format!("{{{}}}", items.join(", "))
        }
    }
}

fn printable(ch: char) -> bool {
    use GeneralCategory::{
        Control, Format, LineSeparator, ParagraphSeparator, PrivateUse, SpaceSeparator, Surrogate,
        Unassigned,
    };
    ch == ' '
        || !matches!(
            get_general_category(ch),
            Control
                | Format
                | LineSeparator
                | ParagraphSeparator
                | PrivateUse
                | SpaceSeparator
                | Surrogate
                | Unassigned
        )
}

pub(crate) fn str_repr(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::from(quote);
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if ch == quote => {
                out.push('\\');
                out.push(ch);
            }
            ch if printable(ch) => out.push(ch),
            ch => match u32::from(ch) {
                code @ 0..=0xff => out.push_str(&format!("\\x{code:02x}")),
                code @ 0x100..=0xffff => out.push_str(&format!("\\u{code:04x}")),
                code => out.push_str(&format!("\\U{code:08x}")),
            },
        }
    }
    out.push(quote);
    out
}

pub(crate) fn no_attribute(value: &Value, name: &str) -> Fail {
    python_error(
        "AttributeError",
        format!("'{}' object has no attribute '{name}'", type_name(value)),
    )
}

/// The text behind a Python string method call such as `value.lower()`.
pub(crate) fn string<'a>(value: &'a Value, method: &str) -> Result<&'a str, Fail> {
    value.as_str().ok_or_else(|| no_attribute(value, method))
}

/// The map behind a Python `value.items()`.
pub(crate) fn items(value: &Value) -> Result<&Map<String, Value>, Fail> {
    value
        .as_object()
        .ok_or_else(|| no_attribute(value, "items"))
}

/// The items of a Python `for item in value or []`.
pub(crate) fn iterate(value: Option<&Value>) -> Result<Vec<Value>, Fail> {
    match value {
        None => Ok(Vec::new()),
        Some(value) if !crate::python_tool::truthy(value) => Ok(Vec::new()),
        Some(Value::Array(items)) => Ok(items.clone()),
        Some(Value::Object(map)) => Ok(map.keys().cloned().map(Value::String).collect()),
        Some(Value::String(text)) => Ok(text.chars().map(|ch| Value::String(ch.into())).collect()),
        Some(other) => Err(python_error(
            "TypeError",
            format!("'{}' object is not iterable", type_name(other)),
        )),
    }
}

/// Python `needle in value`.
pub(crate) fn contains(value: &Value, needle: &str) -> Result<bool, Fail> {
    match value {
        Value::Array(items) => Ok(items.iter().any(|item| item.as_str() == Some(needle))),
        Value::Object(map) => Ok(map.contains_key(needle)),
        Value::String(text) => Ok(text.contains(needle)),
        other => Err(python_error(
            "TypeError",
            format!("argument of type '{}' is not iterable", type_name(other)),
        )),
    }
}

/// Python `value[:count]`.
pub(crate) fn prefix(value: &Value, count: usize) -> Result<Value, Fail> {
    match value {
        Value::Array(items) => Ok(items.iter().take(count).cloned().collect()),
        Value::String(text) => Ok(Value::String(text.chars().take(count).collect())),
        Value::Object(_) => Err(python_error(
            "KeyError",
            format!("slice(None, {count}, None)"),
        )),
        other => Err(python_error(
            "TypeError",
            format!("'{}' object is not subscriptable", type_name(other)),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn loads_matches_recorded_python_results() {
        let cases: Value =
            serde_json::from_str(include_str!("../fixtures/parity-units/json.json")).unwrap();
        for case in cases.as_array().unwrap() {
            let input = case["input"].as_str().unwrap();
            match loads(input) {
                Ok(value) => {
                    assert_eq!(repr(&value), case["repr"], "{input:?}");
                    assert_eq!(dumps(&value), case["dumps"], "{input:?}");
                    assert_eq!(dumps_ascii(&value), case["dumps_ascii"], "{input:?}");
                }
                Err(error) => {
                    assert_eq!(error.kind, case["raises"], "{input:?}");
                    assert_eq!(error.to_string(), case["message"], "{input:?}");
                }
            }
        }
    }

    #[test]
    fn values_a_json_value_cannot_hold_are_replaced() {
        assert_eq!(
            loads(r#"[NaN, -Infinity, 1e999, "\ud800"]"#).unwrap(),
            json!([null, null, null, "\u{fffd}"])
        );
        assert_eq!(loads_finite("[NaN]").unwrap_err().kind, "ValueError");
        let deep = "[".repeat(100_000);
        assert_eq!(loads(&deep).unwrap_err().kind, "RecursionError");
    }

    #[test]
    fn bytes_may_carry_a_byte_order_mark() {
        assert_eq!(loads_bytes(b"\xef\xbb\xbf{}").unwrap(), json!({}));
        assert_eq!(
            loads_bytes(b"\"\xff\"").unwrap_err().kind,
            "UnicodeDecodeError"
        );
    }
}
