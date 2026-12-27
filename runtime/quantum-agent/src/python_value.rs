//! Python operations on JSON values, with Python's error types.

use quantum_agent_harness::prelude::Fail;
use serde_json::{Map, Value, json};
use unicode_general_category::{GeneralCategory, get_general_category};

use crate::python_object::Py;
use crate::python_tool::{python_error, strip, truthy, type_name};

/// Python `map.get(key) or <default>`: the value unless it is missing or falsy.
pub(crate) fn given<'a>(map: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    map.get(key).filter(|value| truthy(value))
}

/// Python `map.get(key, default)`.
pub(crate) fn get_or(map: &Map<String, Value>, key: &str, default: Value) -> Value {
    map.get(key).cloned().unwrap_or(default)
}

/// `given` for the first of `keys` that has one.
pub(crate) fn first_given<'a>(map: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().find_map(|key| given(map, key))
}

/// `value`, or JSON `null` when there is none.
pub(crate) fn or_null(value: Option<&Value>) -> Value {
    value.cloned().unwrap_or(Value::Null)
}

/// Python `value if isinstance(value, list) else []`.
pub(crate) fn list_or_empty(value: Option<&Value>) -> Value {
    value
        .filter(|value| value.is_array())
        .cloned()
        .unwrap_or_else(|| json!([]))
}

/// Python `str(value)`.
pub(crate) fn text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => python_repr(other),
    }
}

/// Python `str(value or "")`.
pub(crate) fn text_or_empty(value: Option<&Value>) -> String {
    value.map(text).unwrap_or_default()
}

/// Python `left == right` for values that JSON can hold.
pub(crate) fn equal(left: &Value, right: &Value) -> bool {
    let whole = |value: &Value| match value {
        Value::Bool(flag) => Some(i128::from(*flag)),
        Value::Number(number) => number.to_string().parse().ok(),
        _ => None,
    };
    match (left, right) {
        (Value::Array(left), Value::Array(right)) => {
            left.len() == right.len() && left.iter().zip(right).all(|(a, b)| equal(a, b))
        }
        (Value::Object(left), Value::Object(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .all(|(key, a)| right.get(key).is_some_and(|b| equal(a, b)))
        }
        (Value::Bool(_) | Value::Number(_), Value::Bool(_) | Value::Number(_)) => {
            match (whole(left), whole(right)) {
                (Some(left), Some(right)) => left == right,
                _ => float(left) == float(right),
            }
        }
        _ => left == right,
    }
}

/// Python `int(text)`.
pub(crate) fn int_text(text: &str) -> Result<i64, Fail> {
    let invalid = || {
        python_error(
            "ValueError",
            format!(
                "invalid literal for int() with base 10: {}",
                python_repr_str(text)
            ),
        )
    };
    let trimmed = strip(text);
    let digits = trimmed.trim_start_matches(['+', '-']);
    if digits.starts_with('_') || digits.ends_with('_') || digits.contains("__") {
        return Err(invalid());
    }
    trimmed.replace('_', "").parse().map_err(|_| invalid())
}

/// Python `int(value)`.
pub(crate) fn int(value: &Value) -> Result<i64, Fail> {
    match value {
        Value::Bool(flag) => Ok(i64::from(*flag)),
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|float| float.trunc() as i64))
            .ok_or_else(|| python_error("OverflowError", "integer out of range")),
        Value::String(text) => int_text(text),
        other => Err(python_error(
            "TypeError",
            format!(
                "int() argument must be a string, a bytes-like object or a real number, not '{}'",
                type_name(other)
            ),
        )),
    }
}

/// Python `float(value)` guarded by `except (TypeError, ValueError)`.
pub(crate) fn float(value: &Value) -> Option<f64> {
    match value {
        Value::Bool(flag) => Some(f64::from(u8::from(*flag))),
        Value::Number(number) => number.as_f64(),
        Value::String(text) => strip(text).parse().ok(),
        _ => None,
    }
}

/// Python `round(value, digits)`.
pub(crate) fn round(value: f64, digits: usize) -> f64 {
    format!("{value:.digits$}").parse().unwrap_or(value)
}

/// Python `repr(value)`.
pub(crate) fn python_repr(value: &Value) -> String {
    Py::from(value).repr()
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

/// Python `repr(text)`.
pub(crate) fn python_repr_str(text: &str) -> String {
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

/// Python `repr(value)` for a float.
pub(crate) fn python_float(value: f64) -> String {
    if value.is_nan() {
        return "nan".into();
    }
    if value.is_infinite() {
        return if value.is_sign_negative() {
            "-inf".into()
        } else {
            "inf".into()
        };
    }
    let sign = if value.is_sign_negative() { "-" } else { "" };
    if value == 0.0 {
        return format!("{sign}0.0");
    }
    let scientific = format!("{:e}", value.abs());
    let (mantissa, exp_text) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exp: i32 = exp_text.parse().unwrap_or(0);
    if !(-4..16).contains(&exp) {
        let exp_sign = if exp < 0 { '-' } else { '+' };
        return format!("{sign}{mantissa}e{exp_sign}{:02}", exp.abs());
    }
    format!("{sign}{}", python_fixed_float(mantissa, exp))
}

fn python_fixed_float(mantissa: &str, exp: i32) -> String {
    let (whole, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = format!("{whole}{frac}");
    let point = whole.len() as i32 + exp;
    if point <= 0 {
        format!("0.{}{digits}", "0".repeat((-point) as usize))
    } else if point as usize >= digits.len() {
        format!("{digits}{}.0", "0".repeat(point as usize - digits.len()))
    } else {
        format!(
            "{}.{}",
            &digits[..point as usize],
            &digits[point as usize..]
        )
    }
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

/// The values of a Python `for item in value or []`, where `iterate` would
/// refuse `None` or `0`.
pub(crate) fn iterate_or_empty(value: Option<&Value>) -> Result<Vec<Value>, Fail> {
    match value.filter(|value| truthy(value)) {
        Some(value) => iterate(value),
        None => Ok(Vec::new()),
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

/// Python `value[:count]` for a value of any type.
pub(crate) fn value_prefix(value: &Value, count: usize) -> Result<Value, Fail> {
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

    #[test]
    fn repr_matches_recorded_python_results() {
        let recorded: Value =
            serde_json::from_str(include_str!("../fixtures/parity-units/python_values.json"))
                .unwrap();
        for case in recorded["repr"].as_array().unwrap() {
            assert_eq!(
                python_repr(&case["value"]),
                case["expected"]["text"],
                "{}",
                case["value"]
            );
        }
    }
}
