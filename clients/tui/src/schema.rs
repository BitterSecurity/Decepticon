//! Input validation that reports failures with zod's messages.

use serde_json::{Map, Value, json};

use crate::error::{Error, Result};
use crate::js;

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// Collects the issues of one parse, in zod's order.
#[derive(Debug, Default)]
pub struct Issues(Vec<Value>);

/// Location of a value inside the parsed document.
pub type Path = Vec<Value>;

pub fn at(path: &[Value], key: impl Into<Value>) -> Path {
    let mut path = path.to_vec();
    path.push(key.into());
    path
}

/// zod's name for the type of a value; `None` is `undefined`.
fn received(value: Option<&Value>) -> &'static str {
    match value {
        None => "undefined",
        Some(Value::Null) => "null",
        Some(Value::Bool(_)) => "boolean",
        Some(Value::Number(_)) => "number",
        Some(Value::String(_)) => "string",
        Some(Value::Array(_)) => "array",
        Some(Value::Object(_)) => "object",
    }
}

fn type_issue(expected: &str, value: Option<&Value>, path: &[Value]) -> Value {
    let message = format!(
        "Invalid input: expected {expected}, received {}",
        received(value)
    );
    json!({ "expected": expected, "code": "invalid_type", "path": path, "message": message })
}

impl Issues {
    /// `Ok(value)` without issues, otherwise a `ZodError`.
    pub fn finish<T>(self, value: Option<T>) -> Result<T> {
        match value {
            Some(value) if self.0.is_empty() => Ok(value),
            _ => Err(Error::named(
                "ZodError",
                js::stringify_pretty(&Value::Array(self.0)),
            )),
        }
    }

    fn wrong_type<T>(
        &mut self,
        expected: &str,
        value: Option<&Value>,
        path: &[Value],
    ) -> Option<T> {
        self.0.push(type_issue(expected, value, path));
        None
    }

    pub fn object<'a>(
        &mut self,
        value: Option<&'a Value>,
        path: &[Value],
    ) -> Option<&'a Map<String, Value>> {
        match value.and_then(Value::as_object) {
            Some(map) => Some(map),
            None => self.wrong_type("object", value, path),
        }
    }

    pub fn string<'a>(&mut self, value: Option<&'a Value>, path: &[Value]) -> Option<&'a str> {
        match value.and_then(Value::as_str) {
            Some(text) => Some(text),
            None => self.wrong_type("string", value, path),
        }
    }

    pub fn number(&mut self, value: Option<&Value>, path: &[Value]) -> Option<f64> {
        match value.and_then(Value::as_f64) {
            Some(number) => Some(number),
            None => self.wrong_type("number", value, path),
        }
    }

    pub fn boolean(&mut self, value: Option<&Value>, path: &[Value]) -> Option<bool> {
        match value.and_then(Value::as_bool) {
            Some(flag) => Some(flag),
            None => self.wrong_type("boolean", value, path),
        }
    }

    /// `z.record(z.string(), z.number())`.
    pub fn number_record(
        &mut self,
        value: Option<&Value>,
        path: &[Value],
    ) -> Option<Vec<(String, f64)>> {
        let Some(map) = value.and_then(Value::as_object) else {
            return self.wrong_type("record", value, path);
        };
        let entries: Vec<_> = map
            .iter()
            .map(|(key, value)| {
                Some((
                    key.clone(),
                    self.number(Some(value), &at(path, key.as_str()))?,
                ))
            })
            .collect();
        entries.into_iter().collect()
    }

    /// `z.array(…)`, optionally with `.max(limit)`, which skips the items.
    pub fn array<'a>(
        &mut self,
        value: Option<&'a Value>,
        max: Option<usize>,
        path: &[Value],
    ) -> Option<&'a [Value]> {
        let Some(items) = value.and_then(Value::as_array) else {
            return self.wrong_type("array", value, path);
        };
        if let Some(max) = max.filter(|max| items.len() > *max) {
            self.0.push(json!({
                "origin": "array", "code": "too_big", "maximum": max, "inclusive": true, "path": path,
                "message": format!("Too big: expected array to have <={max} items"),
            }));
            return None;
        }
        Some(items)
    }

    /// `z.number().int().nonnegative()`.
    pub fn count(&mut self, value: Option<&Value>, path: &[Value]) -> Option<u64> {
        let number = self.number(value, path)?;
        if number.fract() != 0.0 {
            self.0.push(json!({
                "expected": "int", "format": "safeint", "code": "invalid_type", "path": path,
                "message": "Invalid input: expected int, received number",
            }));
            return None;
        }
        if number > MAX_SAFE_INTEGER {
            self.unsafe_integer("too_big", "maximum", MAX_SAFE_INTEGER, path);
            return None;
        }
        if number < 0.0 {
            if number < -MAX_SAFE_INTEGER {
                self.unsafe_integer("too_small", "minimum", -MAX_SAFE_INTEGER, path);
            }
            self.0.push(json!({
                "origin": "number", "code": "too_small", "minimum": 0, "inclusive": true, "path": path,
                "message": "Too small: expected number to be >=0",
            }));
            return None;
        }
        Some(number as u64)
    }

    fn unsafe_integer(&mut self, code: &str, bound: &str, limit: f64, path: &[Value]) {
        let (size, sign) = if limit > 0.0 {
            ("big", "<=")
        } else {
            ("small", ">=")
        };
        let mut issue = Map::new();
        issue.insert("code".into(), code.into());
        issue.insert(bound.into(), json!(limit as i64));
        issue.insert(
            "note".into(),
            "Integers must be within the safe integer range.".into(),
        );
        issue.insert("origin".into(), "int".into());
        issue.insert("inclusive".into(), true.into());
        issue.insert("path".into(), path.into());
        let message = format!("Too {size}: expected int to be {sign}{}", js::number(limit));
        issue.insert("message".into(), message.into());
        self.0.push(issue.into());
    }

    /// `z.enum(values)`.
    pub fn choice(
        &mut self,
        value: Option<&Value>,
        values: &'static [&'static str],
        path: &[Value],
    ) -> Option<&'static str> {
        let text = value.and_then(Value::as_str);
        if let Some(found) = values.iter().find(|choice| Some(**choice) == text) {
            return Some(found);
        }
        let quoted: Vec<String> = values.iter().map(|value| format!("\"{value}\"")).collect();
        self.0.push(json!({
            "code": "invalid_value", "values": values, "path": path,
            "message": format!("Invalid option: expected one of {}", quoted.join("|")),
        }));
        None
    }

    /// `z.union([z.string(), z.number()])`.
    pub fn text_or_number<'a>(
        &mut self,
        value: Option<&'a Value>,
        path: &[Value],
    ) -> Option<&'a Value> {
        if let Some(found) = value.filter(|value| value.is_string() || value.is_number()) {
            return Some(found);
        }
        self.0.push(json!({
            "code": "invalid_union",
            "errors": [[type_issue("string", value, &[])], [type_issue("number", value, &[])]],
            "path": path, "message": "Invalid input",
        }));
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `tests/golden/zod_issues.json`: messages recorded from zod 4.6.7.
    #[test]
    fn reports_zod_messages() {
        let golden: Vec<Value> =
            serde_json::from_str(include_str!("../tests/golden/zod_issues.json")).expect("golden");
        assert!(golden.len() > 15);
        for case in golden {
            let value = case.get("value");
            let path = [Value::from("field")];
            let mut issues = Issues::default();
            match case["schema"].as_str().expect("schema") {
                "count" => drop(issues.count(value, &path)),
                "object" => drop(issues.object(value, &path)),
                "string" => drop(issues.string(value, &path)),
                "boolean" => drop(issues.boolean(value, &path)),
                "record" => drop(issues.number_record(value, &path)),
                "array" => drop(issues.array(value, Some(2), &path)),
                "enum" => drop(issues.choice(value, &["a", "b"], &path)),
                "union" => drop(issues.text_or_number(value, &path)),
                other => panic!("unknown schema {other}"),
            }
            let message = issues.finish(None::<()>).expect_err("issue").message;
            assert_eq!(message, case["message"], "{case}");
        }
    }
}
