//! Python operations on JSON values, with Python's error types.

use quantum_agent_harness::prelude::Fail;
use serde_json::{Map, Value, json};

use crate::evidence::{python_repr, python_repr_str};
use crate::python_tool::{python_error, strip, truthy, type_name};
use crate::research::noise::{hostinfo, lowercase_hostname, parse_port};
use crate::research::threat_model::split_scheme;

/// Python `map.get(key) or <default>`: the value unless it is missing or falsy.
pub(crate) fn given<'a>(map: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    map.get(key).filter(|value| truthy(value))
}

/// The same for the first of `keys` that has one.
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

/// The string behind a Python `value.<method>()`, which fails on other types.
pub(crate) fn string<'a>(value: &'a Value, method: &str) -> Result<&'a str, Fail> {
    value.as_str().ok_or_else(|| {
        python_error(
            "AttributeError",
            format!("'{}' object has no attribute '{method}'", type_name(value)),
        )
    })
}

/// Python `for item in value`; a missing value has no items.
pub(crate) fn iterate(value: Option<&Value>) -> Result<Vec<Value>, Fail> {
    match value {
        None => Ok(Vec::new()),
        Some(Value::Array(items)) => Ok(items.clone()),
        Some(Value::Object(map)) => Ok(map.keys().map(|key| json!(key)).collect()),
        Some(Value::String(text)) => Ok(text.chars().map(|ch| json!(ch.to_string())).collect()),
        Some(other) => Err(python_error(
            "TypeError",
            format!("'{}' object is not iterable", type_name(other)),
        )),
    }
}

/// Python `value[:limit]` for a string.
pub(crate) fn prefix(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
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

/// The parts of Python's `urlparse(url)` that the ingesters read.
pub(crate) struct Url {
    pub scheme: String,
    pub netloc: String,
}

impl Url {
    pub(crate) fn parse(url: &str) -> Result<Self, Fail> {
        let (scheme, netloc, _) = split_scheme(url)?;
        Ok(Self { scheme, netloc })
    }

    pub(crate) fn hostname(&self) -> Option<String> {
        let (host, _) = hostinfo(&self.netloc);
        (!host.is_empty()).then(|| lowercase_hostname(host))
    }

    pub(crate) fn port(&self) -> Result<Option<u16>, Fail> {
        hostinfo(&self.netloc)
            .1
            .map(parse_port)
            .transpose()
            .map_err(|error| python_error("ValueError", error))
    }
}
