//! Python's `json.loads`, file access and their error messages, for ported tools
//! that show those messages to the model.

use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use quantum_agent_harness::prelude::Fail;
use serde_json::{Map, Number, Value};

use crate::evidence::{python_repr, python_repr_str};
use crate::python_tool::python_error;
use crate::research::shared_notes::dump_string;

/// The classes `except OSError` catches, as produced by [`os_fail`].
pub(crate) const OS_ERRORS: [&str; 5] = [
    "OSError",
    "FileNotFoundError",
    "PermissionError",
    "IsADirectoryError",
    "NotADirectoryError",
];
const JSON_ERROR: &str = "JSONDecodeError";
/// Nesting Python would still accept; deeper input risks this thread's stack.
const MAX_DEPTH: usize = 500;

/// Python `except (OSError, <kinds>) as e`: gives `str(e)`, or passes the error on.
pub(crate) fn caught(error: Fail, kinds: &[&str]) -> Result<String, Fail> {
    match error {
        Fail::Py(kind, message) if OS_ERRORS.contains(&kind) || kinds.contains(&kind) => {
            Ok(message)
        }
        other => Err(other),
    }
}

/// Python `pathlib.Path(text)`, which drops `.` parts and repeated slashes.
pub(crate) fn python_path(text: &str) -> PathBuf {
    let path: PathBuf = Path::new(text).components().collect();
    if path.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        path
    }
}

/// Python `Path(text).resolve()`: links are followed, missing parts are kept.
pub(crate) fn resolve(text: &str) -> Result<PathBuf, Fail> {
    let start = std::env::current_dir().map_err(|error| os_fail(&error, Path::new(".")))?;
    let mut resolved = PathBuf::new();
    for part in start.join(text).components() {
        match part {
            Component::ParentDir => {
                resolved.pop();
            }
            part => resolved.push(part),
        }
        if resolved.is_symlink()
            && let Ok(target) = resolved.canonicalize()
        {
            resolved = target;
        }
    }
    Ok(resolved)
}

/// The paths in a directory, in the order the system lists them.
pub(crate) fn read_dir(path: &Path) -> Result<Vec<PathBuf>, Fail> {
    fs::read_dir(path)
        .and_then(|entries| entries.map(|entry| Ok(entry?.path())).collect())
        .map_err(|error| os_fail(&error, path))
}

fn os_fail(error: &std::io::Error, path: &Path) -> Fail {
    let kind = match error.kind() {
        ErrorKind::NotFound => "FileNotFoundError",
        ErrorKind::PermissionDenied => "PermissionError",
        ErrorKind::IsADirectory => "IsADirectoryError",
        ErrorKind::NotADirectory => "NotADirectoryError",
        _ => "OSError",
    };
    let text = error.to_string();
    let reason = text.split(" (os error").next().unwrap_or(&text);
    let path = python_repr_str(&path.to_string_lossy());
    let message = match error.raw_os_error() {
        Some(code) => format!("[Errno {code}] {reason}: {path}"),
        None => text.clone(),
    };
    python_error(kind, message)
}

pub(crate) fn read_bytes(path: &Path) -> Result<Vec<u8>, Fail> {
    fs::read(path).map_err(|error| os_fail(&error, path))
}

fn decode(bytes: Vec<u8>) -> Result<String, Fail> {
    String::from_utf8(bytes).map_err(|error| {
        let start = error.utf8_error().valid_up_to();
        let bytes = error.as_bytes();
        let (end, reason) = match error.utf8_error().error_len() {
            None => (bytes.len(), "unexpected end of data"),
            Some(length) if matches!(bytes[start], 0xc2..=0xf4) => {
                (start + length, "invalid continuation byte")
            }
            Some(length) => (start + length, "invalid start byte"),
        };
        let place = if end - start == 1 {
            format!("byte 0x{:02x} in position {start}", bytes[start])
        } else {
            format!("bytes in position {start}-{}", end - 1)
        };
        python_error(
            "UnicodeDecodeError",
            format!("'utf-8' codec can't decode {place}: {reason}"),
        )
    })
}

fn universal_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// Python `path.read_text(encoding="utf-8")`.
pub(crate) fn read_text(path: &Path) -> Result<String, Fail> {
    decode(read_bytes(path)?).map(|text| universal_newlines(&text))
}

/// Python `path.read_text(encoding="utf-8", errors="replace")`.
pub(crate) fn read_text_lossy(path: &Path) -> Result<String, Fail> {
    Ok(universal_newlines(&String::from_utf8_lossy(&read_bytes(
        path,
    )?)))
}

/// Python `str.splitlines()`.
pub(crate) fn splitlines(text: &str) -> Vec<&str> {
    let is_break = |ch: char| {
        matches!(
            ch,
            '\n' | '\r' | '\u{b}' | '\u{c}' | '\u{1c}'
                ..='\u{1e}' | '\u{85}' | '\u{2028}' | '\u{2029}'
        )
    };
    let mut lines = Vec::new();
    let mut rest = text;
    while let Some(end) = rest.find(is_break) {
        lines.push(&rest[..end]);
        let ended = &rest[end..];
        let width = if ended.starts_with("\r\n") {
            2
        } else {
            ended.chars().next().map_or(1, char::len_utf8)
        };
        rest = &ended[width..];
    }
    if !rest.is_empty() {
        lines.push(rest);
    }
    lines
}

/// Python `json.dumps(value)`: one line, ASCII only. Unlike `dump_line`, it keeps
/// integers beyond 64 bits exact.
pub(crate) fn dumps(value: &Value) -> String {
    match value {
        Value::String(text) => dump_string(text, true),
        Value::Array(items) => {
            let items: Vec<_> = items.iter().map(dumps).collect();
            format!("[{}]", items.join(", "))
        }
        Value::Object(map) => {
            let items: Vec<_> = map
                .iter()
                .map(|(key, item)| format!("{}: {}", dump_string(key, true), dumps(item)))
                .collect();
            format!("{{{}}}", items.join(", "))
        }
        Value::Null => "null".into(),
        Value::Bool(flag) => flag.to_string(),
        // Floats print alike in `json.dumps` and `repr`.
        Value::Number(_) => python_repr(value),
    }
}

/// Python `json.loads`. JSON values that Rust cannot hold differ: `NaN` and
/// infinities become `null`, unpaired surrogates become U+FFFD.
pub(crate) fn loads(text: &str) -> Result<Value, Fail> {
    let mut decoder = Decoder {
        text: text.chars().collect(),
        at: 0,
    };
    if decoder.peek() == Some('\u{feff}') {
        return Err(decoder.error("Unexpected UTF-8 BOM (decode using utf-8-sig)", 0));
    }
    decoder.space();
    let value = decoder.value(0)?;
    decoder.space();
    if decoder.at != decoder.text.len() {
        return Err(decoder.error("Extra data", decoder.at));
    }
    Ok(value)
}

struct Decoder {
    text: Vec<char>,
    at: usize,
}

impl Decoder {
    fn peek(&self) -> Option<char> {
        self.text.get(self.at).copied()
    }

    fn space(&mut self) {
        while matches!(self.peek(), Some(' ' | '\t' | '\n' | '\r')) {
            self.at += 1;
        }
    }

    fn error(&self, reason: &str, at: usize) -> Fail {
        let before = &self.text[..at.min(self.text.len())];
        let line = before.iter().filter(|ch| **ch == '\n').count() + 1;
        let column = match before.iter().rposition(|ch| *ch == '\n') {
            Some(newline) => at - newline,
            None => at + 1,
        };
        python_error(
            JSON_ERROR,
            format!("{reason}: line {line} column {column} (char {at})"),
        )
    }

    fn literal(&mut self, word: &str) -> bool {
        let found = self.text[self.at..]
            .iter()
            .copied()
            .take(word.len())
            .eq(word.chars());
        if found {
            self.at += word.len();
        }
        found
    }

    fn value(&mut self, depth: usize) -> Result<Value, Fail> {
        if depth > MAX_DEPTH {
            return Err(python_error(
                "RecursionError",
                "maximum recursion depth exceeded while decoding a JSON document",
            ));
        }
        match self.peek() {
            Some('"') => self.string().map(Value::String),
            Some('{') => self.object(depth),
            Some('[') => self.array(depth),
            _ => self.scalar(),
        }
    }

    fn scalar(&mut self) -> Result<Value, Fail> {
        for (word, value) in [
            ("null", Value::Null),
            ("true", Value::Bool(true)),
            ("false", Value::Bool(false)),
            ("NaN", Value::Null),
            ("Infinity", Value::Null),
            ("-Infinity", Value::Null),
        ] {
            if self.literal(word) {
                return Ok(value);
            }
        }
        self.number()
    }

    fn digits(&self, from: usize) -> usize {
        self.text[from..]
            .iter()
            .take_while(|ch| ch.is_ascii_digit())
            .count()
    }

    fn number(&mut self) -> Result<Value, Fail> {
        let start = self.at;
        let mut end = start + usize::from(self.peek() == Some('-'));
        let whole = self.digits(end);
        if whole == 0 {
            return Err(self.error("Expecting value", start));
        }
        end += if self.text[end] == '0' { 1 } else { whole };
        let integer_end = end;
        if self.text.get(end) == Some(&'.') && self.digits(end + 1) > 0 {
            end += 1 + self.digits(end + 1);
        }
        if matches!(self.text.get(end), Some('e' | 'E')) {
            let sign = usize::from(matches!(self.text.get(end + 1), Some('+' | '-')));
            let digits = self.digits((end + 1 + sign).min(self.text.len()));
            if digits > 0 {
                end += 1 + sign + digits;
            }
        }
        self.at = end;
        let raw: String = self.text[start..end].iter().collect();
        if end != integer_end {
            let float = raw.parse().ok().and_then(Number::from_f64);
            return Ok(float.map_or(Value::Null, Value::Number));
        }
        let raw = if raw == "-0" { "0" } else { &raw };
        serde_json::from_str(raw).map_err(|_| self.error("Expecting value", start))
    }

    fn string(&mut self) -> Result<String, Fail> {
        let begin = self.at;
        self.at += 1;
        let mut out = String::new();
        loop {
            let unterminated = "Unterminated string starting at";
            match self.peek() {
                None => return Err(self.error(unterminated, begin)),
                Some('"') => {
                    self.at += 1;
                    return Ok(out);
                }
                Some('\\') if self.at + 1 == self.text.len() => {
                    return Err(self.error(unterminated, begin));
                }
                Some('\\') => out.push(self.escape()?),
                Some(ch) if ch < ' ' => {
                    return Err(self.error("Invalid control character at", self.at));
                }
                Some(ch) => {
                    out.push(ch);
                    self.at += 1;
                }
            }
        }
    }

    fn escape(&mut self) -> Result<char, Fail> {
        let start = self.at;
        let plain = match self.text[start + 1] {
            ch @ ('"' | '\\' | '/') => ch,
            'b' => '\u{8}',
            'f' => '\u{c}',
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            'u' => return self.unicode_escape(),
            _ => return Err(self.error("Invalid \\escape", start)),
        };
        self.at += 2;
        Ok(plain)
    }

    fn hex_unit(&self, at: usize) -> Result<u32, Fail> {
        let digits = self.text.get(at..at + 4).unwrap_or(&[]);
        let unit = digits
            .iter()
            .try_fold(0, |unit, ch| Some(unit * 16 + ch.to_digit(16)?));
        match unit {
            Some(unit) if digits.len() == 4 => Ok(unit),
            _ => Err(self.error("Invalid \\uXXXX escape", at - 1)),
        }
    }

    fn unicode_escape(&mut self) -> Result<char, Fail> {
        let first = self.hex_unit(self.at + 2)?;
        self.at += 6;
        if (0xd800..0xdc00).contains(&first)
            && self.peek() == Some('\\')
            && self.text.get(self.at + 1) == Some(&'u')
        {
            let second = self.hex_unit(self.at + 2)?;
            if (0xdc00..0xe000).contains(&second) {
                self.at += 6;
                let code = 0x10000 + ((first - 0xd800) << 10) + (second - 0xdc00);
                return Ok(char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER));
            }
        }
        Ok(char::from_u32(first).unwrap_or(char::REPLACEMENT_CHARACTER))
    }

    /// After one item: true when another follows, false at the closing bracket.
    fn more(&mut self, close: char, container: &str) -> Result<bool, Fail> {
        self.space();
        let comma = self.at;
        match self.peek() {
            Some(ch) if ch == close => {
                self.at += 1;
                return Ok(false);
            }
            Some(',') => self.at += 1,
            _ => return Err(self.error("Expecting ',' delimiter", comma)),
        }
        self.space();
        if self.peek() == Some(close) {
            let reason = format!("Illegal trailing comma before end of {container}");
            return Err(self.error(&reason, comma));
        }
        Ok(true)
    }

    fn array(&mut self, depth: usize) -> Result<Value, Fail> {
        self.at += 1;
        self.space();
        let mut items = Vec::new();
        if self.peek() == Some(']') {
            self.at += 1;
            return Ok(Value::Array(items));
        }
        loop {
            items.push(self.value(depth + 1)?);
            if !self.more(']', "array")? {
                return Ok(Value::Array(items));
            }
        }
    }

    fn object(&mut self, depth: usize) -> Result<Value, Fail> {
        self.at += 1;
        self.space();
        let mut map = Map::new();
        if self.peek() == Some('}') {
            self.at += 1;
            return Ok(Value::Object(map));
        }
        loop {
            if self.peek() != Some('"') {
                let reason = "Expecting property name enclosed in double quotes";
                return Err(self.error(reason, self.at));
            }
            let key = self.string()?;
            self.space();
            if self.peek() != Some(':') {
                return Err(self.error("Expecting ':' delimiter", self.at));
            }
            self.at += 1;
            self.space();
            map.insert(key, self.value(depth + 1)?);
            if !self.more('}', "object")? {
                return Ok(Value::Object(map));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn text_and_json_match_recorded_python_calls() {
        let recorded: Value =
            serde_json::from_str(include_str!("../fixtures/parity-units/python_values.json"))
                .unwrap();
        for case in recorded["loads"].as_array().unwrap() {
            let actual = match loads(case["text"].as_str().unwrap()) {
                Ok(value) => json!({"dumps": dumps(&value)}),
                Err(Fail::Py(kind, message)) => json!({"raises": kind, "message": message}),
                Err(other) => panic!("{other:?}"),
            };
            assert_eq!(actual, case["expected"], "{}", case["text"]);
        }
        let workspace = tempfile::tempdir().unwrap();
        for case in recorded["read_text"].as_array().unwrap() {
            let path = workspace.path().join("case");
            let bytes: Vec<u8> = serde_json::from_value(case["bytes"].clone()).unwrap();
            fs::write(&path, bytes).unwrap();
            let actual = match read_text(&path) {
                Ok(text) => json!({"lines": splitlines(&text)}),
                Err(Fail::Py(kind, message)) => json!({"raises": kind, "message": message}),
                Err(other) => panic!("{other:?}"),
            };
            assert_eq!(actual, case["expected"], "{}", case["bytes"]);
        }
    }

    #[test]
    fn deep_nesting_is_an_error_not_a_crash() {
        let nested = format!("{}{}", "[".repeat(100_000), "]".repeat(100_000));
        assert!(matches!(loads(&nested), Err(Fail::Py("RecursionError", _))));
    }
}
