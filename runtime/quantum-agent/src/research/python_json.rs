//! JSON parsing with the error texts of Python's `json.loads`.

use serde_json::Value;

use super::python_text::reprint_numbers;

/// `serde_json` accepts no deeper nesting either.
const MAX_DEPTH: usize = 128;

/// Python `json.loads(text)`, or the text of its `JSONDecodeError`. Unlike
/// Python this takes no `NaN`, `Infinity` or half of a surrogate pair.
pub(crate) fn parse(text: &str) -> Result<Value, String> {
    let mut value = serde_json::from_str(text).map_err(|error| {
        let mut scanner = Scanner {
            chars: text.chars().collect(),
            at: 0,
        };
        match scanner.document() {
            Err(Some((message, at))) => scanner.describe(message, at),
            _ => error.to_string(),
        }
    })?;
    reprint_numbers(&mut value);
    Ok(value)
}

/// A message with its position, or `None` past the nesting limit.
type Stop = Option<(&'static str, usize)>;

struct Scanner {
    chars: Vec<char>,
    at: usize,
}

impl Scanner {
    fn describe(&self, message: &str, at: usize) -> String {
        let before = &self.chars[..at];
        let line = before.iter().filter(|ch| **ch == '\n').count() + 1;
        let column = match before.iter().rposition(|ch| *ch == '\n') {
            Some(newline) => at - newline,
            None => at + 1,
        };
        format!("{message}: line {line} column {column} (char {at})")
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.at).copied()
    }

    fn skip_space(&mut self) {
        while matches!(self.peek(), Some(' ' | '\t' | '\n' | '\r')) {
            self.at += 1;
        }
    }

    fn document(&mut self) -> Result<(), Stop> {
        if self.peek() == Some('\u{feff}') {
            return Err(Some(("Unexpected UTF-8 BOM (decode using utf-8-sig)", 0)));
        }
        self.skip_space();
        self.value(0)?;
        self.skip_space();
        if self.at < self.chars.len() {
            return Err(Some(("Extra data", self.at)));
        }
        Ok(())
    }

    fn value(&mut self, depth: usize) -> Result<(), Stop> {
        if depth > MAX_DEPTH {
            return Err(None);
        }
        match self.peek() {
            Some('"') => self.string(),
            Some('{') => self.items(depth, '}'),
            Some('[') => self.items(depth, ']'),
            _ => self.literal(),
        }
    }

    /// The members of an object or the elements of an array.
    fn items(&mut self, depth: usize, close: char) -> Result<(), Stop> {
        self.at += 1;
        self.skip_space();
        if self.peek() == Some(close) {
            self.at += 1;
            return Ok(());
        }
        loop {
            if close == '}' {
                self.key()?;
            }
            self.value(depth + 1)?;
            self.skip_space();
            let comma = self.at;
            match self.peek() {
                Some(',') => self.at += 1,
                Some(ch) if ch == close => {
                    self.at += 1;
                    return Ok(());
                }
                _ => return Err(Some(("Expecting ',' delimiter", comma))),
            }
            self.skip_space();
            if self.peek() == Some(close) {
                let message = if close == '}' {
                    "Illegal trailing comma before end of object"
                } else {
                    "Illegal trailing comma before end of array"
                };
                return Err(Some((message, comma)));
            }
        }
    }

    fn key(&mut self) -> Result<(), Stop> {
        if self.peek() != Some('"') {
            let message = "Expecting property name enclosed in double quotes";
            return Err(Some((message, self.at)));
        }
        self.string()?;
        self.skip_space();
        if self.peek() != Some(':') {
            return Err(Some(("Expecting ':' delimiter", self.at)));
        }
        self.at += 1;
        self.skip_space();
        Ok(())
    }

    fn string(&mut self) -> Result<(), Stop> {
        let start = self.at;
        loop {
            self.at += 1;
            match self.peek() {
                None => return Err(Some(("Unterminated string starting at", start))),
                Some('"') => {
                    self.at += 1;
                    return Ok(());
                }
                Some('\\') => self.escape(start)?,
                Some(ch) if ch < ' ' => {
                    return Err(Some(("Invalid control character at", self.at)));
                }
                Some(_) => {}
            }
        }
    }

    /// Leaves the position on the last character of the escape.
    fn escape(&mut self, start: usize) -> Result<(), Stop> {
        let backslash = self.at;
        self.at += 1;
        match self.peek() {
            None => Err(Some(("Unterminated string starting at", start))),
            Some('"' | '\\' | '/' | 'b' | 'f' | 'n' | 'r' | 't') => Ok(()),
            Some('u') => {
                let digits = self.chars.iter().skip(self.at + 1).take(4);
                if digits.filter(|ch| ch.is_ascii_hexdigit()).count() < 4 {
                    return Err(Some(("Invalid \\uXXXX escape", self.at)));
                }
                self.at += 4;
                Ok(())
            }
            Some(_) => Err(Some(("Invalid \\escape", backslash))),
        }
    }

    fn literal(&mut self) -> Result<(), Stop> {
        for word in ["null", "true", "false"] {
            let end = self.at + word.len();
            if self
                .chars
                .get(self.at..end)
                .is_some_and(|found| found.iter().copied().eq(word.chars()))
            {
                self.at = end;
                return Ok(());
            }
        }
        self.number()
    }

    fn number(&mut self) -> Result<(), Stop> {
        let start = self.at;
        if self.peek() == Some('-') {
            self.at += 1;
        }
        if self.peek() == Some('0') {
            self.at += 1;
        } else if self.digits() == 0 {
            self.at = start;
            return Err(Some(("Expecting value", start)));
        }
        let whole = self.at;
        if self.peek() == Some('.') {
            self.at += 1;
            if self.digits() == 0 {
                self.at = whole;
                return Ok(());
            }
        }
        self.exponent();
        Ok(())
    }

    fn exponent(&mut self) {
        let end = self.at;
        if matches!(self.peek(), Some('e' | 'E')) {
            self.at += 1;
            if matches!(self.peek(), Some('+' | '-')) {
                self.at += 1;
            }
            if self.digits() == 0 {
                self.at = end;
            }
        }
    }

    fn digits(&mut self) -> usize {
        let start = self.at;
        while self.peek().is_some_and(|ch| ch.is_ascii_digit()) {
            self.at += 1;
        }
        self.at - start
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::research::recon_replay::each_unit;

    const UNITS: &str = include_str!("../../fixtures/parity-units/recon_text.json");

    #[test]
    fn results_match_recorded_python_calls() {
        each_unit(UNITS, "json_loads", |args, expected| {
            let text = args[0].as_str().unwrap();
            match parse(text) {
                Ok(value) => assert_eq!(value, *expected, "{text}"),
                Err(message) => {
                    assert_eq!(expected["raises"], "JSONDecodeError", "{text}: {message}");
                    assert_eq!(message, expected["message"].as_str().unwrap(), "{text}");
                }
            }
        });
    }

    #[test]
    fn deep_nesting_is_an_error() {
        assert!(parse(&"[".repeat(100_000)).is_err());
    }
}
