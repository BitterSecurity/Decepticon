//! Python `json.loads` and `json.dumps` for `serde_json::Value`.
//!
//! Numbers are stored in Python's text form, so `1e5` prints as `100000.0`.
//! `NaN`, infinities and floats that overflow to them become `null`, because a
//! JSON value cannot hold them, and lone surrogate escapes become U+FFFD. Tools
//! that need those numbers use `python_object`.

use std::fmt;

use quantum_agent_harness::prelude::Fail;
use serde_json::{Map, Number, Value};

use crate::python_file::decode_utf8;
use crate::python_object::{Py, codec, error_text};
use crate::python_tool::python_error;
use crate::python_value::python_float;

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

impl From<Fail> for JsonError {
    fn from(error: Fail) -> Self {
        Self {
            kind: error.kind(),
            message: error_text(&error),
        }
    }
}

type Parsed<T> = Result<T, JsonError>;

/// Python `json.loads(text)`.
pub(crate) fn loads(text: &str) -> Parsed<Value> {
    Ok(json_value(codec::loads(text)?))
}

/// `loads` that fails with `ValueError` on numbers `json.dumps(allow_nan=False)`
/// refuses to write.
pub(crate) fn loads_finite(text: &str) -> Parsed<Value> {
    let value = codec::loads(text)?;
    if has_non_finite(&value) {
        return Err(JsonError {
            kind: "ValueError",
            message: "Out of range float values are not JSON compliant".into(),
        });
    }
    Ok(json_value(value))
}

/// Python `json.loads(data)` for a UTF-8 body.
pub(crate) fn loads_bytes(data: &[u8]) -> Parsed<Value> {
    let data = data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(data);
    loads(decode_utf8(data)?)
}

fn has_non_finite(value: &Py) -> bool {
    match value {
        Py::Float(number) => !number.is_finite(),
        Py::List(items) => items.iter().any(has_non_finite),
        Py::Dict(map) => map.values().any(has_non_finite),
        _ => false,
    }
}

fn json_number(text: &str) -> Value {
    text.parse::<Number>().map_or(Value::Null, Value::Number)
}

/// `value` without NaN and infinities, which become `null`.
pub(crate) fn json_value(value: Py) -> Value {
    match value {
        Py::None => Value::Null,
        Py::Bool(flag) => Value::Bool(flag),
        Py::Int(digits) => json_number(&digits),
        Py::Float(number) if number.is_finite() => json_number(&python_float(number)),
        Py::Float(_) => Value::Null,
        Py::Str(text) => Value::String(text),
        Py::List(items) => Value::Array(items.into_iter().map(json_value).collect()),
        Py::Dict(map) => Value::Object(
            map.into_iter()
                .map(|(key, item)| (key, json_value(item)))
                .collect::<Map<_, _>>(),
        ),
    }
}

/// Python `json.dumps(value, ensure_ascii=False)`.
pub(crate) fn dumps(value: &Value) -> String {
    codec::one_line(&Py::from(value), false)
}

/// Python `json.dumps(value)`, which escapes everything outside ASCII.
pub(crate) fn dumps_ascii(value: &Value) -> String {
    codec::one_line(&Py::from(value), true)
}

/// Python `json.dumps(value, indent=2, ensure_ascii=False)`.
pub(crate) fn pretty(value: &Value) -> String {
    codec::indented(&Py::from(value), false)
}

/// Python `json.dumps(value, indent=2)`.
pub(crate) fn pretty_ascii(value: &Value) -> String {
    codec::indented(&Py::from(value), true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::python_value::python_repr;
    use crate::research::recon_replay::each_unit;
    use serde_json::json;

    #[test]
    fn loads_matches_recorded_python_results() {
        let cases: Value =
            serde_json::from_str(include_str!("../fixtures/parity-units/json.json")).unwrap();
        for case in cases.as_array().unwrap() {
            let input = case["input"].as_str().unwrap();
            match loads(input) {
                Ok(value) => {
                    assert_eq!(python_repr(&value), case["repr"], "{input:?}");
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

    /// The error type and text of `loads`, or `None`.
    fn failure(input: &str) -> Option<Value> {
        let error = loads(input).err()?;
        Some(json!({"raises": error.kind, "message": error.to_string()}))
    }

    #[test]
    fn loads_matches_the_calls_recorded_for_graph_and_recon_tools() {
        let graph: Value =
            serde_json::from_str(include_str!("../fixtures/parity-units/python_values.json"))
                .unwrap();
        for case in graph["loads"].as_array().unwrap() {
            let input = case["text"].as_str().unwrap();
            let actual = failure(input)
                .unwrap_or_else(|| json!({"dumps": dumps_ascii(&loads(input).unwrap())}));
            assert_eq!(actual, case["expected"], "{input:?}");
        }
        let recon = include_str!("../fixtures/parity-units/recon_text.json");
        each_unit(recon, "json_loads", |args, expected| {
            let input = args[0].as_str().unwrap();
            let actual = failure(input).unwrap_or_else(|| loads(input).unwrap());
            assert_eq!(actual, *expected, "{input:?}");
        });
    }

    #[test]
    fn dumps_prints_numbers_that_loads_did_not_read_as_python_does() {
        assert_eq!(dumps(&json!([1e20, 1e-7, 1.0])), "[1e+20, 1e-07, 1.0]");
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
