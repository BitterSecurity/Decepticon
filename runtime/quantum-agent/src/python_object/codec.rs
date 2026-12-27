//! Python's `json.loads` and `json.dumps`, including the error texts tools show.

use quantum_agent_harness::prelude::Fail;

use crate::python_file::decode_utf8;
use crate::python_object::{Dict, Py};
use crate::python_tool::{MAX_JSON_DEPTH, python_error};
use crate::python_value::python_float;

const BLANKS: [char; 4] = [' ', '\t', '\n', '\r'];
const MAX_INT_DIGITS: usize = 4300;

/// Python `json.loads(text)`. Fails with `JSONDecodeError`, `ValueError` for a
/// too long integer, or `RecursionError`.
pub(crate) fn loads(text: &str) -> Result<Py, Fail> {
    Decoder {
        text,
        repeated_key: None,
    }
    .document()
}

/// Like [`loads`], but an object that names a key twice fails with the
/// exception `kind` as soon as the object ends.
pub(crate) fn loads_unique(text: &str, kind: &'static str) -> Result<Py, Fail> {
    Decoder {
        text,
        repeated_key: Some(kind),
    }
    .document()
}

/// Python `json.loads(data)` for bytes in UTF-8, with or without a BOM.
pub(crate) fn loads_bytes(data: &[u8]) -> Result<Py, Fail> {
    let data = data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(data);
    loads(decode_utf8(data)?)
}

/// True for the errors that Python's `except ValueError` catches.
pub(crate) fn is_value_error(error: &Fail) -> bool {
    matches!(
        error,
        Fail::Py(
            "ValueError" | "JSONDecodeError" | "UnicodeDecodeError" | "UnicodeEncodeError",
            _
        )
    )
}

pub(crate) fn is_decode_error(error: &Fail) -> bool {
    matches!(error, Fail::Py("JSONDecodeError", _))
}

struct Decoder<'a> {
    text: &'a str,
    /// The exception for a repeated key; without one the last value counts.
    repeated_key: Option<&'static str>,
}

/// A decoded value and the byte offset after it.
type Decoded<T> = Result<(T, usize), Fail>;

impl Decoder<'_> {
    fn document(&self) -> Result<Py, Fail> {
        if self.text.starts_with('\u{feff}') {
            return Err(self.error("Unexpected UTF-8 BOM (decode using utf-8-sig)", 0));
        }
        let (value, end) = self.value(self.skip_blanks(0), 0)?;
        let end = self.skip_blanks(end);
        if end != self.text.len() {
            return Err(self.error("Extra data", end));
        }
        Ok(value)
    }

    fn error(&self, message: &str, offset: usize) -> Fail {
        let before = &self.text[..offset];
        let line = before.matches('\n').count() + 1;
        let column = before
            .rsplit('\n')
            .next()
            .map_or(0, |last| last.chars().count())
            + 1;
        python_error(
            "JSONDecodeError",
            format!(
                "{message}: line {line} column {column} (char {})",
                before.chars().count()
            ),
        )
    }

    fn peek(&self, offset: usize) -> Option<u8> {
        self.text.as_bytes().get(offset).copied()
    }

    fn skip_blanks(&self, offset: usize) -> usize {
        let rest = &self.text[offset..];
        offset + rest.len() - rest.trim_start_matches(BLANKS).len()
    }

    fn value(&self, offset: usize, depth: usize) -> Decoded<Py> {
        if depth > MAX_JSON_DEPTH {
            return Err(python_error(
                "RecursionError",
                "maximum recursion depth exceeded while decoding a JSON value",
            ));
        }
        match self.peek(offset) {
            Some(b'"') => {
                let (text, end) = self.string(offset)?;
                Ok((Py::Str(text), end))
            }
            Some(b'{') => self.object(offset, depth),
            Some(b'[') => self.array(offset, depth),
            _ => match self.literal(offset) {
                Some(found) => Ok(found),
                None => self.number(offset),
            },
        }
    }

    fn literal(&self, offset: usize) -> Option<(Py, usize)> {
        let rest = &self.text[offset..];
        [
            ("null", Py::None),
            ("true", Py::Bool(true)),
            ("false", Py::Bool(false)),
            ("NaN", Py::Float(f64::NAN)),
            ("Infinity", Py::Float(f64::INFINITY)),
            ("-Infinity", Py::Float(f64::NEG_INFINITY)),
        ]
        .into_iter()
        .find(|(word, _)| rest.starts_with(word))
        .map(|(word, value)| (value, offset + word.len()))
    }

    fn digits(&self, offset: usize) -> usize {
        let rest = &self.text.as_bytes()[offset..];
        offset + rest.iter().take_while(|byte| byte.is_ascii_digit()).count()
    }

    fn number(&self, offset: usize) -> Decoded<Py> {
        let first = offset + usize::from(self.peek(offset) == Some(b'-'));
        let mut end = match self.peek(first) {
            Some(b'0') => first + 1,
            Some(b'1'..=b'9') => self.digits(first),
            _ => return Err(self.error("Expecting value", offset)),
        };
        let whole = end;
        if self.peek(end) == Some(b'.') && self.digits(end + 1) > end + 1 {
            end = self.digits(end + 1);
        }
        if matches!(self.peek(end), Some(b'e' | b'E')) {
            let sign = usize::from(matches!(self.peek(end + 1), Some(b'+' | b'-')));
            let start = end + 1 + sign;
            if start <= self.text.len() && self.digits(start) > start {
                end = self.digits(start);
            }
        }
        let token = &self.text[offset..end];
        if end > whole {
            return Ok((Py::Float(token.parse().unwrap_or(f64::NAN)), end));
        }
        if whole - first > MAX_INT_DIGITS {
            return Err(python_error(
                "ValueError",
                format!(
                    "Exceeds the limit ({MAX_INT_DIGITS} digits) for integer string conversion: value has {} digits; use sys.set_int_max_str_digits() to increase the limit",
                    whole - first
                ),
            ));
        }
        let digits = if token == "-0" { "0" } else { token };
        Ok((Py::Int(digits.into()), end))
    }

    fn array(&self, offset: usize, depth: usize) -> Decoded<Py> {
        let mut items = Vec::new();
        let mut next = self.skip_blanks(offset + 1);
        if self.peek(next) == Some(b']') {
            return Ok((Py::List(items), next + 1));
        }
        loop {
            let (item, end) = self.value(next, depth + 1)?;
            items.push(item);
            match self.after_item(end, b']', "array")? {
                (true, end) => return Ok((Py::List(items), end)),
                (false, start) => next = start,
            }
        }
    }

    /// Reads `,` or the closing byte; true means closed.
    fn after_item(&self, offset: usize, close: u8, kind: &str) -> Decoded<bool> {
        let comma = self.skip_blanks(offset);
        match self.peek(comma) {
            Some(byte) if byte == close => return Ok((true, comma + 1)),
            Some(b',') => {}
            _ => return Err(self.error("Expecting ',' delimiter", comma)),
        }
        let next = self.skip_blanks(comma + 1);
        if self.peek(next) == Some(close) {
            let message = format!("Illegal trailing comma before end of {kind}");
            return Err(self.error(&message, comma));
        }
        Ok((false, next))
    }

    fn object(&self, offset: usize, depth: usize) -> Decoded<Py> {
        let mut map = Dict::new();
        let mut repeated = false;
        let mut next = self.skip_blanks(offset + 1);
        if self.peek(next) == Some(b'}') {
            return Ok((Py::Dict(map), next + 1));
        }
        loop {
            if self.peek(next) != Some(b'"') {
                let message = "Expecting property name enclosed in double quotes";
                return Err(self.error(message, next));
            }
            let (key, end) = self.string(next)?;
            let colon = self.skip_blanks(end);
            if self.peek(colon) != Some(b':') {
                return Err(self.error("Expecting ':' delimiter", colon));
            }
            let (item, end) = self.value(self.skip_blanks(colon + 1), depth + 1)?;
            repeated |= map.insert(key, item).is_some();
            match self.after_item(end, b'}', "object")? {
                (true, end) => {
                    return match self.repeated_key.filter(|_| repeated) {
                        Some(kind) => Err(python_error(kind, "")),
                        None => Ok((Py::Dict(map), end)),
                    };
                }
                (false, start) => next = start,
            }
        }
    }

    fn string(&self, quote: usize) -> Decoded<String> {
        let mut out = String::new();
        let mut offset = quote + 1;
        loop {
            let rest = &self.text[offset..];
            let stop = rest
                .find(|ch: char| ch == '"' || ch == '\\' || ch < ' ')
                .ok_or_else(|| self.error("Unterminated string starting at", quote))?;
            out.push_str(&rest[..stop]);
            offset += stop;
            match self.peek(offset) {
                Some(b'"') => return Ok((out, offset + 1)),
                Some(b'\\') => {
                    let (ch, end) = self.escape(offset, quote)?;
                    out.push(ch);
                    offset = end;
                }
                _ => return Err(self.error("Invalid control character at", offset)),
            }
        }
    }

    fn escape(&self, backslash: usize, quote: usize) -> Decoded<char> {
        let ch = match self.peek(backslash + 1) {
            None => return Err(self.error("Unterminated string starting at", quote)),
            Some(b'u') => return self.unicode_escape(backslash),
            Some(byte @ (b'"' | b'\\' | b'/')) => char::from(byte),
            Some(b'b') => '\u{8}',
            Some(b'f') => '\u{c}',
            Some(b'n') => '\n',
            Some(b'r') => '\r',
            Some(b't') => '\t',
            Some(_) => return Err(self.error("Invalid \\escape", backslash)),
        };
        Ok((ch, backslash + 2))
    }

    fn unicode_escape(&self, backslash: usize) -> Decoded<char> {
        let end = backslash + 6;
        let code = self
            .hex(backslash)
            .ok_or_else(|| self.error("Invalid \\uXXXX escape", backslash + 1))?;
        let pair = (0xd800..0xdc00).contains(&code)
            && end + 6 < self.text.len()
            && self.text[end..].starts_with("\\u");
        if !pair {
            return Ok((char::from_u32(code).unwrap_or('\u{fffd}'), end));
        }
        let Some(low) = self.hex(end) else {
            return Err(self.error("Invalid \\uXXXX escape", end + 1));
        };
        if !(0xdc00..0xe000).contains(&low) {
            return Ok(('\u{fffd}', end));
        }
        let joined = 0x10000 + ((code - 0xd800) << 10) + (low - 0xdc00);
        Ok((char::from_u32(joined).unwrap_or('\u{fffd}'), end + 6))
    }

    /// The four hex digits after `\u`.
    fn hex(&self, backslash: usize) -> Option<u32> {
        let digits = self.text.get(backslash + 2..backslash + 6)?;
        if !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        u32::from_str_radix(digits, 16).ok()
    }
}

/// The `indent` and `separators` options of Python `json.dumps`.
#[derive(Clone, Copy, PartialEq)]
enum Layout {
    /// The defaults: `", "` and `": "` on one line.
    Spaced,
    /// `separators=(",", ":")`.
    Compact,
    /// `indent=2`.
    Indented,
}

/// Options of Python `json.dumps`.
#[derive(Clone, Copy)]
struct Style {
    layout: Layout,
    ensure_ascii: bool,
    sort_keys: bool,
}

/// Python `json.dumps(value, indent=2, ensure_ascii=False)`.
pub(crate) fn pretty(value: &Py) -> String {
    indented(value, false)
}

/// Python `json.dumps(value, indent=2, ensure_ascii=ensure_ascii)`.
pub(crate) fn indented(value: &Py, ensure_ascii: bool) -> String {
    dump(
        value,
        Style {
            layout: Layout::Indented,
            ensure_ascii,
            sort_keys: false,
        },
    )
}

/// Python `json.dumps(value, ensure_ascii=ensure_ascii)`.
pub(crate) fn one_line(value: &Py, ensure_ascii: bool) -> String {
    dump(
        value,
        Style {
            layout: Layout::Spaced,
            ensure_ascii,
            sort_keys: false,
        },
    )
}

/// Python `json.dumps(value, sort_keys=True)`.
pub(crate) fn one_line_sorted(value: &Py) -> String {
    dump(
        value,
        Style {
            layout: Layout::Spaced,
            ensure_ascii: true,
            sort_keys: true,
        },
    )
}

/// Python `json.dumps(value, indent=2, sort_keys=True)`.
pub(crate) fn indented_sorted(value: &Py) -> String {
    dump(
        value,
        Style {
            layout: Layout::Indented,
            ensure_ascii: true,
            sort_keys: true,
        },
    )
}

/// Python `json.dumps(value, separators=(",", ":"), sort_keys=True)`.
pub(crate) fn compact_sorted(value: &Py) -> String {
    dump(
        value,
        Style {
            layout: Layout::Compact,
            ensure_ascii: true,
            sort_keys: true,
        },
    )
}

/// The body httpx sends for `json=value`.
pub(crate) fn request_body(value: &Py) -> Result<String, Fail> {
    refuse_non_finite(value)?;
    Ok(dump(
        value,
        Style {
            layout: Layout::Compact,
            ensure_ascii: false,
            sort_keys: false,
        },
    ))
}

fn refuse_non_finite(value: &Py) -> Result<(), Fail> {
    match value {
        Py::Float(number) if !number.is_finite() => Err(python_error(
            "ValueError",
            format!(
                "Out of range float values are not JSON compliant: {}",
                python_float(*number)
            ),
        )),
        Py::List(items) => items.iter().try_for_each(refuse_non_finite),
        Py::Dict(map) => map.values().try_for_each(refuse_non_finite),
        _ => Ok(()),
    }
}

fn dump(value: &Py, style: Style) -> String {
    let mut out = String::new();
    write_value(&mut out, value, style, 0);
    out
}

fn write_value(out: &mut String, value: &Py, style: Style, depth: usize) {
    match value {
        Py::None => out.push_str("null"),
        Py::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
        Py::Int(digits) => out.push_str(digits),
        Py::Float(number) => out.push_str(&float_text(*number)),
        Py::Str(text) => write_string(out, text, style.ensure_ascii),
        Py::List(items) if items.is_empty() => out.push_str("[]"),
        Py::Dict(map) if map.is_empty() => out.push_str("{}"),
        Py::List(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                separate(out, index, style, depth + 1);
                write_value(out, item, style, depth + 1);
            }
            close(out, ']', style, depth);
        }
        Py::Dict(map) => {
            let mut entries: Vec<_> = map.iter().collect();
            if style.sort_keys {
                entries.sort_by_key(|(key, _)| *key);
            }
            out.push('{');
            for (index, (key, item)) in entries.into_iter().enumerate() {
                separate(out, index, style, depth + 1);
                write_string(out, key, style.ensure_ascii);
                out.push_str(if style.layout == Layout::Compact {
                    ":"
                } else {
                    ": "
                });
                write_value(out, item, style, depth + 1);
            }
            close(out, '}', style, depth);
        }
    }
}

fn separate(out: &mut String, index: usize, style: Style, depth: usize) {
    if index > 0 {
        out.push_str(if style.layout == Layout::Spaced {
            ", "
        } else {
            ","
        });
    }
    new_line(out, style, depth);
}

fn close(out: &mut String, bracket: char, style: Style, depth: usize) {
    new_line(out, style, depth);
    out.push(bracket);
}

fn new_line(out: &mut String, style: Style, depth: usize) {
    if style.layout == Layout::Indented {
        out.push('\n');
        out.push_str(&"  ".repeat(depth));
    }
}

fn float_text(number: f64) -> String {
    if number.is_nan() {
        "NaN".into()
    } else if number.is_infinite() {
        if number > 0.0 {
            "Infinity".into()
        } else {
            "-Infinity".into()
        }
    } else {
        python_float(number)
    }
}

fn write_string(out: &mut String, text: &str, ensure_ascii: bool) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            ch if ch < ' ' || (ensure_ascii && ch > '~') => {
                let mut units = [0; 2];
                for unit in ch.encode_utf16(&mut units) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
            ch => out.push(ch),
        }
    }
    out.push('"');
}
