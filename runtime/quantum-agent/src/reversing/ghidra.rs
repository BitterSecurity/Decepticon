//! Ghidra analysis through a running MCP bridge, or headless without one.

use std::time::Duration;

use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use reqwest::{Client, Method, Url};
use serde_json::{Map, Value, json};

use super::ghidra_headless::{find_analyze_headless, run_headless};
use super::scripts::{HEADLESS_ANALYSIS, HEADLESS_DECOMPILE};
use crate::python_json::loads_bytes;
use crate::python_tool::{object, pretty, python_error, text_arg, truthy};
use crate::python_value::{contains, items, iterate_or_empty, value_prefix};

const MAX_FUNCTION_NAME: usize = 256;

type Object = Map<String, Value>;

/// Where Ghidra is, read from the environment for each call.
#[derive(Clone, Debug)]
pub(super) struct Config {
    pub(super) install_dir: String,
    pub(super) mcp_url: String,
    pub(super) headless_timeout: u64,
}

impl Config {
    fn from_env() -> Result<Self, Fail> {
        let read = |name: &str, default: &str| std::env::var(name).unwrap_or(default.into());
        let timeout = read("GHIDRA_HEADLESS_TIMEOUT", "300");
        Ok(Self {
            install_dir: read("GHIDRA_INSTALL_DIR", "/opt/ghidra"),
            mcp_url: read("GHIDRA_MCP_URL", "http://127.0.0.1:8089"),
            headless_timeout: timeout.trim().parse().map_err(|_| {
                python_error(
                    "ValueError",
                    format!("GHIDRA_HEADLESS_TIMEOUT is not a number of seconds: {timeout:?}"),
                )
            })?,
        })
    }

    async fn request(
        &self,
        method: Method,
        endpoint: &str,
        body: Option<Value>,
        seconds: u64,
    ) -> Result<Vec<u8>, Fail> {
        let url = format!("{}{endpoint}", self.mcp_url);
        let url = Url::parse(&url)
            .map_err(|_| python_error("ValueError", format!("unknown url type: '{url}'")))?;
        let limit = Duration::from_secs(seconds);
        let unreachable =
            |error: reqwest::Error| python_error("URLError", error.without_url().to_string());
        let client = Client::builder()
            .connect_timeout(limit)
            .read_timeout(limit)
            .build()
            .map_err(unreachable)?;
        let mut request = client.request(method, url);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(unreachable)?;
        Ok(response.bytes().await.map_err(unreachable)?.to_vec())
    }

    async fn mcp_available(&self) -> Result<bool, Fail> {
        let body = match self.request(Method::GET, "/mcp/health", None, 3).await {
            Ok(body) => body,
            Err(Fail::Py("URLError", _)) => return Ok(false),
            Err(error) => return Err(error),
        };
        match loads_bytes(&body) {
            Ok(health) => Ok(object(&health)?
                .get("status")
                .is_some_and(|status| status == "ok")),
            Err(error) if error.is_decode_error() => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    async fn mcp_post(&self, endpoint: &str, payload: Value) -> Result<Value, Fail> {
        let body = self
            .request(Method::POST, endpoint, Some(payload), 60)
            .await?;
        Ok(loads_bytes(&body)?)
    }

    async fn status(&self) -> Result<Value, Fail> {
        Ok(json!({
            "headless": find_analyze_headless(&self.install_dir).is_some(),
            "mcp": self.mcp_available().await?,
            "ghidra_install_dir": self.install_dir,
            "ghidra_mcp_url": self.mcp_url,
        }))
    }
}

/// Python `data.get(key, default)`.
fn field(data: &Object, key: &str, default: Value) -> Value {
    data.get(key).cloned().unwrap_or(default)
}

/// Keeps the entries with a truthy value, as the result `to_dict` methods do.
fn without_empty<const N: usize>(entries: [(&str, Value); N]) -> Value {
    entries
        .into_iter()
        .filter(|(_, value)| truthy(value))
        .map(|(key, value)| (key.to_owned(), value))
        .collect::<Object>()
        .into()
}

fn function_entry(function: &Value) -> Result<Value, Fail> {
    let function = items(function)?;
    let missing: Vec<_> = ["name", "address"]
        .into_iter()
        .filter(|key| !function.contains_key(*key))
        .map(|key| format!("'{key}'"))
        .collect();
    if !missing.is_empty() {
        let plural = if missing.len() == 1 { "" } else { "s" };
        return Err(python_error(
            "TypeError",
            format!(
                "GhidraFunction.__init__() missing {} required positional argument{plural}: {}",
                missing.len(),
                missing.join(" and ")
            ),
        ));
    }
    let get = |key| field(function, key, Value::Null);
    Ok(without_empty([
        ("name", get("name")),
        ("address", get("address")),
        ("size", get("size")),
        ("calling_convention", get("calling_convention")),
        ("signature", get("signature")),
    ]))
}

/// The reply for a backend's analysis document.
fn analysis(data: &Value) -> Result<Value, Fail> {
    let data = object(data)?;
    let mut functions = Vec::new();
    for function in iterate_or_empty(Some(&value_prefix(
        &field(data, "functions", json!([])),
        500,
    )?))? {
        functions.push(function_entry(&function)?);
    }
    let imports = value_prefix(&field(data, "imports", json!([])), 500)?;
    let exports = value_prefix(&field(data, "exports", json!([])), 200)?;
    let mut reply = json!({
        "program_name": field(data, "program_name", json!("")),
        "language": field(data, "language", json!("")),
        "image_base": field(data, "image_base", json!("")),
        "function_count": field(data, "function_count", json!(0)),
    });
    for (key, value) in [
        ("functions", json!(functions)),
        ("imports", imports),
        ("exports", exports),
    ] {
        if truthy(&value) {
            reply[key] = value;
        }
    }
    Ok(reply)
}

/// The `error` of a headless result. Its output tails are not reported, as in
/// Python.
fn headless_error(data: &Value) -> Result<Option<&Value>, Fail> {
    if !contains(data, "error")? {
        return Ok(None);
    }
    data.get("error").map(Some).ok_or_else(|| {
        python_error(
            "TypeError",
            "list indices must be integers or slices, not str",
        )
    })
}

async fn analyze(config: &Config, binary: &str) -> Result<Value, Fail> {
    if config.mcp_available().await? {
        let payload = json!({"binary_path": binary});
        let reply = config.mcp_post("/mcp/analyze", payload).await;
        // Any bridge failure falls back to the headless run below.
        if let Ok(reply) = reply.and_then(|data| analysis(&data)) {
            return Ok(reply);
        }
    }
    let data = run_headless(config, binary, HEADLESS_ANALYSIS, &[]).await?;
    let Some(error) = headless_error(&data)? else {
        return analysis(&data);
    };
    let mut reply = json!({
        "program_name": "",
        "language": "",
        "image_base": "",
        "function_count": 0,
    });
    if truthy(error) {
        reply["error"] = error.clone();
    }
    Ok(reply)
}

fn decompilation(data: &Value, function: &str) -> Result<Value, Fail> {
    let data = object(data)?;
    Ok(without_empty([
        (
            "function_name",
            field(data, "function_name", json!(function)),
        ),
        ("address", field(data, "address", json!(""))),
        ("source", field(data, "source", json!(""))),
        ("return_type", field(data, "return_type", json!(""))),
    ]))
}

async fn decompile(config: &Config, binary: &str, function: &str) -> Result<Value, Fail> {
    let failed =
        |source: Value| without_empty([("function_name", json!(function)), ("source", source)]);
    if config.mcp_available().await? {
        let payload = json!({"binary_path": binary, "function": function});
        let reply = config.mcp_post("/mcp/decompile", payload).await;
        // Any bridge failure falls back to the headless run below.
        if let Ok(reply) = reply.and_then(|data| decompilation(&data, function)) {
            return Ok(reply);
        }
    }
    let length = function.chars().count();
    if function.is_empty() || length > MAX_FUNCTION_NAME || function.contains(['\0', '\n', '\r']) {
        return Ok(failed(json!(format!(
            "invalid function name: contains NUL/newline or exceeds 256 chars (len={length})"
        ))));
    }
    let data = run_headless(config, binary, HEADLESS_DECOMPILE, &[function]).await?;
    match headless_error(&data)? {
        Some(error) => Ok(failed(error.clone())),
        None => decompilation(&data, function),
    }
}

fn xref_entries(data: &Value, address: &str) -> Result<Vec<Value>, Fail> {
    let xrefs = value_prefix(&field(object(data)?, "xrefs", json!([])), 200)?;
    let mut entries = Vec::new();
    for xref in iterate_or_empty(Some(&xrefs))? {
        let xref = object(&xref)?;
        entries.push(without_empty([
            ("from_address", field(xref, "from_address", json!(""))),
            ("to_address", field(xref, "to_address", json!(address))),
            ("ref_type", field(xref, "ref_type", json!(""))),
            ("from_function", field(xref, "from_function", json!(""))),
        ]));
    }
    Ok(entries)
}

/// Cross-references from the bridge; without one, or when it fails, none.
async fn xrefs(config: &Config, binary: &str, address: &str) -> Result<Value, Fail> {
    let mut entries = Vec::new();
    if config.mcp_available().await? {
        let payload = json!({"binary_path": binary, "address": address});
        let reply = config.mcp_post("/mcp/xrefs", payload).await;
        if let Ok(found) = reply.and_then(|data| xref_entries(&data, address)) {
            entries = found;
        }
    }
    Ok(json!({"count": entries.len(), "xrefs": entries}))
}

pub(super) async fn reply(config: &Config, name: &str, args: &Object) -> Result<String, Fail> {
    let binary = text_arg(args, "binary", "");
    let reply = match name {
        "ghidra_analyze" => analyze(config, binary).await?,
        "ghidra_decompile" => decompile(config, binary, text_arg(args, "function", "")).await?,
        "ghidra_xrefs" => xrefs(config, binary, text_arg(args, "address", "")).await?,
        "ghidra_status" => config.status().await?,
        "re_status" => json!({"ghidra": config.status().await?}),
        _ => return Err(python_error("ValueError", format!("unknown tool: {name}"))),
    };
    Ok(pretty(&reply))
}

fn ghidra_tool(name: &'static str, description: &str, parameters: &[&str]) -> ToolRef {
    let properties: Object = parameters
        .iter()
        .map(|parameter| ((*parameter).into(), json!({"type": "string"})))
        .collect();
    let mut schema = json!({"type": "object", "properties": properties});
    if !parameters.is_empty() {
        schema["required"] = json!(parameters);
    }
    tool_fn(name, description, schema, move |args, _| async move {
        let config = Config::from_env()?;
        reply(&config, name, &args).await.map(Value::String)
    })
    .into_ref()
}

pub(super) fn tools() -> Vec<ToolRef> {
    vec![
        ghidra_tool(
            "ghidra_analyze",
            "Run full Ghidra analysis on a binary — functions, imports, exports.\n\nAuto-selects backend: Ghidra MCP if a server is running, headless\n``analyzeHeadless`` otherwise.  Returns structured JSON with up to\n500 functions, 500 imports, and 200 exports.",
            &["binary"],
        ),
        ghidra_tool(
            "ghidra_decompile",
            "Decompile a single function from a binary using Ghidra.\n\n``function`` can be a symbol name (e.g. ``main``) or a hex address\n(e.g. ``0x401000``).  Returns C pseudocode from the Ghidra\ndecompiler.",
            &["binary", "function"],
        ),
        ghidra_tool(
            "ghidra_xrefs",
            "Get cross-references to an address or symbol in a Ghidra-analyzed binary.\n\nRequires a running Ghidra MCP server.  Returns up to 200 xrefs\nwith source function context.",
            &["binary", "address"],
        ),
        ghidra_tool(
            "ghidra_status",
            "Check Ghidra availability — headless install and MCP server.",
            &[],
        ),
        ghidra_tool(
            "re_status",
            "Report which reverse engineering backends are available.",
            &[],
        ),
    ]
}
