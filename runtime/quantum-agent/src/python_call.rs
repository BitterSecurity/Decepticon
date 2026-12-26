//! Argument checks that Python tools get from pydantic, plus the `json.dumps`
//! forms their stored lines and replies use.

use quantum_agent_harness::prelude::Fail;
use quantum_agent_harness::quantum_agent::pycompat::py_json_dumps;
use serde_json::{Map, Value};

use crate::evidence::python_repr;
use crate::python_tool::{python_error, type_name};
use crate::reporting::export::ExportError;
use crate::research::traces::python_ensure_ascii;

/// Arguments of one tool call. A wrong type fails as it does in Python.
pub(crate) struct Args<'a> {
    tool: &'a str,
    values: &'a Map<String, Value>,
}

impl<'a> Args<'a> {
    pub(crate) fn new(tool: &'a str, values: &'a Map<String, Value>) -> Self {
        Self { tool, values }
    }

    fn invalid(&self, name: &str, expected: &str, value: &Value) -> Fail {
        python_error(
            "ValidationError",
            format!(
                "1 validation error for {}\n{name}\n  {expected} [input_value={}, input_type={}]",
                self.tool,
                python_repr(value),
                type_name(value)
            ),
        )
    }

    pub(crate) fn required(&self, name: &str) -> Result<&'a str, Fail> {
        match self.values.get(name) {
            Some(value) => self.as_text(name, value),
            None => Err(python_error(
                "ValidationError",
                format!(
                    "1 validation error for {}\n{name}\n  Field required",
                    self.tool
                ),
            )),
        }
    }

    pub(crate) fn text(&self, name: &str, default: &'a str) -> Result<&'a str, Fail> {
        self.values
            .get(name)
            .map_or(Ok(default), |value| self.as_text(name, value))
    }

    pub(crate) fn optional_text(&self, name: &str) -> Result<Option<&'a str>, Fail> {
        match self.values.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(value) => self.as_text(name, value).map(Some),
        }
    }

    pub(crate) fn optional_texts(&self, name: &str) -> Result<Option<Vec<&'a str>>, Fail> {
        match self.values.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Array(items)) => items
                .iter()
                .map(|item| self.as_text(name, item))
                .collect::<Result<_, _>>()
                .map(Some),
            Some(value) => Err(self.invalid(name, "Input should be a valid list", value)),
        }
    }

    pub(crate) fn boolean(&self, name: &str, default: bool) -> Result<bool, Fail> {
        let Some(value) = self.values.get(name) else {
            return Ok(default);
        };
        let parsed = match value {
            Value::Bool(flag) => Some(*flag),
            Value::Number(number) => match number.as_f64() {
                Some(0.0) => Some(false),
                Some(1.0) => Some(true),
                _ => None,
            },
            Value::String(text) => match text.to_ascii_lowercase().as_str() {
                "0" | "off" | "f" | "false" | "n" | "no" => Some(false),
                "1" | "on" | "t" | "true" | "y" | "yes" => Some(true),
                _ => None,
            },
            _ => None,
        };
        parsed.ok_or_else(|| self.invalid(name, "Input should be a valid boolean", value))
    }

    pub(crate) fn integer(&self, name: &str, default: i64) -> Result<i64, Fail> {
        let Some(value) = self.values.get(name) else {
            return Ok(default);
        };
        let whole = |number: f64| {
            (number.fract() == 0.0 && number.abs() < i64::MAX as f64).then_some(number as i64)
        };
        let parsed = match value {
            Value::Bool(flag) => Some(i64::from(*flag)),
            Value::Number(number) => number.as_i64().or_else(|| number.as_f64().and_then(whole)),
            Value::String(text) => integer_text(text.trim()),
            _ => None,
        };
        parsed.ok_or_else(|| self.invalid(name, "Input should be a valid integer", value))
    }

    pub(crate) fn float(&self, name: &str, default: f64) -> Result<f64, Fail> {
        let Some(value) = self.values.get(name) else {
            return Ok(default);
        };
        let parsed = match value {
            Value::Bool(flag) => Some(f64::from(u8::from(*flag))),
            Value::Number(number) => number.as_f64(),
            Value::String(text) => text.trim().replace('_', "").parse().ok(),
            _ => None,
        };
        parsed.ok_or_else(|| self.invalid(name, "Input should be a valid number", value))
    }

    fn as_text(&self, name: &str, value: &'a Value) -> Result<&'a str, Fail> {
        value
            .as_str()
            .ok_or_else(|| self.invalid(name, "Input should be a valid string", value))
    }
}

/// Text that pydantic reads as an integer: digits, `_` between them, and an
/// optional `.000` tail.
fn integer_text(text: &str) -> Option<i64> {
    let text = &text.replace('_', "");
    let digits = match text.split_once('.') {
        Some((digits, zeros)) if zeros.bytes().all(|byte| byte == b'0') => digits,
        Some(_) => return None,
        None => text,
    };
    digits.parse().ok()
}

/// Python `json.dumps(value)`: one ASCII-only line.
pub(crate) fn dump_line(value: &Value) -> String {
    python_ensure_ascii(&py_json_dumps(value))
}

impl From<ExportError> for Fail {
    fn from(error: ExportError) -> Self {
        Fail::Py(error.kind, error.message)
    }
}

#[cfg(test)]
pub(crate) mod recorded {
    //! Results recorded from Python by
    //! `packages/decepticon/tests/unit/tools/test_rust_engagement_parity.py`.

    use std::fs;
    use std::path::Path;
    use std::sync::LazyLock;

    use regex::Regex;
    use serde_json::json;

    use super::*;

    static TIMES: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\b\d{10}(\.\d+)?\b|\b\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ").unwrap()
    });
    static SHORT_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new("\"[0-9a-f]{8}\"").unwrap());

    pub(crate) fn mask_text(text: &str, workspace: &str) -> String {
        let text = text.replace(workspace, "<workspace>");
        let text = TIMES.replace_all(&text, "<time>");
        SHORT_ID.replace_all(&text, "\"<id>\"").into_owned()
    }

    /// Hides times, generated ids and the workspace path, as the recorder does.
    pub(crate) fn mask(value: &Value, workspace: &str) -> Value {
        match value {
            Value::Object(map) => map
                .iter()
                .map(|(key, item)| (mask_text(key, workspace), mask(item, workspace)))
                .collect::<Map<_, _>>()
                .into(),
            Value::Array(items) => items.iter().map(|item| mask(item, workspace)).collect(),
            Value::Number(number) if number.as_f64().is_some_and(|n| (1e9..1e10).contains(&n)) => {
                json!("<time>")
            }
            Value::String(text) => json!(mask_text(text, workspace)),
            other => other.clone(),
        }
    }

    pub(crate) fn write_files(root: &Path, files: &Value) {
        for (name, text) in files.as_object().unwrap() {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text.as_str().unwrap()).unwrap();
        }
    }

    /// Every regular file below `root` with its exact text.
    pub(crate) fn files_after(root: &Path) -> Value {
        fn walk(root: &Path, dir: &Path, files: &mut Vec<(String, Value)>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(root, &path, files);
                } else {
                    let name = path.strip_prefix(root).unwrap().to_str().unwrap();
                    let text = String::from_utf8_lossy(&fs::read(&path).unwrap()).into_owned();
                    files.push((name.into(), json!(text)));
                }
            }
        }
        let mut files = Vec::new();
        walk(root, root, &mut files);
        files.sort_by(|left, right| left.0.cmp(&right.0));
        Value::Object(files.into_iter().collect())
    }

    /// The recorded shape of a tool result: exact reply text or error kind.
    pub(crate) fn outcome(result: Result<String, Fail>) -> Value {
        match result {
            Ok(text) => json!({"output": text}),
            Err(Fail::Py(kind, _)) => json!({"raises": kind}),
            Err(other) => panic!("{other:?}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn conversions_match_recorded_pydantic_calls() {
        let recorded: Value =
            serde_json::from_str(include_str!("../fixtures/parity-units/python_values.json"))
                .unwrap();
        for case in recorded["tool_args"].as_array().unwrap() {
            let args = Args::new("sample", case["args"].as_object().unwrap());
            let read = || -> Result<Value, Fail> {
                Ok(json!([
                    args.required("text")?,
                    args.integer("count", 3)?,
                    args.float("score", 1.5)?,
                    args.boolean("flag", false)?
                ]))
            };
            let actual = match read() {
                Ok(values) => json!({"values": values}),
                Err(Fail::Py(kind, _)) => json!({"raises": kind, "message": ""}),
                Err(other) => panic!("{other:?}"),
            };
            assert_eq!(actual, case["expected"], "{}", case["args"]);
        }
    }
}
