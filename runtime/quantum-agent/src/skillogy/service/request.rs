//! Request bodies, with the checks and error details that FastAPI gives.

use axum::body::Bytes;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value, json};

use crate::python_call::integer_text;
use crate::reporting::export::parse_json;

/// An error reply: `{"detail": ...}`.
#[derive(Debug)]
pub(super) struct Rejection(pub StatusCode, pub Value);

impl IntoResponse for Rejection {
    fn into_response(self) -> Response {
        reply(self.0, &json!({"detail": self.1}))
    }
}

pub(super) fn reply(status: StatusCode, body: &Value) -> Response {
    let headers = [(header::CONTENT_TYPE, "application/json")];
    (status, headers, body.to_string()).into_response()
}

fn unprocessable(errors: Vec<Value>) -> Rejection {
    Rejection(StatusCode::UNPROCESSABLE_ENTITY, errors.into())
}

fn is_json(headers: &HeaderMap) -> bool {
    let kind = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok());
    let kind = kind.unwrap_or("").split(';').next().unwrap_or("");
    let kind = kind.trim().to_ascii_lowercase();
    kind.strip_prefix("application/")
        .is_some_and(|subtype| subtype == "json" || subtype.ends_with("+json"))
}

/// The body as JSON. A body of another content type counts as plain text.
pub(super) fn parse(headers: &HeaderMap, body: &Bytes) -> Result<Value, Rejection> {
    if body.is_empty() {
        return Ok(Value::Null);
    }
    let Ok(text) = std::str::from_utf8(body) else {
        let detail = json!("There was an error parsing the body");
        return Err(Rejection(StatusCode::BAD_REQUEST, detail));
    };
    if !is_json(headers) {
        return Ok(json!(text));
    }
    serde_json::from_str(text).map_err(|error| {
        let message = parse_json(text).err().unwrap_or_else(|| error.to_string());
        unprocessable(vec![json_error(&message)])
    })
}

/// Splits Python's `reason: line 1 column 2 (char 1)`.
fn json_error(message: &str) -> Value {
    let (reason, place) = message.split_once(": line ").unwrap_or((message, ""));
    let position = place
        .split_once("(char ")
        .and_then(|(_, tail)| tail.trim_end_matches(')').parse::<u64>().ok());
    json!({
        "type": "json_invalid",
        "loc": ["body", position.unwrap_or(0)],
        "msg": "JSON decode error",
        "input": {},
        "ctx": {"error": reason},
    })
}

/// Reads typed fields and collects every problem before it rejects.
pub(super) struct Fields<'a> {
    body: &'a Map<String, Value>,
    errors: Vec<Value>,
}

impl<'a> Fields<'a> {
    pub fn new(body: &'a Value) -> Result<Self, Rejection> {
        let error = match body {
            Value::Object(body) => {
                return Ok(Self {
                    body,
                    errors: Vec::new(),
                });
            }
            Value::Null => {
                json!({"type": "missing", "loc": ["body"], "msg": "Field required", "input": null})
            }
            other => json!({
                "type": "model_attributes_type",
                "loc": ["body"],
                "msg": "Input should be a valid dictionary or object to extract fields from",
                "input": other,
            }),
        };
        Err(unprocessable(vec![error]))
    }

    fn problem(&mut self, kind: &str, place: Value, message: &str, input: &Value) {
        self.errors
            .push(json!({"type": kind, "loc": place, "msg": message, "input": input}));
    }

    fn as_text(&mut self, place: Value, value: &Value) -> Option<String> {
        if let Value::String(text) = value {
            return Some(text.clone());
        }
        self.problem(
            "string_type",
            place,
            "Input should be a valid string",
            value,
        );
        None
    }

    pub fn required(&mut self, name: &str) -> String {
        let place = json!(["body", name]);
        let text = match self.body.get(name) {
            Some(value) => self.as_text(place, value),
            None => {
                let body = Value::Object(self.body.clone());
                self.problem("missing", place, "Field required", &body);
                None
            }
        };
        text.unwrap_or_default()
    }

    pub fn optional(&mut self, name: &str) -> Option<String> {
        let value = self.body.get(name).filter(|value| !value.is_null())?;
        self.as_text(json!(["body", name]), value)
    }

    pub fn texts(&mut self, name: &str) -> Option<Vec<String>> {
        let value = self.body.get(name).filter(|value| !value.is_null())?;
        let Value::Array(items) = value else {
            let place = json!(["body", name]);
            self.problem("list_type", place, "Input should be a valid list", value);
            return None;
        };
        let texts = items.iter().enumerate();
        let texts: Vec<_> = texts
            .filter_map(|(at, item)| self.as_text(json!(["body", name, at]), item))
            .collect();
        Some(texts)
    }

    pub fn integer(&mut self, name: &str, default: i64) -> i64 {
        const MESSAGE: &str = "Input should be a valid integer";
        let Some(value) = self.body.get(name) else {
            return default;
        };
        let (kind, detail) = match value {
            Value::Bool(flag) => return i64::from(*flag),
            Value::Number(number) => match whole(&number.to_string()) {
                Some(number) => return number,
                None => ("int_from_float", ", got a number with a fractional part"),
            },
            Value::String(text) => match integer_text(text.trim()) {
                Some(number) => return number,
                None => ("int_parsing", ", unable to parse string as an integer"),
            },
            _ => ("int_type", ""),
        };
        let place = json!(["body", name]);
        self.problem(kind, place, &format!("{MESSAGE}{detail}"), value);
        default
    }

    pub fn finish(self) -> Result<(), Rejection> {
        if self.errors.is_empty() {
            Ok(())
        } else {
            Err(unprocessable(self.errors))
        }
    }
}

/// A JSON number without a fraction. Numbers past the 64-bit range give its end:
/// every integer here is clamped to a small range later.
fn whole(number: &str) -> Option<i64> {
    if let Ok(number) = number.parse() {
        return Some(number);
    }
    let number: f64 = number.parse().ok()?;
    (number.fract() == 0.0).then_some(number as i64)
}
