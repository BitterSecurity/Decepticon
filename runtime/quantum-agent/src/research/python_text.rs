//! Python `re`, `str` and iteration behaviour that Rust's own versions do not share.

use fancy_regex::{Captures, Regex, RegexBuilder};
use quantum_agent_harness::prelude::Fail;
use serde_json::{Map, Value, json};

use crate::evidence::python_repr;
use crate::python_tool::{python_error, truthy, type_name};

/// Python's `\w` for `str` patterns; Rust's also takes marks and joiners.
const WORD: &str = r"\p{L}\p{N}_";
/// Python's `\s` also takes the ASCII separators.
const SPACE: &str = r"\s\x1c-\x1f";
/// Python folds these two to `i` when it ignores case; Rust does not.
const DOTTED_I: &str = "\u{130}\u{131}";

/// Compiles a fixed Python pattern so that it matches the same text.
pub(crate) fn regex(pattern: &str) -> Regex {
    let (pattern, ignore_case) = match pattern.strip_prefix("(?i)") {
        Some(rest) => (rest, true),
        None => (pattern, false),
    };
    RegexBuilder::new(&translate(pattern, ignore_case))
        .case_insensitive(ignore_case)
        .backtrack_limit(usize::MAX)
        .build()
        .expect("valid pattern")
}

fn translate(pattern: &str, ignore_case: bool) -> String {
    let mut out = String::new();
    let mut class_start = None;
    let mut chars = pattern.chars();
    while let Some(ch) = chars.next() {
        match (ch, class_start) {
            ('\\', _) => push_escape(&mut out, chars.next(), class_start.is_some()),
            ('[', None) => {
                class_start = Some(out.len());
                out.push('[');
            }
            (']', Some(start)) => {
                let class = &out[start + 1..];
                let at = start + 1 + usize::from(class.starts_with('^'));
                let has_i = ["a-z", "A-Z", "i", "I"].iter().any(|i| class.contains(i));
                if ignore_case && has_i {
                    out.insert_str(at, DOTTED_I);
                }
                out.push(']');
                class_start = None;
            }
            ('$', None) => out.push_str(r"(?=\n?\z)"),
            ('i' | 'I', None) if ignore_case => out.push_str(&format!("[i{DOTTED_I}]")),
            _ => out.push(ch),
        }
    }
    out
}

fn push_escape(out: &mut String, escaped: Option<char>, in_class: bool) {
    match (escaped, in_class) {
        (Some('w'), true) => out.push_str(WORD),
        (Some('w'), false) => out.push_str(&format!("[{WORD}]")),
        (Some('s'), true) => out.push_str(SPACE),
        (Some('s'), false) => out.push_str(&format!("[{SPACE}]")),
        (Some('b'), false) => out.push_str(&format!(
            "(?:(?<=[{WORD}])(?![{WORD}])|(?<![{WORD}])(?=[{WORD}]))"
        )),
        (Some(other), _) => {
            out.push('\\');
            out.push(other);
        }
        (None, _) => out.push('\\'),
    }
}

/// Python `pattern.search(text)`.
pub(crate) fn search<'t>(
    pattern: &Regex,
    text: &'t str,
) -> Result<Option<Captures<'t, str>>, Fail> {
    pattern.captures(text).map_err(regex_error)
}

pub(crate) fn regex_error(error: fancy_regex::Error) -> Fail {
    python_error("RuntimeError", error.to_string())
}

/// Python `str.splitlines()`.
pub(crate) fn split_lines(text: &str) -> Vec<&str> {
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
        let after = &rest[end..];
        rest = after.strip_prefix("\r\n").unwrap_or_else(|| {
            let mut chars = after.chars();
            chars.next();
            chars.as_str()
        });
    }
    if !rest.is_empty() {
        lines.push(rest);
    }
    lines
}

/// Python `text[:limit]`.
pub(crate) fn prefix(text: &str, limit: usize) -> &str {
    text.char_indices()
        .nth(limit)
        .map_or(text, |(end, _)| &text[..end])
}

/// Python `str(value)`.
pub(crate) fn to_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => python_repr(other),
    }
}

/// The values of a Python `for item in value`.
pub(crate) fn iterate(value: &Value) -> Result<Vec<Value>, Fail> {
    match value {
        Value::Array(items) => Ok(items.clone()),
        Value::Object(map) => Ok(map.keys().map(|key| json!(key)).collect()),
        Value::String(text) => Ok(text.chars().map(|ch| json!(ch.to_string())).collect()),
        other => Err(python_error(
            "TypeError",
            format!("'{}' object is not iterable", type_name(other)),
        )),
    }
}

/// Python `map.get(key, default)`.
pub(crate) fn get_or(map: &Map<String, Value>, key: &str, default: Value) -> Value {
    map.get(key).cloned().unwrap_or(default)
}

/// Python `map.get(key) or None`: the value when it counts as true.
pub(crate) fn get_true<'a>(map: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    map.get(key).filter(|value| truthy(value))
}

/// The string behind a Python `value.method()` that only `str` has.
pub(crate) fn text_method<'a>(value: &'a Value, method: &str) -> Result<&'a str, Fail> {
    value.as_str().ok_or_else(|| {
        python_error(
            "AttributeError",
            format!("'{}' object has no attribute '{method}'", type_name(value)),
        )
    })
}

/// Rewrites numbers read from JSON the way Python prints them again.
pub(crate) fn reprint_numbers(value: &mut Value) {
    match value {
        Value::Number(number) if number.to_string() == "-0" => *number = 0.into(),
        Value::Number(number) if number.to_string().contains(['.', 'e', 'E']) => {
            if let Some(float) = number.as_f64().and_then(serde_json::Number::from_f64) {
                *number = float;
            }
        }
        Value::Array(items) => items.iter_mut().for_each(reprint_numbers),
        Value::Object(map) => map.values_mut().for_each(reprint_numbers),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::research::recon_replay::each_unit;

    const UNITS: &str = include_str!("../../fixtures/parity-units/recon_text.json");

    #[test]
    fn searches_match_recorded_python_calls() {
        each_unit(UNITS, "search", |args, expected| {
            let (pattern, text) = (args[0].as_str().unwrap(), args[1].as_str().unwrap());
            let compiled = regex(pattern);
            let found = search(&compiled, text).unwrap().map(|captures| {
                let found = captures.get(0).unwrap();
                let chars = |end: usize| text[..end].chars().count();
                [chars(found.start()), chars(found.end())]
            });
            assert_eq!(json!(found), *expected, "{pattern} on {text:?}");
        });
    }

    #[test]
    fn lines_match_recorded_python_calls() {
        each_unit(UNITS, "split_lines", |args, expected| {
            assert_eq!(json!(split_lines(args[0].as_str().unwrap())), *expected);
        });
    }
}
