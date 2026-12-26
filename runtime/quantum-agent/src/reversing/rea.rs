//! Tools of the REA reversing workload, an HTTP service beside the agent.

use std::error::Error;
use std::io::ErrorKind;
use std::time::Duration;

use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use reqwest::{Client, Method, Url, redirect::Policy};
use serde_json::{Map, Value, json};

use crate::python_json::{dumps, loads, loads_bytes, loads_finite};
use crate::python_tool::{python_error, text_arg};

const URL_ENV: &str = "DECEPTICON_REA_URL";
const TIMEOUT: Duration = Duration::from_secs(300);

fn base_url() -> Option<String> {
    std::env::var(URL_ENV).ok().filter(|url| !url.is_empty())
}

/// Whether the REA tools have a workload to call.
pub fn configured() -> bool {
    base_url().is_some()
}

fn error(message: &str) -> Value {
    json!({"error": message})
}

fn unavailable(kind: &str) -> Value {
    error(&format!("REA workload unavailable: {kind}"))
}

/// The `httpx` exception name for a failed request.
fn failure_kind(error: &reqwest::Error) -> &'static str {
    if error.is_timeout() {
        return if error.is_connect() {
            "ConnectTimeout"
        } else {
            "ReadTimeout"
        };
    }
    if error.is_connect() {
        return "ConnectError";
    }
    let mut cause = error.source();
    while let Some(source) = cause {
        if let Some(io) = source.downcast_ref::<std::io::Error>()
            && io.kind() == ErrorKind::ConnectionReset
        {
            return "ReadError";
        }
        cause = source.source();
    }
    "RemoteProtocolError"
}

async fn exchange(
    method: Method,
    url: Url,
    payload: Option<Value>,
) -> Result<(u16, Vec<u8>), reqwest::Error> {
    let client = Client::builder()
        .connect_timeout(TIMEOUT)
        .read_timeout(TIMEOUT)
        .redirect(Policy::none())
        .build()?;
    let mut request = client.request(method, url);
    if let Some(payload) = payload {
        request = request.json(&payload);
    }
    let response = request.send().await?;
    let status = response.status().as_u16();
    Ok((status, response.bytes().await?.to_vec()))
}

/// The service's JSON reply, or an object with an `error`.
async fn request(
    base: Option<&str>,
    method: Method,
    path: &str,
    payload: Option<Value>,
) -> Result<Value, Fail> {
    let Some(base) = base else {
        return Ok(error("REA reversing workload is not configured"));
    };
    let url = match Url::parse(&format!("{}{path}", base.trim_end_matches('/'))) {
        Ok(url) if matches!(url.scheme(), "http" | "https") => url,
        Ok(_) | Err(url::ParseError::RelativeUrlWithoutBase) => {
            return Ok(unavailable("UnsupportedProtocol"));
        }
        Err(error) => return Err(python_error("InvalidURL", error.to_string())),
    };
    let (status, body) = match exchange(method, url, payload).await {
        Ok(response) => response,
        Err(error) => return Ok(unavailable(failure_kind(&error))),
    };
    let mut result = match loads_bytes(&body) {
        Ok(result) => result,
        Err(error) if error.kind == "RecursionError" => return Err(error.into()),
        Err(error) => return Ok(unavailable(error.kind)),
    };
    if let Value::Object(result) = &mut result
        && status >= 400
    {
        result.insert("statusCode".into(), json!(status));
    }
    Ok(result)
}

/// Replaces each found tool by its name, description and whole JSON as text,
/// which model APIs accept where a nested schema may be refused.
fn with_schema_text(mut result: Value) -> Value {
    if let Some(Value::Array(tools)) = result.get_mut("tools") {
        *tools = tools
            .iter()
            .filter(|tool| tool.is_object())
            .map(|tool| {
                json!({
                    "name": tool["name"],
                    "description": tool["description"],
                    "toolSchemaJson": tool.to_string(),
                })
            })
            .collect();
    }
    result
}

async fn call_tool(base: Option<&str>, args: &Map<String, Value>) -> Result<Value, Fail> {
    let raw = text_arg(args, "arguments_json", "{}");
    let arguments = match loads(raw) {
        Ok(arguments) if arguments.is_object() => arguments,
        Ok(_) => return Ok(error("arguments_json must be a JSON object")),
        Err(failure) if failure.is_decode_error() => {
            return Ok(error("arguments_json must be valid JSON"));
        }
        Err(failure) => return Err(failure.into()),
    };
    if base.is_some() && loads_finite(raw).is_err() {
        return Ok(unavailable("ValueError"));
    }
    let payload = json!({
        "binary_path": args.get("binary_path"),
        "name": args.get("name"),
        "arguments": arguments,
    });
    request(base, Method::POST, "/call", Some(payload)).await
}

async fn reply(base: Option<&str>, name: &str, args: &Map<String, Value>) -> Result<String, Fail> {
    let result = match name {
        "rea_status" => request(base, Method::GET, "/health", None).await?,
        "rea_find_tools" => {
            let found = request(base, Method::POST, "/find", Some(json!(args))).await?;
            with_schema_text(found)
        }
        "rea_call_tool" => call_tool(base, args).await?,
        _ => return Err(python_error("ValueError", format!("unknown tool: {name}"))),
    };
    Ok(dumps(&result))
}

fn rea_tool(
    name: &'static str,
    description: &str,
    properties: Value,
    required: &[&str],
) -> ToolRef {
    let mut schema = json!({"type": "object", "properties": properties});
    if !required.is_empty() {
        schema["required"] = json!(required);
    }
    tool_fn(name, description, schema, move |args, _| async move {
        reply(base_url().as_deref(), name, &args)
            .await
            .map(Value::String)
    })
    .into_ref()
}

pub fn tools() -> Vec<ToolRef> {
    vec![
        rea_tool(
            "rea_status",
            "Check whether the local REA/Ghidra reversing workload is running. Start the reversing workload before opening a binary when it is unavailable.",
            json!({}),
            &[],
        ),
        rea_tool(
            "rea_find_tools",
            "Open a binary found in /workspace with REA and search Ghidra-session-available tools. Use a specific query, then cursor to page through all matches. Each tool's complete schema is returned as JSON text; this call preserves the session and pins the binary bytes.",
            json!({
                "binary_path": {"type": "string"},
                "query": {"type": "string", "default": ""},
                "cursor": {"type": "integer", "default": 0},
                "limit": {"type": "integer", "default": 5},
            }),
            &["binary_path"],
        ),
        rea_tool(
            "rea_call_tool",
            "Call a REA tool discovered by rea_find_tools for a binary in /workspace. Pass the tool's exact name and JSON object arguments. REA Evidence is saved before the result is delivered; the response includes the original structured Evidence or other result and bundle manifest.",
            json!({
                "binary_path": {"type": "string"},
                "name": {"type": "string"},
                "arguments_json": {"type": "string", "default": "{}"},
            }),
            &["binary_path", "name"],
        ),
    ]
}

#[cfg(test)]
mod tests;
