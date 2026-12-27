//! Requests and results of the runner. Both sides of the sandbox rely on this
//! JSON.

use serde::Serialize;
use serde_json::{Map, Value, json};

use super::{Fault, invalid_request};
use crate::python_json::loads_bytes;
use crate::python_value::python_repr_str as str_repr;

pub(super) const MAX_REQUEST_BYTES: usize = 256 * 1024;
const MAX_TEXT_CHARS: usize = 40_000;

/// Every action, in alphabetical order.
pub(super) const ACTIONS: [&str; 33] = [
    "back",
    "capabilities",
    "click",
    "close",
    "console_list",
    "cookie_set",
    "cookies_clear",
    "cookies_get",
    "evaluate",
    "fill",
    "fill_form",
    "forms",
    "forward",
    "links",
    "markdown",
    "navigate",
    "network_list",
    "pdf",
    "press",
    "reload",
    "screenshot",
    "scroll",
    "search_text",
    "select",
    "snapshot",
    "storage_export",
    "storage_import",
    "tab_close",
    "tab_list",
    "tab_new",
    "tab_switch",
    "type_text",
    "wait",
];

pub(super) struct Request {
    pub(super) action: String,
    pub(super) args: Map<String, Value>,
}

fn web_url(url: &Value) -> bool {
    let lower = url.as_str().map(str::to_lowercase).unwrap_or_default();
    url.is_null() || lower.starts_with("http://") || lower.starts_with("https://")
}

impl Request {
    pub(super) fn parse(raw: &[u8]) -> Result<Self, Fault> {
        if raw.len() > MAX_REQUEST_BYTES {
            return Err(invalid_request("request too large"));
        }
        let mut data = loads_bytes(raw).map_err(|error| match error.kind {
            "RecursionError" => Fault::Crash(error.to_string()),
            _ => invalid_request(format!("request is not JSON: {error}")),
        })?;
        let Some(action) = data.get("action").and_then(Value::as_str) else {
            return Err(invalid_request("request must be an object with an action"));
        };
        let action = action.to_owned();
        if !ACTIONS.contains(&action.as_str()) {
            let shown = str_repr(&action);
            return Err(invalid_request(format!("unknown action: {shown}")));
        }
        let args = match data.get_mut("args").map(Value::take) {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Object(args)) => args,
            Some(_) => return Err(invalid_request("args must be an object")),
        };
        let opens_url = matches!(action.as_str(), "navigate" | "tab_new");
        if opens_url && args.get("url").is_some_and(|url| !web_url(url)) {
            return Err(invalid_request("url must be an absolute http(s) URL"));
        }
        Ok(Self { action, args })
    }
}

/// A file that the action wrote below the workspace.
#[derive(Debug, Serialize)]
pub(super) struct Artifact {
    pub(super) kind: String,
    pub(super) path: String,
    pub(super) mime_type: Value,
    pub(super) sha256: String,
    pub(super) bytes: usize,
}

/// What a successful action returns.
#[derive(Debug, Default)]
pub(super) struct Outcome {
    pub(super) text: String,
    pub(super) artifacts: Vec<Artifact>,
}

impl Outcome {
    pub(super) fn text(text: String) -> Self {
        Self {
            text,
            artifacts: Vec::new(),
        }
    }

    pub(super) fn to_json(&self, action: &str, provider: &str) -> String {
        let cut = self.text.char_indices().nth(MAX_TEXT_CHARS);
        let text = cut.map_or_else(
            || self.text.clone(),
            |(at, _)| format!("{}\n…[truncated]", &self.text[..at]),
        );
        let mut result = json!({
            "ok": true, "action": action, "provider": provider, "text": text,
            "artifacts": self.artifacts, "error_code": "", "error": "",
        });
        if cut.is_some() {
            result["truncated"] = json!(true);
        }
        result.to_string()
    }
}

pub(super) fn failure(action: &str, provider: &str, code: &str, message: &str) -> String {
    json!({
        "ok": false, "action": action, "provider": provider, "text": "",
        "artifacts": [], "error_code": code, "error": message,
    })
    .to_string()
}
