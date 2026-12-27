//! Python text forms for the `scan` command, which is not part of this crate.

use std::fs;
use std::path::Path;

use serde_json::Value;

use crate::reporting::export::os_error;
use crate::{python_json, python_value};

/// Python `repr(text)`.
pub fn str_repr(text: &str) -> String {
    python_value::python_repr_str(text)
}

/// Python `repr(value)`.
pub fn repr(value: &Value) -> String {
    python_value::python_repr(value)
}

/// Python `json.dumps(value, ensure_ascii=False)`, with floats spelled as
/// Python spells them.
pub fn dumps(value: &Value) -> String {
    let respelled = python_json::loads(&value.to_string());
    python_json::dumps(respelled.as_ref().unwrap_or(value))
}

/// Python `json.dumps(value, indent=2)`.
pub fn pretty_ascii(value: &Value) -> String {
    python_json::pretty_ascii(value)
}

/// Python `text.strip()`.
pub fn strip(text: &str) -> &str {
    crate::python_tool::strip(text)
}

/// Reads a file or gives the message of Python's `OSError`.
pub fn read(path: &str) -> Result<Vec<u8>, String> {
    let path = Path::new(path);
    fs::read(path).map_err(|error| os_error(path, error).message)
}
