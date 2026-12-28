//! JavaScript string, number and JSON semantics the original client relies on.
//!
//! JS strings are UTF-16: lengths, slices and cursor offsets count code units.

use serde_json::{Number, Value};

/// JS whitespace as matched by `String.prototype.trim` and `\s`.
pub fn is_space(ch: char) -> bool {
    ch == '\u{feff}' || (ch != '\u{85}' && ch.is_whitespace())
}

pub fn trim(text: &str) -> &str {
    text.trim_matches(is_space)
}

pub fn trim_start(text: &str) -> &str {
    text.trim_start_matches(is_space)
}

pub fn trim_end(text: &str) -> &str {
    text.trim_end_matches(is_space)
}

/// `text.split(/\s+/)`, including the empty leading or trailing fields.
pub fn split_space(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((index, ch)) = chars.next() {
        if !is_space(ch) {
            continue;
        }
        parts.push(&text[start..index]);
        start = index + ch.len_utf8();
        while let Some((next, _)) = chars.next_if(|(_, next)| is_space(*next)) {
            start = next + text[next..].chars().next().map_or(0, char::len_utf8);
        }
    }
    parts.push(&text[start..]);
    parts
}

/// `text.length`.
pub fn len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `text.slice(start, end)` for non-negative offsets. A split surrogate pair
/// becomes U+FFFD, which is what the original prints for a lone surrogate.
pub fn slice(text: &str, start: usize, end: usize) -> String {
    let units: Vec<u16> = text
        .encode_utf16()
        .skip(start)
        .take(end.saturating_sub(start))
        .collect();
    String::from_utf16_lossy(&units)
}

/// `text.slice(start)`.
pub fn slice_from(text: &str, start: usize) -> String {
    slice(text, start, usize::MAX)
}

/// `text.slice(-count)`.
pub fn slice_last(text: &str, count: usize) -> String {
    slice_from(text, len(text).saturating_sub(count))
}

/// `text.padEnd(width)`.
pub fn pad_end(text: &str, width: usize) -> String {
    format!("{text}{}", " ".repeat(width.saturating_sub(len(text))))
}

/// `String(number)`.
pub fn number(value: f64) -> String {
    if value.is_nan() {
        return "NaN".into();
    }
    if value.is_infinite() {
        return if value > 0.0 { "Infinity" } else { "-Infinity" }.into();
    }
    if value == 0.0 {
        return "0".into();
    }
    let magnitude = value.abs();
    if (1e-6..1e21).contains(&magnitude) {
        return format!("{value}");
    }
    let text = format!("{value:e}");
    match text.split_once('e') {
        Some((mantissa, exponent)) if !exponent.starts_with('-') => {
            format!("{mantissa}e+{exponent}")
        }
        _ => text,
    }
}

/// `Number(text)`.
pub fn to_number(text: &str) -> f64 {
    let text = trim(text);
    let radix = |prefix: [&str; 2], radix| {
        let digits = prefix.iter().find_map(|prefix| text.strip_prefix(prefix))?;
        let valid = !digits.is_empty() && digits.chars().all(|ch| ch.is_digit(radix));
        Some(if valid {
            u64::from_str_radix(digits, radix).map_or(f64::INFINITY, |value| value as f64)
        } else {
            f64::NAN
        })
    };
    if text.is_empty() {
        return 0.0;
    }
    if let Some(value) = radix(["0x", "0X"], 16)
        .or_else(|| radix(["0o", "0O"], 8))
        .or_else(|| radix(["0b", "0B"], 2))
    {
        return value;
    }
    match text.trim_start_matches(['+', '-']) {
        "Infinity" => {}
        // Rust also accepts these words in any case.
        other if other.starts_with(|ch: char| ch.is_ascii_alphabetic()) => return f64::NAN,
        _ => {}
    }
    text.parse().unwrap_or(f64::NAN)
}

/// `String(value)` for a parsed JSON value.
pub fn string(value: &Value) -> String {
    match value {
        Value::Null => "null".into(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(raw) => number_text(raw),
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| {
                if item.is_null() {
                    String::new()
                } else {
                    string(item)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".into(),
    }
}

fn number_text(raw: &Number) -> String {
    match (raw.as_i64(), raw.as_u64(), raw.as_f64()) {
        (Some(value), _, _) => value.to_string(),
        (_, Some(value), _) => value.to_string(),
        (_, _, Some(value)) => number(value),
        _ => raw.to_string(),
    }
}

/// JS truthiness of a parsed JSON value.
pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(raw) => raw.as_f64().is_some_and(|number| number != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `JSON.stringify(value)`.
pub fn stringify(value: &Value) -> String {
    value.to_string()
}

/// `JSON.stringify(value, null, 2)`.
pub fn stringify_pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
}

/// `JSON.parse(text)`, with V8's message on failure and integral floats
/// normalised (JS prints `1.0` as `1`).
pub fn parse(text: &str) -> Result<Value, String> {
    match serde_json::from_str::<Value>(text) {
        Ok(value) => Ok(normalize(value)),
        Err(error) => match serde_json::from_str::<Value>(&replace_lone_surrogates(text)) {
            Ok(value) => Ok(normalize(value)),
            Err(_) => Err(syntax_message(text, &error)),
        },
    }
}

fn normalize(value: Value) -> Value {
    match value {
        Value::Number(raw) => match raw.as_f64() {
            Some(float)
                if raw.is_f64()
                    && float.fract() == 0.0
                    && float.abs() < 9_007_199_254_740_992.0 =>
            {
                Value::Number(Number::from(float as i64))
            }
            _ => Value::Number(raw),
        },
        Value::Array(items) => Value::Array(items.into_iter().map(normalize).collect()),
        Value::Object(entries) => Value::Object(
            entries
                .into_iter()
                .map(|(key, item)| (key, normalize(item)))
                .collect(),
        ),
        other => other,
    }
}

/// JSON.parse accepts lone `\uD800` escapes; serde_json does not. The original
/// prints them as U+FFFD, so substitute before parsing.
fn replace_lone_surrogates(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('\\') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let take = match (unit_at(rest, 0), unit_at(rest, 6)) {
            (Some(0xd800..=0xdbff), Some(0xdc00..=0xdfff)) => 12,
            (Some(0xd800..=0xdfff), _) => {
                out.push_str("\\ufffd");
                rest = &rest[6..];
                continue;
            }
            _ => 1 + rest[1..].chars().next().map_or(0, char::len_utf8),
        };
        out.push_str(&rest[..take]);
        rest = &rest[take..];
    }
    out.push_str(rest);
    out
}

fn unit_at(text: &str, at: usize) -> Option<u32> {
    let hex = text.get(at..at + 6)?.strip_prefix("\\u")?;
    u32::from_str_radix(hex, 16).ok()
}

fn syntax_message(text: &str, error: &serde_json::Error) -> String {
    if error.is_eof() {
        if !error.to_string().starts_with("EOF while parsing a string") {
            return "Unexpected end of JSON input".into();
        }
        let column = len(text.rsplit('\n').next().unwrap_or_default()) + 1;
        let line = text.matches('\n').count() + 1;
        return format!(
            "Unterminated string in JSON at position {} (line {line} column {column})",
            len(text)
        );
    }
    let units: Vec<u16> = text.encode_utf16().collect();
    let position = error_offset(text, error);
    let token = slice(text, position, position + 1);
    let context = |start: usize, end: usize| String::from_utf16_lossy(&units[start..end]);
    let source = if units.len() <= 20 {
        format!("\"{text}\"")
    } else if position < 10 {
        format!("\"{}\"...", context(0, (position + 10).min(units.len())))
    } else if position + 10 >= units.len() {
        format!("...\"{}\"", context(position - 10, units.len()))
    } else {
        format!("...\"{}\"...", context(position - 10, position + 10))
    };
    format!("Unexpected token '{token}', {source} is not valid JSON")
}

/// serde_json reports a 1-based byte column of the last byte it consumed.
fn error_offset(text: &str, error: &serde_json::Error) -> usize {
    let before: usize = text
        .split_inclusive('\n')
        .take(error.line().saturating_sub(1))
        .map(str::len)
        .sum();
    let mut byte = (before + error.column().saturating_sub(1)).min(text.len().saturating_sub(1));
    while byte > 0 && !text.is_char_boundary(byte) {
        byte -= 1;
    }
    len(&text[..byte])
}

/// `encodeURIComponent(text)`.
pub fn encode_uri_component(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// `Date.now()`.
pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// `new Date().toISOString()`.
pub fn iso_now() -> String {
    chrono::Utc::now()
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strings_count_utf16_units() {
        assert_eq!(len("a😀b"), 4);
        assert_eq!(slice("a😀b", 1, 3), "😀");
        assert_eq!(slice("a😀b", 0, 2), "a\u{fffd}");
        assert_eq!(slice_last("abcdef", 2), "ef");
        assert_eq!(pad_end("ab", 4), "ab  ");
    }

    #[test]
    fn splits_whitespace_like_a_regular_expression() {
        assert_eq!(split_space("a  b\tc"), ["a", "b", "c"]);
        assert_eq!(split_space(""), [""]);
        assert_eq!(split_space(" a "), ["", "a", ""]);
        assert_eq!(trim("\u{feff} x\u{85}"), "x\u{85}");
    }

    #[test]
    fn numbers_print_like_javascript() {
        for (value, text) in [
            (1.0, "1"),
            (0.25, "0.25"),
            (1e21, "1e+21"),
            (1e-7, "1e-7"),
            (-0.0, "0"),
        ] {
            assert_eq!(number(value), text);
        }
        assert_eq!(string(&serde_json::json!([1, null, "a"])), "1,,a");
    }

    #[test]
    fn text_converts_like_number() {
        for (text, value) in [
            ("", 0.0),
            (" 12 ", 12.0),
            ("1e2", 100.0),
            ("0x10", 16.0),
            ("0b11", 3.0),
            (".5", 0.5),
            ("+7", 7.0),
        ] {
            assert_eq!(to_number(text), value, "{text}");
        }
        for text in ["inf", "nan", "12a", "0x", "1 2", "infinity"] {
            assert!(to_number(text).is_nan(), "{text}");
        }
    }

    /// Messages recorded from Node 22 `JSON.parse`.
    #[test]
    fn json_errors_match_v8() {
        for (text, message) in [
            ("", "Unexpected end of JSON input"),
            (
                "<html>",
                "Unexpected token '<', \"<html>\" is not valid JSON",
            ),
            (
                "<!DOCTYPE html><html></html>",
                "Unexpected token '<', \"<!DOCTYPE \"... is not valid JSON",
            ),
            (
                "not json",
                "Unexpected token 'o', \"not json\" is not valid JSON",
            ),
            (
                "{\"a\":\"b",
                "Unterminated string in JSON at position 7 (line 1 column 8)",
            ),
            (
                "Internal Server Error",
                "Unexpected token 'I', \"Internal S\"... is not valid JSON",
            ),
        ] {
            assert_eq!(parse(text), Err(message.into()));
        }
    }

    #[test]
    fn json_accepts_lone_surrogates_and_normalizes_integral_floats() {
        assert_eq!(
            parse(r#"["\ud83d","\ud83d\ude00","\\ud83d",1.0]"#),
            Ok(serde_json::json!(["\u{fffd}", "😀", "\\ud83d", 1]))
        );
    }
}
