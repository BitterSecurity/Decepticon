//! The JSON object a Node template prints: page, final URL, cookies and UA.

use std::sync::OnceLock;

use regex::{Captures, Regex};
use serde::Deserialize;
use serde_json::Value;

use crate::transport::BrowserCookie;
use crate::validators::parse_python_json;

pub(super) struct Envelope {
    pub html: String,
    pub final_url: String,
    pub status: i64,
    pub cookies: Vec<BrowserCookie>,
    pub user_agent: Option<String>,
    pub automation: Option<String>,
}

/// Output that is not an envelope counts as the HTML of the requested URL.
pub(super) fn parse(stdout: &str, url: &str) -> Envelope {
    let text = stdout.trim_start();
    let parsed = text
        .starts_with('{')
        .then(|| parse_python_json(&replace_lone_surrogates(text)))
        .flatten()
        .map(|value| from_json(&value, url));
    parsed.unwrap_or_else(|| Envelope {
        html: stdout.to_owned(),
        final_url: url.to_owned(),
        status: 200,
        cookies: Vec::new(),
        user_agent: None,
        automation: None,
    })
}

/// Python takes an envelope with an unreadable status for raw HTML and so skips
/// the checks on its final URL. Here such a status counts as absent.
fn from_json(value: &Value, url: &str) -> Envelope {
    let status = value.get("status").and_then(python_int).unwrap_or(0);
    Envelope {
        html: text(value, "html").unwrap_or_default(),
        final_url: text(value, "finalUrl").unwrap_or_else(|| url.to_owned()),
        status: if status == 0 { 200 } else { status },
        cookies: value
            .get("cookies")
            .and_then(Value::as_array)
            .map(|cookies| cookies.iter().filter_map(cookie).collect())
            .unwrap_or_default(),
        user_agent: text(value, "userAgent"),
        automation: text(value, "automation"),
    }
}

/// `env.get(key) or None`. A template only sends strings; anything else is
/// kept as JSON text, which the URL check then refuses as a final URL.
fn text(value: &Value, key: &str) -> Option<String> {
    match value.get(key)? {
        Value::String(text) => Some(text.clone()).filter(|text| !text.is_empty()),
        other => truthy(other).then(|| other.to_string()),
    }
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64() != Some(0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(items) => !items.is_empty(),
    }
}

/// Python's `int(value)`; `None` where it raises.
fn python_int(value: &Value) -> Option<i64> {
    match value {
        Value::Bool(flag) => Some(i64::from(*flag)),
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|number| number.trunc() as i64)),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

/// A `hostOnly` that is present must be a boolean, or the cookie is dropped.
fn cookie(value: &Value) -> Option<BrowserCookie> {
    if value
        .get("hostOnly")
        .is_some_and(|host_only| !host_only.is_boolean())
    {
        return None;
    }
    BrowserCookie::deserialize(value).ok()
}

/// `JSON.stringify` writes half of a surrogate pair as `\ud83d`. Python reads
/// that, `serde_json` does not, and a page must not be able to turn its
/// envelope into "raw HTML" and so hide its final URL from the checks.
fn replace_lone_surrogates(text: &str) -> String {
    static ESCAPE: OnceLock<Regex> = OnceLock::new();
    ESCAPE
        .get_or_init(|| {
            Regex::new(
                r"(?i)\\u(?:d[89ab][0-9a-f]{2}\\ud[c-f][0-9a-f]{2}|d[89a-f][0-9a-f]{2})|(?s)\\.",
            )
            .expect("static escape regex")
        })
        .replace_all(text, |found: &Captures<'_>| {
            let escape = &found[0];
            if escape.len() == 6 {
                "\\ufffd".to_owned()
            } else {
                escape.to_owned()
            }
        })
        .into_owned()
}
