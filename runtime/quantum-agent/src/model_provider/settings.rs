//! `DECEPTICON_LLM_EXTRA_HEADERS` and `DECEPTICON_LLM_DISABLE_STREAMING`.

use quantum_agent_harness::prelude::Fail;
use serde_json::Value;

use crate::python_json;
use crate::python_tool::{python_error, strip};

pub(crate) const EXTRA_HEADERS_ENV: &str = "DECEPTICON_LLM_EXTRA_HEADERS";
pub(crate) const DISABLE_STREAMING_ENV: &str = "DECEPTICON_LLM_DISABLE_STREAMING";

/// Headers of the request itself or its credential. Python lets the last one
/// through, which LiteLLM prefers to the key of the run.
const PROTECTED: [&str; 4] = [
    "authorization",
    "host",
    "content-length",
    "x-litellm-api-key",
];

/// Errors name headers but never repeat a value.
fn invalid(problem: &str) -> Fail {
    python_error("ValueError", format!("{EXTRA_HEADERS_ENV} {problem}"))
}

pub(crate) fn extra_headers(raw: Option<&str>) -> Result<Vec<(String, String)>, Fail> {
    let raw = strip(raw.unwrap_or_default());
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    let parsed = python_json::loads(raw).map_err(|_| invalid("must be a JSON object"))?;
    let headers = parsed
        .as_object()
        .and_then(|headers| {
            let pair =
                |(name, value): (&String, &Value)| Some((name.clone(), value.as_str()?.to_owned()));
            headers.iter().map(pair).collect::<Option<Vec<_>>>()
        })
        .ok_or_else(|| invalid("must be a JSON object of string headers"))?;
    let mut protected: Vec<_> = headers
        .iter()
        .map(|(name, _)| name.as_str())
        .filter(|name| PROTECTED.contains(&name.to_lowercase().as_str()))
        .collect();
    protected.sort_unstable();
    if !protected.is_empty() {
        return Err(invalid(&format!(
            "cannot override {}",
            protected.join(", ")
        )));
    }
    Ok(headers)
}

pub(crate) fn disable_streaming(raw: Option<&str>) -> Result<bool, Fail> {
    match strip(raw.unwrap_or_default()).to_lowercase().as_str() {
        "" | "0" | "false" | "no" | "off" => Ok(false),
        "1" | "true" | "yes" | "on" => Ok(true),
        _ => Err(python_error(
            "ValueError",
            format!("{DISABLE_STREAMING_ENV} must be a boolean"),
        )),
    }
}
