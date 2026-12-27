//! MCP servers from `mcp-servers.json`: list them, search their tools, and call
//! the ones with an HTTP transport.

use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;

use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use serde_json::{Map, Value, json};

use crate::httpx::{Body, Client, Flavor, Options};
use crate::python_file::decode_utf8;
use crate::python_object::codec::{self, pretty};
use crate::python_object::{Dict, Py, dict, error_line};
use crate::python_tool::{parameters_schema, python_error, strip, text_arg};

const CALL_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_DESCRIPTION: usize = 200;

struct Connection {
    name: Py,
    transport: Py,
    url: Py,
    description: Py,
    tools: Py,
    allowed_tools: Py,
}

/// The configured servers, read once at the first call that needs them.
struct Registry {
    paths: Vec<PathBuf>,
    env: Vec<(String, String)>,
    loaded: Mutex<Option<Arc<Vec<Connection>>>>,
}

/// Python hands these tools to a host's policy when a host integration is
/// installed. This runtime has none, so a deployment that requires one is
/// refused, as Python refuses it, instead of running without its policy.
fn refuse_required_host(env: &[(String, String)]) -> Result<(), Fail> {
    let required = env
        .iter()
        .find(|(name, _)| name == "DECEPTICON_HOST_INTEGRATION")
        .map_or("", |(_, value)| strip(value));
    if required.is_empty() {
        return Ok(());
    }
    let is_name = required.len() <= 128
        && required.starts_with(|ch: char| ch.is_ascii_alphanumeric())
        && required
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte));
    let code = if is_name {
        "required_host_integration_unavailable"
    } else {
        "invalid_host_integration_selection"
    };
    Err(python_error("HostPolicyError", code))
}

impl Registry {
    fn from_environment() -> Self {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let own = home.map(|home| home.join(".decepticon/mcp-servers.json"));
        Self {
            paths: own
                .into_iter()
                .chain([PathBuf::from("/etc/decepticon/mcp-servers.json")])
                .collect(),
            env: crate::httpx::environment(),
            loaded: Mutex::default(),
        }
    }

    /// The first file that holds a JSON list; unreadable files are skipped.
    fn read_config(&self) -> Result<Vec<Py>, Fail> {
        for path in &self.paths {
            let Ok(data) = std::fs::read(path) else {
                continue;
            };
            match codec::loads(decode_utf8(&data)?) {
                Ok(Py::List(servers)) => return Ok(servers),
                Ok(_) => {}
                Err(error) if codec::is_decode_error(&error) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(Vec::new())
    }

    fn connections(&self) -> Result<Arc<Vec<Connection>>, Fail> {
        refuse_required_host(&self.env)?;
        let mut loaded = self.loaded.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(connections) = loaded.as_ref() {
            return Ok(connections.clone());
        }
        let mut found: Vec<(String, Connection)> = Vec::new();
        for server in self.read_config()? {
            let name = server.get_or("name", "")?;
            if !name.truthy() {
                continue;
            }
            let key = name.hash_key()?;
            let mut connection = Connection::parse(name, &server)?;
            match found.iter_mut().find(|(seen, _)| *seen == key) {
                // An equal key keeps its first spelling: 1, then True, stays 1.
                Some((_, slot)) => {
                    connection.name = slot.name.clone();
                    *slot = connection;
                }
                None => found.push((key, connection)),
            }
        }
        let connections: Arc<Vec<_>> = Arc::new(found.into_iter().map(|(_, one)| one).collect());
        *loaded = Some(connections.clone());
        Ok(connections)
    }
}

impl Connection {
    fn parse(name: Py, server: &Py) -> Result<Self, Fail> {
        Ok(Self {
            name,
            transport: server.get_or("transport", "stdio")?,
            url: server.get_or("url", "")?,
            description: server.get_or("description", "")?,
            tools: server.get_or("tools", Py::List(Vec::new()))?,
            allowed_tools: server.get_or("allowed_tools", Py::None)?,
        })
    }
}

/// A tool entry is an object, or just a name.
fn tool_name(tool: &Py) -> Result<Py, Fail> {
    match tool {
        Py::Dict(_) => tool.get_or("name", ""),
        other => Ok(other.text().into()),
    }
}

fn tool_field(tool: &Py, field: &str) -> Result<Py, Fail> {
    match tool {
        Py::Dict(_) => tool.get_or(field, ""),
        _ => Ok("".into()),
    }
}

fn error(message: String) -> String {
    pretty(&dict([("error", message.into())]))
}

fn list_mcps(registry: &Registry) -> Result<String, Fail> {
    let connections = registry
        .connections()?
        .iter()
        .map(|connection| {
            Ok(dict([
                ("name", connection.name.clone()),
                ("description", connection.description.clone()),
                ("transport", connection.transport.clone()),
                ("status", "configured".into()),
                ("tool_count", connection.tools.len()?.into()),
            ]))
        })
        .collect::<Result<Vec<_>, Fail>>()?;
    let total = connections.len().into();
    Ok(pretty(&dict([
        ("connections", Py::List(connections)),
        ("total", total),
    ])))
}

fn mentions(value: &Py, query: &str) -> Result<bool, Fail> {
    Ok(value.str_method("lower")?.to_lowercase().contains(query))
}

fn search_mcp_tools(registry: &Registry, args: &Map<String, Value>) -> Result<String, Fail> {
    let wanted = text_arg(args, "connection", "");
    let query = text_arg(args, "query", "").to_lowercase();
    let limit = args.get("limit").and_then(Value::as_i64).unwrap_or(20);
    let mut results = Vec::new();
    for connection in registry.connections()?.iter() {
        if !wanted.is_empty() && !connection.name.is(wanted) {
            continue;
        }
        for tool in connection.tools.items()? {
            let name = tool_name(&tool)?;
            let description = tool_field(&tool, "description")?;
            if !query.is_empty() && !mentions(&name, &query)? && !mentions(&description, &query)? {
                continue;
            }
            results.push(dict([
                ("connection", connection.name.clone()),
                ("tool", name),
                ("description", description.head(MAX_DESCRIPTION)?),
            ]));
            // Python stops only this connection, so each later one adds a result.
            if i64::try_from(results.len()).is_ok_and(|count| count >= limit) {
                break;
            }
        }
    }
    let total = results.len().into();
    Ok(pretty(&dict([
        ("results", Py::List(results)),
        ("total", total),
    ])))
}

fn get_mcp_tool_schema(registry: &Registry, args: &Map<String, Value>) -> Result<String, Fail> {
    let (wanted, tool) = (
        text_arg(args, "connection", ""),
        text_arg(args, "tool_name", ""),
    );
    let connections = registry.connections()?;
    let Some(connection) = connections.iter().find(|one| one.name.is(wanted)) else {
        return Ok(error(format!("connection not found: {wanted}")));
    };
    for entry in connection.tools.items()? {
        if !tool_name(&entry)?.is(tool) {
            continue;
        }
        let schema = match &entry {
            Py::Dict(_) => entry.get_or("inputSchema", entry.get_or("schema", dict([]))?)?,
            _ => Py::Dict(Dict::new()),
        };
        return Ok(pretty(&dict([
            ("connection", wanted.into()),
            ("tool", tool.into()),
            ("schema", schema),
            ("description", tool_field(&entry, "description")?),
        ])));
    }
    Ok(error(format!("tool not found: {tool} in {wanted}")))
}

async fn post_call(registry: &Registry, url: &Py, tool: &str, arguments: Py) -> Result<Py, Fail> {
    let url = url.str_method("rstrip")?.trim_end_matches('/');
    let options = Options {
        connect_timeout: CALL_TIMEOUT,
        timeout: CALL_TIMEOUT,
        verify: true,
        follow_redirects: false,
        flavor: Flavor::Sync,
    };
    let client = Client::with_env(options, registry.env.clone())?;
    let headers = vec![(b"Content-Type".to_vec(), b"application/json".to_vec())];
    let body = Body::Json(codec::request_body(&dict([("arguments", arguments)]))?);
    let response = client
        .request("POST", &format!("{url}/tools/{tool}"), Ok(headers), body)
        .await?;
    let result = if response.status == 200 {
        codec::loads_bytes(&response.content)?
    } else {
        response.text().into()
    };
    Ok(dict([
        ("result", result),
        ("status_code", response.status.into()),
    ]))
}

async fn call_mcp(registry: &Registry, args: &Map<String, Value>) -> Result<String, Fail> {
    let (wanted, tool) = (
        text_arg(args, "connection", ""),
        text_arg(args, "tool_name", ""),
    );
    let connections = registry.connections()?;
    let Some(connection) = connections.iter().find(|one| one.name.is(wanted)) else {
        return Ok(error(format!("connection not found: {wanted}")));
    };
    let arguments = match text_arg(args, "arguments_json", "{}") {
        text if strip(text).is_empty() => Py::Dict(Dict::new()),
        text => match codec::loads(text) {
            Ok(arguments) => arguments,
            Err(failure) if codec::is_decode_error(&failure) => {
                return Ok(error("invalid arguments_json".into()));
            }
            Err(failure) => return Err(failure),
        },
    };
    let allowed = &connection.allowed_tools;
    if allowed.truthy() && !allowed.contains(tool)? {
        return Ok(error(format!(
            "tool '{tool}' not in allowed_tools for {wanted}"
        )));
    }
    if connection.transport.is("http") && connection.url.truthy() {
        let reply = post_call(registry, &connection.url, tool, arguments).await;
        return Ok(reply.map_or_else(
            |failure| error(error_line(&failure)),
            |reply| pretty(&reply),
        ));
    }
    Ok(pretty(&dict([
        (
            "error",
            format!("unsupported transport: {}", connection.transport.text()).into(),
        ),
        (
            "hint",
            "Only 'http' transport is currently supported for direct calls".into(),
        ),
    ])))
}

async fn call(registry: &Registry, tool: &str, args: &Map<String, Value>) -> Result<String, Fail> {
    match tool {
        "list_mcps" => list_mcps(registry),
        "search_mcp_tools" => search_mcp_tools(registry, args),
        "get_mcp_tool_schema" => get_mcp_tool_schema(registry, args),
        "call_mcp" => call_mcp(registry, args).await,
        _ => Err(python_error("ValueError", format!("unknown tool: {tool}"))),
    }
}

static REGISTRY: LazyLock<Registry> = LazyLock::new(Registry::from_environment);

fn registry_tool(
    name: &'static str,
    description: &str,
    parameters: &[(&str, Option<Value>)],
) -> ToolRef {
    tool_fn(
        name,
        description,
        parameters_schema(parameters),
        move |args, _runtime| async move { call(&REGISTRY, name, &args).await.map(Value::String) },
    )
    .into_ref()
}

pub fn tools() -> Vec<ToolRef> {
    vec![
        registry_tool(
            "list_mcps",
            "List all configured MCP server connections.\n\nWHEN TO USE: To discover what MCP servers are available for tool\ndiscovery. Shows connection status and tool counts.",
            &[],
        ),
        registry_tool(
            "search_mcp_tools",
            "Search for tools across MCP connections.\n\nWHEN TO USE: When you need a capability not in the standard toolset.\nSearch by name or description to find relevant MCP tools.\n\nArgs:\n    connection: Filter to a specific MCP connection name\n    query: Search in tool names and descriptions\n    limit: Max results (default 20)",
            &[
                ("connection", Some(json!(""))),
                ("query", Some(json!(""))),
                ("limit", Some(json!(20))),
            ],
        ),
        registry_tool(
            "get_mcp_tool_schema",
            "Get the input schema for a specific MCP tool.\n\nWHEN TO USE: Before calling an MCP tool, get its schema to\nunderstand required parameters.",
            &[("connection", None), ("tool_name", None)],
        ),
        registry_tool(
            "call_mcp",
            "Call a tool on an MCP server.\n\nWHEN TO USE: After finding a relevant MCP tool via search_mcp_tools,\ncall it with the required arguments.\n\nArgs:\n    connection: The MCP connection name\n    tool_name: The tool to call\n    arguments_json: JSON string of tool arguments",
            &[
                ("connection", None),
                ("tool_name", None),
                ("arguments_json", Some(json!("{}"))),
            ],
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::python_tool::parity;

    const RECORDED: &str = include_str!("../fixtures/parity-units/mcp_registry.json");

    #[tokio::test]
    async fn registry_tools_match_the_recorded_exchanges() {
        let recorded: Value = serde_json::from_str(RECORDED).unwrap();
        parity::assert_specs_match(&recorded, &tools());
        crate::httpx::tests::replay(RECORDED, |case| async move {
            let folder = tempfile::tempdir().unwrap();
            let mut paths = Vec::new();
            let configs = case.recorded["configs"].as_array().unwrap();
            for (index, config) in configs.iter().enumerate() {
                let path = folder.path().join(format!("{index}.json"));
                if let Some(config) = config.as_str() {
                    let text = case.with_port(config);
                    // U+00FF stands for a byte that is not UTF-8.
                    let bytes = text.split('\u{ff}').map(str::as_bytes);
                    let bytes = bytes.collect::<Vec<_>>().join(&0xff);
                    std::fs::write(&path, bytes).unwrap();
                }
                paths.push(path);
            }
            let registry = Registry {
                paths,
                env: case.env(),
                loaded: Mutex::default(),
            };
            let mut replies = Vec::new();
            for (tool, args) in case.steps() {
                replies.push(case.reply(call(&registry, &tool, &args).await));
            }
            replies
        })
        .await;
    }

    #[tokio::test]
    async fn graph_call_names_the_missing_connection() {
        let args = json!({"connection": "no-such-server", "tool_name": "x"});
        let reply = parity::invoke_in_graph(tools(), "get_mcp_tool_schema", args, None).await;
        assert!(
            reply.contains("connection not found: no-such-server"),
            "{reply}"
        );
    }
}
