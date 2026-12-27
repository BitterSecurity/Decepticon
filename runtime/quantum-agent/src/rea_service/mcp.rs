//! A client for one MCP server process that speaks JSON lines on its standard
//! input and output. It sends the messages of `fastmcp` 4.0.11 in legacy mode.

use std::collections::{HashMap, HashSet};
use std::process::Stdio;
use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::time::Duration;

use quantum_agent_harness::prelude::Fail;
use rustix::process::{Pid, Signal, kill_process_group};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{Mutex, oneshot};

use super::Settings;
use crate::python_file::os_fail;
use crate::python_json::loads;
use crate::python_tool::python_error;

const PROTOCOLS: [&str; 4] = ["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"];
/// How long the process has to end after its input closes, and after each signal.
const GRACE: Duration = Duration::from_secs(2);
const MAX_PAGES: usize = 250;

pub(super) struct CallResult {
    pub(super) is_error: bool,
    content: Vec<Value>,
    pub(super) structured: Option<Value>,
}

impl CallResult {
    pub(super) fn texts(&self) -> impl Iterator<Item = &str> {
        let blocks = self.content.iter().filter(|block| block["type"] == "text");
        blocks.filter_map(|block| block["text"].as_str())
    }
}

/// Requests that wait for a reply, or nothing once the connection is closed.
struct Waiting(StdMutex<Option<HashMap<u64, oneshot::Sender<Value>>>>);

impl Waiting {
    fn with<T>(
        &self,
        work: impl FnOnce(&mut Option<HashMap<u64, oneshot::Sender<Value>>>) -> T,
    ) -> T {
        work(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn close(&self) {
        self.with(|waiting| *waiting = None);
    }
}

type Input = Arc<Mutex<Option<ChildStdin>>>;

pub(super) struct McpClient {
    child: Mutex<Child>,
    input: Input,
    waiting: Arc<Waiting>,
    last_id: StdMutex<u64>,
}

fn closed() -> Fail {
    python_error("ConnectionClosedError", "Connection closed")
}

/// Pydantic's `ValidationError`, which is a `ValueError`.
fn malformed(what: &str) -> Fail {
    python_error("ValueError", format!("invalid MCP message: {what}"))
}

/// Writes one line, or nothing when the process has closed its input.
async fn write(input: &Input, message: &Value) -> Result<(), Fail> {
    let mut input = input.lock().await;
    let pipe = input.as_mut().ok_or_else(closed)?;
    let line = format!("{message}\n");
    pipe.write_all(line.as_bytes()).await.map_err(|_| closed())
}

/// Reads messages until the process closes its output.
async fn read_messages(output: ChildStdout, input: Input, waiting: Arc<Waiting>) {
    let mut output = BufReader::new(output);
    let mut line = Vec::new();
    while matches!(output.read_until(b'\n', &mut line).await, Ok(count) if count > 0) {
        let text = String::from_utf8_lossy(&line);
        match loads(&text) {
            Ok(message) => {
                if receive(message, &input, &waiting).await.is_err() {
                    waiting.close();
                }
            }
            Err(error) => eprintln!("Failed to parse JSONRPC message from server: {error}"),
        }
        line.clear();
    }
    waiting.close();
}

async fn receive(message: Value, input: &Input, waiting: &Waiting) -> Result<(), Fail> {
    let Some(id) = message.get("id") else {
        return Ok(());
    };
    if let Some(method) = message["method"].as_str() {
        return write(input, &answer(id, method)).await;
    }
    let sender = waiting.with(|waiting| waiting.as_mut()?.remove(&id.as_u64()?));
    if let Some(sender) = sender {
        // The caller may have stopped waiting; then nobody needs the reply.
        drop(sender.send(message));
    }
    Ok(())
}

/// The proxy client offers roots, sampling and elicitation, but has no caller
/// of its own to pass such a request to.
fn answer(id: &Value, method: &str) -> Value {
    let error = match method {
        "ping" => return json!({"jsonrpc": "2.0", "id": id, "result": {}}),
        "roots/list" | "sampling/createMessage" | "elicitation/create" => {
            json!({"code": -32603, "message": "No active context found."})
        }
        _ => json!({"code": -32601, "message": "Method not found", "data": method}),
    };
    json!({"jsonrpc": "2.0", "id": id, "error": error})
}

impl McpClient {
    /// Starts REA and gives the client with the tools it lists.
    pub(super) async fn start(settings: &Settings) -> Result<(Self, Map<String, Value>), Fail> {
        let mut child = Command::new("node")
            .arg(&settings.entry)
            .arg("mcp")
            .env_clear()
            .envs(&settings.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| os_fail(&error, "node".as_ref()))?;
        let output = child.stdout.take().ok_or_else(closed)?;
        let input = Arc::new(Mutex::new(child.stdin.take()));
        let waiting = Arc::new(Waiting(StdMutex::new(Some(HashMap::new()))));
        tokio::spawn(read_messages(output, input.clone(), waiting.clone()));
        let client = Self {
            child: Mutex::new(child),
            input,
            waiting,
            last_id: StdMutex::new(0),
        };
        let tools = async {
            client.initialize().await?;
            client.list_tools().await
        };
        match tools.await {
            Ok(tools) => Ok((client, tools)),
            Err(error) => {
                client.stop().await;
                Err(error)
            }
        }
    }

    async fn request(&self, method: &str, params: Option<Value>) -> Result<Value, Fail> {
        let id = {
            let mut last = self.last_id.lock().unwrap_or_else(PoisonError::into_inner);
            *last += 1;
            *last
        };
        let mut message = json!({"jsonrpc": "2.0", "id": id, "method": method});
        if let Some(mut params) = params {
            if method == "tools/call" {
                params["_meta"] = json!({"progressToken": id});
            }
            message["params"] = params;
        }
        let (sender, receiver) = oneshot::channel();
        let open = self
            .waiting
            .with(|waiting| waiting.as_mut().map(|map| map.insert(id, sender)));
        open.ok_or_else(closed)?;
        write(&self.input, &message).await?;
        let mut reply = receiver.await.map_err(|_| closed())?;
        match reply.get_mut("result") {
            Some(result) => Ok(result.take()),
            None => {
                let message = reply["error"]["message"].as_str().unwrap_or_default();
                Err(python_error("MCPError", message))
            }
        }
    }

    async fn initialize(&self) -> Result<(), Fail> {
        let params = json!({
            "protocolVersion": PROTOCOLS[PROTOCOLS.len() - 1],
            "capabilities": {
                "sampling": {},
                "elicitation": {"form": {}, "url": {}},
                "roots": {"listChanged": true},
            },
            "clientInfo": {"name": "mcp", "version": "0.1.0"},
        });
        let result = self.request("initialize", Some(params)).await?;
        let version = result["protocolVersion"].as_str();
        let version = version.ok_or_else(|| malformed("protocolVersion"))?;
        if !PROTOCOLS.contains(&version) {
            return Err(python_error(
                "RuntimeError",
                format!("Unsupported protocol version from the server: {version}"),
            ));
        }
        let initialized = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
        write(&self.input, &initialized).await
    }

    async fn list_tools(&self) -> Result<Map<String, Value>, Fail> {
        let mut tools = Map::new();
        let mut cursors = HashSet::new();
        let mut params = None;
        for _ in 0..MAX_PAGES {
            let page = self.request("tools/list", params).await?;
            let listed = page["tools"].as_array().ok_or_else(|| malformed("tools"))?;
            for tool in listed {
                let (name, tool) = read_tool(tool)?;
                tools.insert(name, tool);
            }
            let cursor = page["nextCursor"].as_str().map(str::to_owned);
            let Some(cursor) = cursor.filter(|cursor| cursors.insert(cursor.clone())) else {
                return Ok(tools);
            };
            params = Some(json!({"cursor": cursor}));
        }
        let message = format!("Reached auto-pagination limit ({MAX_PAGES} pages) for list_tools.");
        Err(python_error("RuntimeError", message))
    }

    pub(super) async fn call(&self, name: &str, arguments: Value) -> Result<CallResult, Fail> {
        let params = json!({"name": name, "arguments": arguments});
        read_result(self.request("tools/call", Some(params)).await?)
    }

    /// Closes the input of the process and waits, then signals its group.
    pub(super) async fn stop(&self) {
        self.input.lock().await.take();
        self.waiting.close();
        let mut child = self.child.lock().await;
        let group = child.id().and_then(|id| i32::try_from(id).ok());
        let Some(group) = group.and_then(Pid::from_raw) else {
            return;
        };
        for signal in [Signal::TERM, Signal::KILL] {
            if tokio::time::timeout(GRACE, child.wait()).await.is_ok() {
                return;
            }
            if let Err(error) = kill_process_group(group, signal) {
                eprintln!("cannot signal the MCP server: {error}");
            }
        }
        if tokio::time::timeout(GRACE, child.wait()).await.is_err() {
            eprintln!("MCP server process is still alive after the kill escalation");
        }
    }
}

fn read_result(result: Value) -> Result<CallResult, Fail> {
    let Value::Object(mut result) = result else {
        return Err(malformed("result"));
    };
    let is_error = match result.get("isError") {
        None => false,
        Some(flag) => flag.as_bool().ok_or_else(|| malformed("isError"))?,
    };
    let structured = match result.remove("structuredContent") {
        None | Some(Value::Null) => None,
        Some(value @ Value::Object(_)) => Some(value),
        Some(_) => return Err(malformed("structuredContent")),
    };
    let Some(Value::Array(content)) = result.remove("content") else {
        return Err(malformed("content"));
    };
    if !content.iter().all(is_content_block) {
        return Err(malformed("content"));
    }
    Ok(CallResult {
        is_error,
        content,
        structured,
    })
}

fn is_content_block(block: &Value) -> bool {
    let texts = |names: &[&str]| names.iter().all(|name| block[*name].is_string());
    match block["type"].as_str() {
        Some("text") => texts(&["text"]),
        Some("image" | "audio") => texts(&["data", "mimeType"]),
        Some("resource_link") => texts(&["name", "uri"]),
        Some("resource") => block["resource"]["uri"].is_string(),
        _ => false,
    }
}

/// `model.model_dump(by_alias=True)`: only the known fields, null when absent.
fn fields(value: &Value, names: &[&str]) -> Value {
    if value.is_null() {
        return Value::Null;
    }
    let known = names
        .iter()
        .map(|name| ((*name).to_owned(), value[*name].clone()));
    Value::Object(known.collect())
}

fn read_tool(tool: &Value) -> Result<(String, Value), Fail> {
    let name = tool["name"].as_str().ok_or_else(|| malformed("name"))?;
    let description = &tool["description"];
    if !tool["inputSchema"].is_object() || !(description.is_null() || description.is_string()) {
        return Err(malformed(name));
    }
    let icons = tool["icons"].as_array().map(|icons| {
        icons
            .iter()
            .map(|icon| fields(icon, &["src", "mimeType", "sizes", "theme"]))
            .collect::<Vec<_>>()
    });
    let hints = [
        "title",
        "readOnlyHint",
        "destructiveHint",
        "idempotentHint",
        "openWorldHint",
    ];
    let dumped = json!({
        "name": name,
        "title": tool["title"],
        "description": description,
        "inputSchema": tool["inputSchema"],
        "execution": fields(&tool["execution"], &["taskSupport"]),
        "outputSchema": tool["outputSchema"],
        "icons": icons,
        "annotations": fields(&tool["annotations"], &hints),
        "_meta": tool["_meta"],
    });
    Ok((name.to_owned(), dumped))
}
