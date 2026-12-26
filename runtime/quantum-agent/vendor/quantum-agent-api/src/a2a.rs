//! `/a2a/{assistant_id}`: the A2A (Agent2Agent) protocol over JSON-RPC 2.0
//! (`langgraph_api.api.a2a`, langgraph-api 0.18.3). Every assistant is its own A2A agent.
//!
//! - `POST /a2a/{id}` (and `/a2a/{id}/`) takes one JSON-RPC request: `SendMessage`,
//!   `SendStreamingMessage` (SSE, each `data:` a JSON-RPC response), `GetTask`, `CancelTask`,
//!   `ListTasks`, `GetExtendedAgentCard`. The v0.x names `message/send`, `message/stream`,
//!   `tasks/get`, `tasks/cancel` are accepted and answer in the spec's lowercase format
//!   (`agent`, `completed`, `{"result": {"task": …}}` unwrapped). The `Accept` header must
//!   allow `application/json` (`text/event-stream` for streaming), else 400.
//! - `GET /a2a/{id}`, `/a2a/{id}/.well-known/agent-card.json`, `…/agent.json`: the agent card;
//!   `GET /.well-known/agent-card.json?assistant_id=…` (falling back to
//!   `DEFAULT_A2A_ASSISTANT_ID`, then the TCK file). `DELETE /a2a/{id}` → 405.
//! - A task is one run: its id is `"{contextId}:{run_id}"` (the context is the thread). Run
//!   statuses map to task states; a successful run whose thread is interrupted is
//!   `input-required` (with an `Interrupt` artifact), and a later message with the task id
//!   resumes it (`command.resume`, a data part `{"resume": …}`, or text). History is built from
//!   the thread's messages, stamped with the task (`additional_kwargs.a2a`), scoped by
//!   `historyScope` / the `LangGraph-A2A-History-Scope` header and cut to `historyLength`.
//! - Requests run with the caller's permissions (custom auth applies as on the API routes).
//! - The A2UI v0.9 extension (`a2ui.rs`): an assistant enables it with a boolean
//!   `metadata.a2a.a2ui` (else `A2A_A2UI_ENABLED`) and a request activates it by listing
//!   `https://a2ui.org/a2a-extension/a2ui/v0.9` in `A2A-Extensions` / `X-A2A-Extensions`. Then
//!   the card advertises it (and `application/json+a2ui` modes), client data parts with an A2UI
//!   `mimeType` (`application/json+a2ui`, or the compat `application/a2ui+json`, whichever the
//!   request used is kept for the task) become `data` content blocks after schema validation
//!   (`-32602` otherwise), agent `data` blocks and the JSON results of the tools named in
//!   `A2A_A2UI_TOOL_CALL_RESULTS` become A2UI data parts, and the run's `metadata.a2a` records
//!   `a2ui` / `a2ui_active` / `a2ui_mime_type`. An invalid agent payload is an internal error
//!   in a response and dropped (with a warning) from history and tool results.
//!
//! Streaming reports the engine's message events (`messages` tuples): a token-streaming model
//! yields one `working` update per chunk with that chunk's text, where the reference's legacy
//! `messages/partial` events carry the accumulated message.

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use bytes::Bytes;
use futures::StreamExt;
use serde_json::{Map, Value, json};

use crate::a2ui::{self, A2UI_EXTENSION_URI, A2UI_MIME_TYPE, A2uiError, Direction};
use crate::auth::ReqAuth;
use crate::meta::DbResult;
use crate::model::{Assistant, Run, Thread, contains, now};
use crate::runs::{RunRequest, cancel_run, cancel_reason, create_run};
use crate::state::App;

pub const MAX_HISTORY_LENGTH_REQUESTED: i64 = 10;
pub const HISTORY_SCOPE_EXTENSION_URI: &str = "https://langchain.com/a2a/extensions/history-scope/v1";
pub const HISTORY_SCOPE_HEADER: &str = "LangGraph-A2A-History-Scope";
const A2A_EXTENSIONS_HEADER: &str = "A2A-Extensions";
const A2UI_EXTENSIONS_HEADER: &str = "X-A2A-Extensions";
/// The langgraph-api version this module implements (the agent card's `version`).
pub const AGENT_CARD_VERSION: &str = crate::UPSTREAM_API_VERSION;

pub const ERROR_CODE_PARSE_ERROR: i64 = -32700;
pub const ERROR_CODE_INVALID_REQUEST: i64 = -32600;
pub const ERROR_CODE_METHOD_NOT_FOUND: i64 = -32601;
pub const ERROR_CODE_INVALID_PARAMS: i64 = -32602;
pub const ERROR_CODE_INTERNAL_ERROR: i64 = -32603;
pub const ERROR_CODE_TASK_NOT_FOUND: i64 = -32001;
pub const ERROR_CODE_TASK_NOT_CANCELABLE: i64 = -32002;
pub const ERROR_CODE_PUSH_NOTIFICATION_NOT_SUPPORTED: i64 = -32003;
pub const ERROR_CODE_UNSUPPORTED_OPERATION: i64 = -32004;
pub const ERROR_CODE_CONTENT_TYPE_NOT_SUPPORTED: i64 = -32005;
pub const ERROR_CODE_INVALID_AGENT_RESPONSE: i64 = -32006;

const DEFAULT_MODES: [&str; 2] = ["application/json", "text/plain"];
const TERMINAL_STATES: [&str; 4] = ["TASK_STATE_COMPLETED", "TASK_STATE_FAILED", "TASK_STATE_CANCELED", "TASK_STATE_REJECTED"];
const CONTEXT_SEARCH_LIMIT: usize = 1000;
const KNOWN_METHODS: [&str; 6] = ["SendMessage", "SendStreamingMessage", "GetTask", "CancelTask", "ListTasks", "GetExtendedAgentCard"];
const PARTS_ONLY: &str = "A2A agents support 'text', 'data', and 'file' parts only.";

pub fn routes() -> axum::Router<App> {
    // the A2UI validators are compiled with the routes (upstream: at import)
    a2ui::warm_up();
    axum::Router::new()
        .route("/a2a/{assistant_id}", any(assistant_endpoint))
        .route("/a2a/{assistant_id}/", any(assistant_endpoint))
        .route("/a2a/{assistant_id}/.well-known/agent-card.json", get(assistant_card_endpoint))
        .route("/a2a/{assistant_id}/.well-known/agent.json", get(assistant_card_endpoint))
        .route("/.well-known/agent-card.json", get(root_card_endpoint))
}

// ---------------------------------------------------------------------------- request context

/// What the method handlers need of the HTTP request.
#[derive(Clone)]
struct Req {
    app: App,
    who: ReqAuth,
    headers: HeaderMap,
    uri: Uri,
}

impl Req {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }
}

/// A JSON-RPC error object.
#[derive(Debug, Clone, PartialEq)]
struct RpcErr {
    code: i64,
    message: String,
    data: Option<Value>,
}

impl From<crate::meta::DbError> for RpcErr {
    fn from(e: crate::meta::DbError) -> Self {
        tracing::error!(error = %e.message, "database error");
        RpcErr::internal()
    }
}

impl RpcErr {
    fn new(code: i64, message: impl Into<String>) -> Self {
        RpcErr { code, message: message.into(), data: None }
    }

    fn params(message: impl Into<String>) -> Self {
        Self::new(ERROR_CODE_INVALID_PARAMS, message)
    }

    fn internal() -> Self {
        Self::new(ERROR_CODE_INTERNAL_ERROR, "Internal server error")
    }

    fn json(&self) -> Value {
        let mut m = Map::new();
        m.insert("code".into(), json!(self.code));
        m.insert("message".into(), json!(self.message));
        if let Some(d) = &self.data {
            m.insert("data".into(), d.clone());
        }
        Value::Object(m)
    }
}

type RpcResult = Result<Value, RpcErr>;

// ---------------------------------------------------------------------------- pure helpers

/// `"{context_id}:{run_id}"`.
pub fn make_task_id(context_id: &str, run_id: &str) -> String {
    format!("{context_id}:{run_id}")
}

/// `(context_id, run_id)` of a task id; a bare run id has an empty context.
pub fn parse_task_id(task_id: &str) -> (String, String) {
    match task_id.split_once(':') {
        Some((c, r)) => (c.to_string(), r.to_string()),
        None => (String::new(), task_id.to_string()),
    }
}

/// A run status as an A2A task state (an externally cancelled run is `canceled`).
pub fn lg_status_to_a2a_state(status: &str) -> &'static str {
    match status {
        "pending" => "TASK_STATE_SUBMITTED",
        "running" => "TASK_STATE_WORKING",
        "success" => "TASK_STATE_COMPLETED",
        "interrupted" => "TASK_STATE_CANCELED",
        "error" | "timeout" => "TASK_STATE_FAILED",
        _ => "TASK_STATE_SUBMITTED",
    }
}

/// The state of a run's task: a successful run on an interrupted thread awaits input.
pub fn task_state_for_run(run_status: &str, thread_status: Option<&str>) -> &'static str {
    if run_status == "success" && thread_status == Some("interrupted") {
        return "TASK_STATE_INPUT_REQUIRED";
    }
    lg_status_to_a2a_state(run_status)
}

fn role_v1_to_legacy(r: &str) -> Option<&'static str> {
    match r {
        "ROLE_USER" => Some("user"),
        "ROLE_AGENT" => Some("agent"),
        _ => None,
    }
}

fn state_v1_to_legacy(s: &str) -> Option<&'static str> {
    Some(match s {
        "TASK_STATE_SUBMITTED" => "submitted",
        "TASK_STATE_WORKING" => "working",
        "TASK_STATE_COMPLETED" => "completed",
        "TASK_STATE_FAILED" => "failed",
        "TASK_STATE_CANCELED" => "canceled",
        "TASK_STATE_INPUT_REQUIRED" => "input-required",
        "TASK_STATE_REJECTED" => "rejected",
        "TASK_STATE_AUTH_REQUIRED" => "auth-required",
        _ => return None,
    })
}

fn state_legacy_to_v1(s: &str) -> Option<&'static str> {
    Some(match s {
        "submitted" => "TASK_STATE_SUBMITTED",
        "working" => "TASK_STATE_WORKING",
        "completed" => "TASK_STATE_COMPLETED",
        "failed" => "TASK_STATE_FAILED",
        "canceled" => "TASK_STATE_CANCELED",
        "input-required" => "TASK_STATE_INPUT_REQUIRED",
        "rejected" => "TASK_STATE_REJECTED",
        "auth-required" => "TASK_STATE_AUTH_REQUIRED",
        _ => return None,
    })
}

/// An incoming role in v1.0 form (`user` → `ROLE_USER`, `agent` → `ROLE_AGENT`).
pub fn normalize_input_role(role: &str) -> String {
    match role {
        "user" => "ROLE_USER".into(),
        "agent" => "ROLE_AGENT".into(),
        r => r.into(),
    }
}

/// `_to_spec_format`: lowercase roles and states, `{"result": {"task": …}}` unwrapped.
pub fn to_spec_format(v: Value) -> Value {
    match v {
        Value::Object(m) => {
            let mut out = Map::new();
            for (k, v) in m {
                let nv = match (k.as_str(), v) {
                    ("role", Value::String(s)) => json!(role_v1_to_legacy(&s).map(String::from).unwrap_or(s)),
                    ("state", Value::String(s)) => json!(state_v1_to_legacy(&s).map(String::from).unwrap_or(s)),
                    ("result", Value::Object(r)) if r.len() == 1 && r.contains_key("task") => {
                        to_spec_format(r.into_iter().next().map(|(_, t)| t).unwrap_or(Value::Null))
                    }
                    (_, v) => to_spec_format(v),
                };
                out.insert(k, nv);
            }
            Value::Object(out)
        }
        Value::Array(a) => Value::Array(a.into_iter().map(to_spec_format).collect()),
        v => v,
    }
}

/// Whether an `Accept` header allows `media_type`.
pub fn accepts_media_type(accept: &str, media_type: &str) -> bool {
    let target = media_type.to_ascii_lowercase();
    for range in accept.split(',') {
        let value = range.trim().to_ascii_lowercase();
        if value.is_empty() {
            continue;
        }
        let candidate = value.split(';').next().unwrap_or("").trim();
        if candidate == "*/*" || candidate == target {
            return true;
        }
        if let Some(prefix) = candidate.strip_suffix("/*")
            && target.starts_with(&format!("{prefix}/"))
        {
            return true;
        }
    }
    false
}

/// A strict non-negative JSON integer (not a bool or float).
fn json_int(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) if n.is_i64() || n.is_u64() => n.as_i64().or(Some(i64::MAX)),
        _ => None,
    }
}

/// `_validate_history_length`: the parsed length, or the error message.
pub fn validate_history_length(v: Option<&Value>) -> Result<Option<i64>, String> {
    let Some(v) = v.filter(|v| !v.is_null()) else { return Ok(None) };
    match json_int(v) {
        Some(n) if (0..=MAX_HISTORY_LENGTH_REQUESTED).contains(&n) => Ok(Some(n)),
        Some(n) if n >= 0 => Err(format!("historyLength cannot exceed {MAX_HISTORY_LENGTH_REQUESTED}")),
        _ => Err("historyLength must be a non-negative integer".into()),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoryScope {
    Context,
    Task,
}

/// `historyScope` of the params, else the header, else `context`.
fn resolve_history_scope(options: &Map<String, Value>, header: Option<&str>) -> (HistoryScope, Option<String>) {
    let v = match options.get("historyScope").filter(|v| !v.is_null()) {
        Some(v) => v.clone(),
        None => json!(header.unwrap_or("context")),
    };
    match v.as_str() {
        Some("context") => (HistoryScope::Context, None),
        Some("task") => (HistoryScope::Task, None),
        _ => (HistoryScope::Context, Some("historyScope must be 'context' or 'task'".into())),
    }
}

/// Python truthiness of a JSON value.
fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(m)) => !m.is_empty(),
    }
}

fn py_str_repr(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// Python's `repr` of a JSON value (`str(dict)`).
pub fn py_repr(v: &Value) -> String {
    match v {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => py_str_repr(s),
        Value::Array(a) => format!("[{}]", a.iter().map(py_repr).collect::<Vec<_>>().join(", ")),
        Value::Object(m) => format!("{{{}}}", m.iter().map(|(k, v)| format!("{}: {}", py_str_repr(k), py_repr(v))).collect::<Vec<_>>().join(", ")),
    }
}

/// Python's `str` of a JSON value.
fn py_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        v => py_repr(v),
    }
}

fn is_a2ui_mime(v: Option<&Value>) -> bool {
    a2ui::is_a2ui_mime_type(v)
}

/// `A2UIContext`: whether the assistant enables A2UI, the request activates it, the message's
/// metadata and extensions, and the MIME type A2UI parts are labelled with.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct A2ui {
    pub enabled: bool,
    pub active: bool,
    pub metadata: Map<String, Value>,
    pub extensions: Vec<String>,
    /// Invalid payloads are dropped (history, tool results) instead of failing.
    pub drop_invalid: bool,
    pub mime_type: String,
}

impl A2ui {
    pub fn new(enabled: bool, active: bool) -> Self {
        A2ui { enabled, active, mime_type: A2UI_MIME_TYPE.into(), ..Default::default() }
    }

    pub fn negotiated(&self) -> bool {
        self.enabled && self.active
    }

    fn dropping(&self) -> Self {
        A2ui { drop_invalid: true, ..self.clone() }
    }

    /// `part_for`: an A2UI data part (`None`: not negotiated, or invalid and dropped).
    pub fn part_for(&self, data: &Value, metadata: &Map<String, Value>, direction: Direction) -> Result<Option<Value>, A2uiError> {
        if !self.negotiated() {
            return Ok(None);
        }
        if let Err(e) = a2ui::validate_payload(data, direction) {
            if !self.drop_invalid {
                return Err(e);
            }
            tracing::warn!(direction = direction.as_str(), "Dropping invalid A2UI payload");
            return Ok(None);
        }
        Ok(Some(json!({"kind": "data", "data": data, "metadata": a2ui::normalize_metadata(metadata, &self.mime_type)})))
    }

    /// `parts_per_message`: one part per A2UI message of the payload.
    pub fn parts_per_message(&self, data: &Value, metadata: &Map<String, Value>, direction: Direction) -> Result<Vec<Value>, A2uiError> {
        let Some(part) = self.part_for(data, metadata, direction)? else { return Ok(vec![]) };
        let messages = match &part["data"] {
            Value::Array(a) => a.clone(),
            d => vec![d.clone()],
        };
        Ok(messages
            .into_iter()
            .map(|m| {
                let mut p = part.clone();
                p["data"] = m;
                p
            })
            .collect())
    }
}

/// `_a2ui_enabled`: the assistant's boolean `metadata.a2a.a2ui`, else `A2A_A2UI_ENABLED`.
fn a2ui_enabled(a: &Assistant) -> bool {
    match a.metadata.get("a2a").and_then(Value::as_object).and_then(|m| m.get("a2ui")) {
        Some(Value::Bool(b)) => *b,
        _ => a2ui::enabled_by_default(),
    }
}

/// `_a2ui_context_for_run`: the A2UI context a run was started with.
fn a2ui_context_for_run(run: &Run) -> A2ui {
    let a2a = run_a2a(run);
    let mut c = A2ui::new(a2a.get("a2ui") == Some(&json!(true)), a2a.get("a2ui_active") == Some(&json!(true)));
    if is_a2ui_mime(a2a.get("a2ui_mime_type"))
        && let Some(m) = a2a.get("a2ui_mime_type").and_then(Value::as_str)
    {
        c.mime_type = m.into();
    }
    c
}

/// Why converting agent output failed: an invalid agent response (`-32006`) or an invalid A2UI
/// payload (an internal error).
#[derive(Debug, PartialEq)]
pub enum ConvErr {
    Agent(String),
    A2ui(A2uiError),
}

impl From<A2uiError> for ConvErr {
    fn from(e: A2uiError) -> Self {
        ConvErr::A2ui(e)
    }
}

fn conv_rpc_err(e: ConvErr) -> RpcErr {
    match e {
        ConvErr::Agent(m) => RpcErr::new(ERROR_CODE_INVALID_AGENT_RESPONSE, m),
        ConvErr::A2ui(e) => {
            tracing::error!(error = %e, "Agent emitted an invalid A2UI payload");
            RpcErr::internal()
        }
    }
}

fn uuid4() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn uuid7() -> String {
    uuid::Uuid::now_v7().to_string()
}

/// A MIME type's LangChain content-block type.
pub fn mime_to_block_type(mime: Option<&str>) -> &'static str {
    match mime.map(|m| m.split('/').next().unwrap_or("").trim().to_ascii_lowercase()).as_deref() {
        Some("image") => "image",
        Some("audio") => "audio",
        Some("video") => "video",
        _ => "file",
    }
}

/// An A2A FilePart as a LangChain multimodal block (a URI is passed on, never fetched).
pub fn file_part_to_block(part: &Map<String, Value>) -> Result<Value, String> {
    let Some(file) = part.get("file").and_then(Value::as_object) else {
        return Err("FilePart must contain a 'file' object with 'bytes' or 'uri'.".into());
    };
    let data = file.get("bytes").filter(|v| !v.is_null());
    let uri = file.get("uri").filter(|v| !v.is_null());
    let mut block = Map::new();
    let mime = file.get("mimeType").filter(|v| !v.is_null());
    block.insert("type".into(), json!(mime_to_block_type(mime.and_then(Value::as_str))));
    match (data, uri) {
        (None, None) => return Err("FilePart 'file' must contain either 'bytes' or 'uri'.".into()),
        (Some(_), Some(_)) => return Err("FilePart 'file' must contain only one of 'bytes' or 'uri'.".into()),
        (Some(d), None) => {
            block.insert("base64".into(), d.clone());
        }
        (None, Some(u)) => {
            block.insert("url".into(), u.clone());
        }
    }
    if let Some(m) = mime.filter(|m| truthy(Some(m))) {
        block.insert("mime_type".into(), m.clone());
    }
    if let Some(n) = file.get("name").filter(|n| truthy(Some(n))) {
        block.insert("extras".into(), json!({"filename": n}));
    }
    Ok(Value::Object(block))
}

/// Why message parts were rejected: an A2UI problem (`-32602`) or bad content (`-32005`).
#[derive(Debug, PartialEq)]
pub enum PartsError {
    A2ui(String),
    Invalid(String),
}

/// Where a message's parts go: its role, id, task stamps and A2A context.
pub struct PartsInput<'a> {
    pub role: &'a str,
    pub message_id: &'a Value,
    pub task_id: Option<&'a str>,
    pub task_start_id: Option<&'a str>,
    /// The A2UI context: the message's `metadata` and the requested extensions (stamped on the
    /// messages), whether A2UI is enabled and active, the MIME type of A2UI blocks.
    pub a2ui: &'a A2ui,
}

/// `_process_a2a_message_parts`: A2A parts as graph input (`messages` in LangChain form, data
/// parts as top-level keys).
pub fn process_message_parts(parts: &[Value], p: &PartsInput<'_>) -> Result<Map<String, Value>, PartsError> {
    let mut messages: Vec<Map<String, Value>> = Vec::new();
    let mut additional = Map::new();
    let mut blocks: Vec<Value> = Vec::new();
    a2ui::validate_client_metadata(&p.a2ui.metadata).map_err(|e| PartsError::A2ui(e.0))?;
    let is_a2ui_data = |part: &Map<String, Value>| part.contains_key("data") && is_a2ui_mime(part.get("metadata").and_then(|m| m.get("mimeType")));
    let has_blocks = parts.iter().filter_map(Value::as_object).any(|part| part.contains_key("file") || is_a2ui_data(part));
    let lg_role = if p.role == "ROLE_USER" { "human" } else { "assistant" };
    let message = |content: Value| {
        let mut m = Map::new();
        m.insert("role".into(), json!(lg_role));
        m.insert("content".into(), content);
        m.insert("id".into(), p.message_id.clone());
        m
    };
    for part in parts {
        let Some(part) = part.as_object() else {
            return Err(PartsError::Invalid(format!("Each message part must be an object. {PARTS_ONLY}")));
        };
        let present: Vec<&str> = ["text", "file", "data"].into_iter().filter(|k| part.contains_key(*k)).collect();
        if present.len() > 1 {
            let list = present.iter().map(|k| format!("'{k}'")).collect::<Vec<_>>().join(", ");
            return Err(PartsError::Invalid(format!("Each message part must contain exactly one of 'text', 'file', or 'data'. Got multiple: [{list}].")));
        }
        if let Some(text) = part.get("text") {
            if has_blocks {
                blocks.push(json!({"type": "text", "text": text}));
            } else {
                messages.push(message(text.clone()));
            }
        } else if part.contains_key("file") {
            blocks.push(file_part_to_block(part).map_err(PartsError::Invalid)?);
        } else if part.contains_key("data") {
            if is_a2ui_data(part) {
                if !p.a2ui.enabled {
                    return Err(PartsError::A2ui("A2UI is not enabled for this agent".into()));
                }
                if !p.a2ui.active {
                    return Err(PartsError::A2ui("The A2UI extension must be activated".into()));
                }
                let data = part.get("data").cloned().unwrap_or(Value::Null);
                a2ui::validate_payload(&data, Direction::Client).map_err(|e| PartsError::A2ui(e.0))?;
                let md = part.get("metadata").and_then(Value::as_object).cloned().unwrap_or_default();
                blocks.push(json!({"type": "data", "data": data, "metadata": a2ui::normalize_metadata(&md, &p.a2ui.mime_type)}));
                continue;
            }
            match part.get("data") {
                Some(Value::Object(d)) => additional.extend(d.clone()),
                _ => return Err(PartsError::Invalid("DataPart must contain a JSON object in the 'data' field".into())),
            }
        } else {
            return Err(PartsError::Invalid(format!("Unsupported part type. {PARTS_ONLY}")));
        }
    }
    if has_blocks {
        messages.push(message(Value::Array(blocks)));
    }
    if p.task_id.is_some_and(|t| !t.is_empty()) || p.task_start_id.is_some_and(|t| !t.is_empty()) || !p.a2ui.metadata.is_empty() || !p.a2ui.extensions.is_empty() {
        let mut a2a = Map::new();
        if let Some(t) = p.task_id.filter(|t| !t.is_empty()) {
            a2a.insert("task_id".into(), json!(t));
        }
        if let Some(t) = p.task_start_id.filter(|t| !t.is_empty()) {
            a2a.insert("task_start_id".into(), json!(t));
        }
        if !p.a2ui.metadata.is_empty() {
            a2a.insert("metadata".into(), Value::Object(p.a2ui.metadata.clone()));
        }
        if !p.a2ui.extensions.is_empty() {
            a2a.insert("extensions".into(), json!(p.a2ui.extensions));
        }
        for m in &mut messages {
            m.insert("additional_kwargs".into(), json!({ "a2a": a2a }));
        }
    }
    if messages.is_empty() && additional.is_empty() {
        return Err(PartsError::Invalid("Message must contain at least one valid text, data, or file part".into()));
    }
    let mut input = Map::new();
    if !messages.is_empty() {
        input.insert("messages".into(), Value::Array(messages.into_iter().map(Value::Object).collect()));
    }
    input.extend(additional);
    Ok(input)
}

fn normalize_label(v: Option<&Value>) -> String {
    v.and_then(Value::as_str).map(|s| s.to_lowercase().replace(['_', '-'], "")).unwrap_or_default()
}

/// The A2A role of a public LangChain message (`None`: system, tool and other internals).
pub fn role_for_message(m: &Map<String, Value>) -> Option<&'static str> {
    let typ = normalize_label(m.get("type"));
    let role = normalize_label(m.get("role"));
    let mut type_role = None;
    if !typ.is_empty() {
        match typ.as_str() {
            "human" | "humanmessage" | "humanmessagechunk" => type_role = Some("ROLE_USER"),
            "ai" | "aimessage" | "aimessagechunk" => type_role = Some("ROLE_AGENT"),
            "chat" | "chatmessage" | "chatmessagechunk" => {}
            _ => return None,
        }
    }
    let mut role_role = None;
    if !role.is_empty() {
        match role.as_str() {
            "human" | "user" => role_role = Some("ROLE_USER"),
            "agent" | "assistant" => role_role = Some("ROLE_AGENT"),
            _ => return None,
        }
    }
    if let (Some(a), Some(b)) = (type_role, role_role)
        && a != b
    {
        return None;
    }
    type_role.or(role_role)
}

/// A LangChain media block as an A2A FilePart (`Err`: an invalid agent response).
pub fn content_block_to_file_part(block: &Map<String, Value>) -> Result<Value, String> {
    let Some(source) = ["base64", "data", "url"].into_iter().find(|k| block.get(*k).is_some_and(|v| !v.is_null())) else {
        return Err("Media content blocks must contain 'base64', 'data', or 'url'.".into());
    };
    let value = &block[source];
    let mut file = Map::new();
    if source == "url" {
        match value.as_str().filter(|s| !s.is_empty()) {
            Some(u) => file.insert("uri".into(), json!(u)),
            None => return Err("Media content block 'url' must be a non-empty string.".into()),
        };
    } else {
        let Some(s) = value.as_str() else {
            return Err(format!("Media content block '{source}' must be base64-encoded text or bytes."));
        };
        use base64::Engine;
        let mut compact: String = s.chars().filter(|c| !c.is_whitespace()).map(|c| match c {
            '-' => '+',
            '_' => '/',
            c => c,
        }).collect();
        while !compact.len().is_multiple_of(4) {
            compact.push('=');
        }
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(compact.as_bytes())
            .map_err(|_| format!("Media content block '{source}' must contain valid base64 data."))?;
        file.insert("bytes".into(), json!(base64::engine::general_purpose::STANDARD.encode(decoded)));
    }
    match block.get("mime_type") {
        None | Some(Value::Null) => {}
        Some(Value::String(m)) => {
            if !m.is_empty() {
                file.insert("mimeType".into(), json!(m));
            }
        }
        Some(_) => return Err("Media content block 'mime_type' must be a string.".into()),
    }
    let filename = match block.get("filename").filter(|v| !v.is_null()) {
        Some(f) => Some(f),
        None => block.get("extras").and_then(Value::as_object).and_then(|e| e.get("filename")).filter(|v| !v.is_null()),
    };
    match filename {
        None => {}
        Some(Value::String(f)) => {
            if !f.is_empty() {
                file.insert("name".into(), json!(f));
            }
        }
        Some(_) => return Err("Media content block filename must be a string.".into()),
    }
    Ok(json!({"kind": "file", "file": file}))
}

/// `_content_to_a2a_parts`: message content as A2A parts: text runs joined, media as file
/// parts, A2UI `data` blocks as A2UI data parts when negotiated.
pub fn content_to_parts(content: &Value, a2ui: &A2ui, direction: Direction) -> Result<Vec<Value>, ConvErr> {
    match content {
        Value::String(s) => return Ok(vec![json!({"kind": "text", "text": s})]),
        Value::Null => return Ok(vec![]),
        Value::Array(_) => {}
        other => return Ok(vec![json!({"kind": "text", "text": py_str(other)})]),
    }
    let mut parts = Vec::new();
    let mut text = Vec::<String>::new();
    let flush = |parts: &mut Vec<Value>, text: &mut Vec<String>| {
        if !text.is_empty() {
            parts.push(json!({"kind": "text", "text": text.concat()}));
            text.clear();
        }
    };
    for block in content.as_array().into_iter().flatten() {
        match block {
            Value::String(s) => text.push(s.clone()),
            Value::Object(b) => match b.get("type").and_then(Value::as_str) {
                Some("text") => {
                    if let Some(t) = b.get("text").and_then(Value::as_str) {
                        text.push(t.into());
                    }
                }
                Some("data") => {
                    let md = b.get("metadata").and_then(Value::as_object).cloned().unwrap_or_default();
                    if !is_a2ui_mime(md.get("mimeType")) {
                        continue;
                    }
                    if let Some(part) = a2ui.part_for(b.get("data").unwrap_or(&Value::Null), &md, direction)? {
                        flush(&mut parts, &mut text);
                        parts.push(part);
                    }
                }
                Some("audio" | "file" | "image" | "video") => {
                    flush(&mut parts, &mut text);
                    parts.push(content_block_to_file_part(b).map_err(ConvErr::Agent)?);
                }
                _ => {}
            },
            _ => {}
        }
    }
    flush(&mut parts, &mut text);
    Ok(parts)
}

/// Whether converted parts carry public text, data or files.
pub fn parts_have_content(parts: &[Value]) -> bool {
    parts.iter().any(|p| match p.get("kind").and_then(Value::as_str) {
        Some("data" | "file") => true,
        Some("text") => truthy(p.get("text")),
        _ => false,
    })
}

/// Public message content as plain text.
pub fn content_to_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|b| match b {
                Value::String(s) => Some(s.clone()),
                Value::Object(o) if o.get("type").and_then(Value::as_str) == Some("text") => o.get("text").and_then(Value::as_str).map(String::from),
                _ => None,
            })
            .collect(),
        None | Some(Value::Null) => String::new(),
        Some(other) => py_str(other),
    }
}

/// The messages after the last user message.
fn current_turn(messages: &[Value]) -> &[Value] {
    for i in (0..messages.len()).rev() {
        if messages[i].as_object().and_then(role_for_message) == Some("ROLE_USER") {
            return &messages[i + 1..];
        }
    }
    messages
}

/// `_extract_a2a_response`: the parts of the agent's last public reply of the turn.
pub fn extract_response(result: &Map<String, Value>, turn: Option<&[Value]>, a2ui: &A2ui) -> Result<Vec<Value>, ConvErr> {
    let whole = || vec![json!({"kind": "text", "text": py_repr(&Value::Object(result.clone()))})];
    if result.contains_key("__error__") {
        return Ok(whole());
    }
    let Some(Value::Array(messages)) = result.get("messages") else { return Ok(whole()) };
    if messages.is_empty() {
        return Ok(whole());
    }
    let turn = turn.unwrap_or_else(|| current_turn(messages));
    let tool_ui: Vec<Value> = turn.iter().flat_map(|m| tool_result_a2ui_parts(m, a2ui)).collect();
    for m in turn.iter().rev() {
        if let Some(o) = m.as_object()
            && role_for_message(o) == Some("ROLE_AGENT")
            && let Some(c) = o.get("content")
        {
            let mut reply = content_to_parts(c, a2ui, Direction::Server)?;
            if parts_have_content(&reply) {
                reply.extend(tool_ui);
                return Ok(reply);
            }
        }
    }
    Ok(if tool_ui.is_empty() { vec![json!({"kind": "text", "text": ""})] } else { tool_ui })
}

fn interrupt_artifact(interrupts: &Value) -> Value {
    let parts: Vec<Value> = interrupts
        .as_array()
        .into_iter()
        .flatten()
        .map(|i| {
            let mut d = Map::new();
            d.insert("id".into(), i.get("id").cloned().unwrap_or(Value::Null));
            d.insert("value".into(), i.get("value").cloned().unwrap_or(Value::Null));
            if let Some(s) = i.get("response_schema").filter(|s| !s.is_null()) {
                d.insert("response_schema".into(), s.clone());
            }
            json!({"kind": "data", "data": d})
        })
        .collect();
    json!({"artifactId": uuid4(), "name": "Interrupt", "description": "Agent requires input to continue", "parts": parts})
}

fn response_artifact(parts: Vec<Value>, assistant_id: &str) -> Value {
    json!({"artifactId": uuid4(), "name": "Assistant Response", "description": format!("Response from assistant {assistant_id}"), "parts": parts})
}

fn response_artifact_update(task_id: &str, context_id: &str, parts: Vec<Value>, assistant_id: &str) -> Value {
    json!({
        "taskId": task_id, "contextId": context_id, "kind": "artifact-update",
        "artifact": response_artifact(parts, assistant_id), "append": false, "lastChunk": true,
    })
}

fn tool_call_id(m: &Map<String, Value>) -> Option<&str> {
    m.get("tool_call_id").and_then(Value::as_str).filter(|s| !s.is_empty())
}

/// `A2A_ALLOWED_TOOL_CALL_RESULTS`: the tool names whose results are published (unset: all).
fn allowed_tool_results() -> Option<HashSet<String>> {
    let v = std::env::var("A2A_ALLOWED_TOOL_CALL_RESULTS").ok()?;
    Some(v.split(',').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect())
}

/// A correlated tool result as structured data.
pub fn tool_result_data(m: &Map<String, Value>) -> Option<Value> {
    let id = tool_call_id(m)?;
    if let Some(allowed) = allowed_tool_results()
        && !m.get("name").and_then(Value::as_str).is_some_and(|n| allowed.contains(n))
    {
        return None;
    }
    let mut out = Map::new();
    out.insert("toolCallId".into(), json!(id));
    if let Some(c) = m.get("content").filter(|c| !c.is_null() && c.as_str() != Some("")) {
        out.insert("content".into(), c.clone());
    }
    for k in ["name", "status"] {
        if let Some(v) = m.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()) {
            out.insert(k.into(), json!(v));
        }
    }
    Some(Value::Object(out))
}

fn tool_results_part(results: Vec<Value>) -> Value {
    json!({"kind": "data", "data": {"tool_results": results}})
}

/// `_tool_result_a2ui_parts`: the JSON result of a tool named in `A2A_A2UI_TOOL_CALL_RESULTS`
/// as A2UI parts (one per message; invalid or non-JSON results are dropped).
pub fn tool_result_a2ui_parts(message: &Value, a2ui: &A2ui) -> Vec<Value> {
    let Some(m) = message.as_object() else { return vec![] };
    if !a2ui.negotiated()
        || !m.get("name").and_then(Value::as_str).is_some_and(|n| a2ui::tool_call_results().contains(n))
        || m.get("status").and_then(Value::as_str) == Some("error")
        || tool_call_id(m).is_none()
    {
        return vec![];
    }
    let content = m.get("content").cloned().unwrap_or(Value::Null);
    let data = match &content {
        Value::String(s) => match serde_json::from_str::<Value>(s) {
            Ok(v) => v,
            Err(_) => {
                tracing::warn!(tool = ?m.get("name"), "Dropping non-JSON A2UI tool result");
                return vec![];
            }
        },
        v => v.clone(),
    };
    let mut md = Map::new();
    md.insert("mimeType".into(), json!(a2ui.mime_type));
    a2ui.dropping().parts_per_message(&data, &md, Direction::Server).unwrap_or_default()
}

/// Streamed LangChain messages as one A2A agent message.
fn stream_items_to_message(items: &[Value], task_id: &str, context_id: &str) -> Value {
    let mut text = Vec::new();
    let mut tools = Vec::new();
    for it in items {
        let Some(o) = it.as_object() else { continue };
        if role_for_message(o).is_none() {
            if let Some(t) = tool_result_data(o) {
                tools.push(t);
            }
            continue;
        }
        let t = content_to_text(o.get("content"));
        if !t.is_empty() {
            text.push(t);
        }
    }
    let mut parts = Vec::new();
    if !text.is_empty() {
        parts.push(json!({"kind": "text", "text": text.concat()}));
    }
    if !tools.is_empty() {
        parts.push(tool_results_part(tools));
    }
    if parts.is_empty() {
        parts.push(json!({"kind": "text", "text": ""}));
    }
    json!({"kind": "message", "role": "ROLE_AGENT", "parts": parts, "messageId": uuid4(), "taskId": task_id, "contextId": context_id})
}

/// `_convert_messages_to_a2a_format`: thread messages as the task's history.
pub fn convert_messages(
    messages: &[Value],
    task_id: &str,
    context_id: &str,
    history_length: Option<i64>,
    scope: HistoryScope,
    by_start: Option<&HashMap<String, String>>,
    a2ui: &A2ui,
) -> Result<Vec<Value>, ConvErr> {
    let history_a2ui = a2ui.dropping();
    let mut current: Option<String> = if scope == HistoryScope::Task { None } else { Some(task_id.to_string()) };
    let known: Option<HashSet<String>> = by_start.map(|m| m.values().cloned().collect());
    let mut out = Vec::new();
    for msg in messages {
        let Some(m) = msg.as_object() else { continue };
        let stored = m.get("additional_kwargs").and_then(|k| k.get("a2a")).and_then(Value::as_object);
        let stored_task = stored.and_then(|s| s.get("task_id")).and_then(Value::as_str).filter(|s| !s.is_empty());
        let stored_start = stored.and_then(|s| s.get("task_start_id")).and_then(Value::as_str).filter(|s| !s.is_empty());
        if let Some(t) = stored_task {
            current = (known.is_none() || t == task_id || known.as_ref().is_some_and(|k| k.contains(t))).then(|| t.to_string());
        } else if let Some(s) = stored_start {
            if let Some(map) = by_start {
                current = map.get(s).cloned();
            } else if scope == HistoryScope::Task {
                current = None;
            }
        }
        let Some(cur) = &current else { continue };
        let (role, parts) = match role_for_message(m) {
            None => {
                let mut parts = Vec::new();
                if let Some(t) = tool_result_data(m) {
                    parts.push(tool_results_part(vec![t]));
                }
                parts.extend(tool_result_a2ui_parts(msg, &history_a2ui));
                if parts.is_empty() {
                    continue;
                }
                ("ROLE_AGENT", parts)
            }
            Some(role) => {
                let direction = if role == "ROLE_USER" { Direction::Client } else { Direction::Server };
                let mut parts = content_to_parts(m.get("content").unwrap_or(&json!("")), &history_a2ui, direction)?;
                if role == "ROLE_AGENT" && !parts_have_content(&parts) {
                    continue;
                }
                if parts.is_empty() {
                    parts.push(json!({"kind": "text", "text": ""}));
                }
                (role, parts)
            }
        };
        let id = m.get("id").filter(|v| truthy(Some(v))).cloned().unwrap_or_else(|| json!(uuid7()));
        out.push(json!({"kind": "message", "role": role, "parts": parts, "messageId": id, "taskId": cur, "contextId": context_id}));
    }
    if scope == HistoryScope::Task {
        out.retain(|m| m["taskId"].as_str() == Some(task_id));
    }
    Ok(match history_length {
        None => out,
        Some(0) => vec![],
        Some(n) => {
            let n = n as usize;
            let skip = out.len().saturating_sub(n);
            out.split_off(skip)
        }
    })
}

/// A run's messages and where the ones it added start (`None`: unknown).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RunMessages {
    pub messages: Vec<Value>,
    pub added_from: Option<usize>,
}

impl RunMessages {
    /// `messages` compared with the thread's messages before the run.
    pub fn between(before: &[Value], messages: Vec<Value>) -> Self {
        if messages.len() >= before.len() && messages[..before.len()] == *before {
            return RunMessages { added_from: Some(before.len()), messages };
        }
        let ids: Vec<Option<&Value>> = before.iter().map(|m| m.as_object().and_then(|o| o.get("id")).filter(|v| !v.is_null())).collect();
        let unique: HashSet<String> = ids.iter().flatten().map(|v| v.to_string()).collect();
        if ids.iter().any(Option::is_none) || unique.len() != before.len() {
            return RunMessages { messages, added_from: None };
        }
        let last = messages
            .iter()
            .enumerate()
            .filter(|(_, m)| m.as_object().and_then(|o| o.get("id")).is_some_and(|id| unique.contains(&id.to_string())))
            .map(|(i, _)| i as i64)
            .max()
            .unwrap_or(-1);
        RunMessages { messages, added_from: Some((last + 1) as usize) }
    }

    pub fn added(&self) -> Option<&[Value]> {
        self.added_from.map(|i| &self.messages[i.min(self.messages.len())..])
    }

    /// The messages with the first added one stamped with `task_id` (unless already stamped).
    pub fn stamped(&self, task_id: &str) -> Vec<Value> {
        let Some(i) = self.added_from.filter(|i| *i < self.messages.len()) else { return self.messages.clone() };
        let Some(m) = self.messages[i].as_object() else { return self.messages.clone() };
        let mut kwargs = m.get("additional_kwargs").and_then(Value::as_object).cloned().unwrap_or_default();
        let mut a2a = kwargs.get("a2a").and_then(Value::as_object).cloned().unwrap_or_default();
        if truthy(a2a.get("task_id")) || truthy(a2a.get("task_start_id")) {
            return self.messages.clone();
        }
        a2a.insert("task_id".into(), json!(task_id));
        kwargs.insert("a2a".into(), Value::Object(a2a));
        let mut m = m.clone();
        m.insert("additional_kwargs".into(), Value::Object(kwargs));
        let mut out = self.messages.clone();
        out[i] = Value::Object(m);
        out
    }
}

/// The A2A metadata stored on a run (`metadata.a2a`).
fn run_a2a(run: &Run) -> Map<String, Value> {
    run.metadata.get("a2a").and_then(Value::as_object).cloned().unwrap_or_default()
}

fn task_id_for_run(context_id: &str, run: &Run) -> String {
    match run_a2a(run).get("task_id").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        Some(t) => t.to_string(),
        None => make_task_id(context_id, &run.run_id),
    }
}

fn task_ids_by_start_id(runs: &[Run], context_id: &str, assistant_id: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for r in runs.iter().filter(|r| r.assistant_id == assistant_id) {
        if let Some(s) = run_a2a(r).get("task_start_id").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            out.insert(s.to_string(), task_id_for_run(context_id, r));
        }
    }
    out
}

fn run_sort_key(r: &Run) -> (String, String) {
    (r.created_at.clone(), r.run_id.clone())
}

fn latest_run_id(runs: &[Run]) -> Option<String> {
    runs.iter().max_by_key(|r| run_sort_key(r)).map(|r| r.run_id.clone())
}

/// The assistant's runs, newest first.
fn runs_for_assistant<'a>(runs: &'a [Run], assistant_id: &str) -> Vec<&'a Run> {
    let mut out: Vec<&Run> = runs.iter().filter(|r| r.assistant_id == assistant_id).collect();
    out.sort_by_key(|r| std::cmp::Reverse(run_sort_key(r)));
    out
}

fn run_timestamp(r: &Run) -> String {
    if !r.updated_at.is_empty() {
        r.updated_at.clone()
    } else if !r.created_at.is_empty() {
        r.created_at.clone()
    } else {
        now()
    }
}

/// `_create_task_response`: the task for a run's result (`{"task": …}`).
#[allow(clippy::too_many_arguments)]
fn create_task_response(
    task_id: &str,
    context_id: &str,
    result: &Map<String, Value>,
    assistant_id: &str,
    history_length: Option<i64>,
    scope: HistoryScope,
    by_start: Option<&HashMap<String, String>>,
    turn: Option<&[Value]>,
    a2ui: &A2ui,
) -> Result<Value, ConvErr> {
    let messages: Vec<Value> = match result.get("messages") {
        Some(Value::Array(a)) => a.clone(),
        _ => vec![],
    };
    let history = convert_messages(&messages, task_id, context_id, history_length, scope, by_start, a2ui)?;
    let mut task = Map::new();
    task.insert("kind".into(), json!("task"));
    task.insert("id".into(), json!(task_id));
    task.insert("contextId".into(), json!(context_id));
    if history_length != Some(0) {
        task.insert("history".into(), Value::Array(history));
    }
    if let Some(err) = result.get("__error__") {
        let e = err.get("error").map(py_str).unwrap_or_default();
        task.insert(
            "status".into(),
            json!({
                "state": "TASK_STATE_FAILED",
                "message": {
                    "kind": "message", "role": "ROLE_AGENT",
                    "parts": [{"kind": "text", "text": format!("Error executing assistant: {e}")}],
                    "messageId": uuid4(), "taskId": task_id, "contextId": context_id,
                },
            }),
        );
    } else if let Some(ints) = result.get("__interrupt__") {
        task.insert("status".into(), json!({"state": "TASK_STATE_INPUT_REQUIRED", "timestamp": now()}));
        task.insert("artifacts".into(), json!([interrupt_artifact(ints)]));
    } else {
        task.insert("status".into(), json!({"state": "TASK_STATE_COMPLETED", "timestamp": now()}));
        task.insert("artifacts".into(), json!([response_artifact(extract_response(result, turn, a2ui)?, assistant_id)]));
    }
    Ok(json!({ "task": task }))
}

// ---------------------------------------------------------------------------- server access

/// The thread if the caller may read it.
async fn visible_thread(r: &Req, id: &str) -> Result<Option<Thread>, RpcErr> {
    if uuid::Uuid::parse_str(id).is_err() {
        return Ok(None);
    }
    let (filter, _) = r.app.authorize(&r.who, "threads", "read", json!({"thread_id": id})).await.map_err(|_| RpcErr::internal())?;
    Ok(r.app.meta.thread_get(id).await?.filter(|t| crate::auth::passes(&t.metadata, filter.as_ref())))
}

/// The assistant if the caller may read it (`Err`: the reference's `ValueError` message).
async fn get_assistant(r: &Req, id: &str) -> Result<Assistant, String> {
    let (filter, _) = r
        .app
        .authorize(&r.who, "assistants", "read", json!({"assistant_id": id}))
        .await
        .map_err(|e| format!("Failed to get assistant '{id}': {}", e.detail))?;
    r.app
        .meta
        .assistant_get(id)
        .await
        .map_err(|e| format!("Failed to get assistant '{id}': {}", crate::error::ApiError::from(e).detail))?
        .filter(|a| crate::auth::passes(&a.metadata, filter.as_ref()))
        .ok_or_else(|| format!("Assistant '{id}' not found"))
}

/// The input schema of the assistant's graph.
fn assistant_input_schema(r: &Req, a: &Assistant) -> Result<Value, String> {
    let g = r.app.graphs.get(&a.graph_id).ok_or_else(|| format!("Failed to get schemas for assistant '{}': graph '{}' not found", a.assistant_id, a.graph_id))?;
    Ok(crate::api::assistants::input_schema(&g.graph, &a.graph_id))
}

/// Text or file parts need a graph that takes `messages`.
fn validate_supports_messages(r: &Req, a: &Assistant, parts: &[Value]) -> Result<(), String> {
    let needs = parts
        .iter()
        .filter_map(Value::as_object)
        .any(|p| p.contains_key("text") || p.contains_key("file") || (p.contains_key("data") && is_a2ui_mime(p.get("metadata").and_then(|m| m.get("mimeType")))));
    let schema = assistant_input_schema(r, a)?;
    if !needs {
        return Ok(());
    }
    let props = schema.get("properties").and_then(Value::as_object).cloned().unwrap_or_default();
    if !props.contains_key("messages") {
        let keys = props.keys().map(|k| py_str_repr(k)).collect::<Vec<_>>().join(", ");
        return Err(format!(
            "Assistant '{}' (graph '{}') does not support A2A conversational messages. Graph input schema must include a 'messages' field to accept text or file parts. Available input fields: [{keys}]",
            a.assistant_id, a.graph_id
        ));
    }
    Ok(())
}

/// The latest values of the thread among checkpoints whose metadata contains each filter.
async fn latest_states(r: &Req, thread_id: &str, filters: &[Value]) -> DbResult<Vec<Option<quantum_agent::types::StateSnapshot>>> {
    let mut out: Vec<Option<quantum_agent::types::StateSnapshot>> = vec![None; filters.len()];
    let Some(t) = r.app.meta.thread_get(thread_id).await? else { return Ok(out) };
    let Some(gid) = t.metadata.get("graph_id").and_then(Value::as_str) else { return Ok(out) };
    let Some(g) = r.app.graphs.get(gid).map(|g| g.graph.clone()) else { return Ok(out) };
    for s in quantum_agent::pregel::get_state_history(&g, &r.app.saver, thread_id, None, None, None).await? {
        let md = s.metadata.clone().unwrap_or(Value::Null);
        for (i, f) in filters.iter().enumerate() {
            if out[i].is_none() && contains(&md, f) {
                out[i] = Some(s.clone());
            }
        }
        if out.iter().all(Option::is_some) {
            break;
        }
    }
    Ok(out)
}

fn state_values(s: &quantum_agent::types::StateSnapshot) -> Map<String, Value> {
    match crate::jsonfmt::lc(quantum_agent::stream::state_json(&s.values)) {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

fn state_messages(s: &quantum_agent::types::StateSnapshot) -> Vec<Value> {
    match state_values(s).get("messages") {
        Some(Value::Array(a)) => a.clone(),
        _ => vec![],
    }
}

/// `_load_run_messages`: the run's latest messages against those of its input checkpoint.
async fn load_run_messages(r: &Req, context_id: &str, run_id: &str) -> DbResult<RunMessages> {
    let states = latest_states(r, context_id, &[json!({"run_id": run_id}), json!({"run_id": run_id, "source": "input"})]).await?;
    Ok(match (&states[0], &states[1]) {
        (None, _) => RunMessages::default(),
        (Some(s), None) => RunMessages { messages: state_messages(s), added_from: None },
        (Some(s), Some(b)) => RunMessages::between(&state_messages(b), state_messages(s)),
    })
}

/// A resolved task: its context, latest run and state.
struct A2ATask {
    task_id: String,
    context_id: String,
    run: Run,
    state: &'static str,
    status_timestamp: String,
    by_start: HashMap<String, String>,
}

/// `_resolve_task`: the task `task_id` of the assistant, if the caller can see it.
async fn resolve_task(r: &Req, task_id: &str, context_id: Option<&str>, assistant_id: &str) -> Result<Option<A2ATask>, RpcErr> {
    let (parsed, anchor_id) = parse_task_id(task_id);
    let context_id = context_id.filter(|c| !c.is_empty());
    if !parsed.is_empty() && context_id.is_some_and(|c| c != parsed) {
        return Ok(None);
    }
    let resolved = context_id.map(String::from).unwrap_or(parsed);
    if resolved.is_empty() || uuid::Uuid::parse_str(&anchor_id).is_err() {
        return Ok(None);
    }
    let Some(thread) = visible_thread(r, &resolved).await? else { return Ok(None) };
    let Some(anchor) = r.app.meta.run_get(&anchor_id).await?.filter(|run| run.thread_id == resolved) else { return Ok(None) };
    if anchor.assistant_id != assistant_id {
        return Ok(None);
    }
    if run_a2a(&anchor).get("task_id").and_then(Value::as_str).is_some_and(|t| !t.is_empty() && t != task_id) {
        return Ok(None);
    }
    let runs = r.app.meta.run_list(&resolved).await?;
    let context_latest = latest_run_id(&runs);
    let mut latest = anchor;
    let mut is_latest = false;
    if let Some(run) = runs_for_assistant(&runs, assistant_id)
        .into_iter()
        .find(|run| run.run_id == anchor_id || run_a2a(run).get("task_id").and_then(Value::as_str) == Some(task_id))
    {
        latest = run.clone();
        is_latest = context_latest.as_deref() == Some(run.run_id.as_str());
    }
    let state = task_state_for_run(latest.status.as_str(), is_latest.then(|| thread.status.as_str()));
    Ok(Some(A2ATask {
        task_id: task_id.to_string(),
        status_timestamp: run_timestamp(&latest),
        by_start: task_ids_by_start_id(&runs, &resolved, assistant_id),
        context_id: resolved,
        run: latest,
        state,
    }))
}

/// Whether the thread waits on an interrupt (checked a few times: it settles after the run).
async fn is_thread_interrupted(r: &Req, context_id: &str) -> bool {
    for attempt in 0..3 {
        match visible_thread(r, context_id).await {
            Ok(Some(t)) if t.status.as_str() == "interrupted" => return true,
            Ok(Some(_)) => {}
            _ => return false,
        }
        if attempt < 2 {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }
    false
}

/// `_extract_resume_from_parts`: the `resume` value of the data parts.
fn resume_from_parts(parts: &[Value]) -> Result<Option<Value>, RpcErr> {
    let values: Vec<Value> = parts.iter().filter_map(|p| p.get("data")).filter_map(Value::as_object).filter_map(|d| d.get("resume").cloned()).collect();
    match values.len() {
        0 => Ok(None),
        1 => Ok(values.into_iter().next()),
        _ => Err(RpcErr::params("Only one resume value is allowed in data parts")),
    }
}

fn text_from_parts(parts: &[Value]) -> Option<String> {
    let texts: Vec<&str> = parts.iter().filter_map(|p| p.get("text")).filter_map(Value::as_str).collect();
    (!texts.is_empty()).then(|| texts.join("\n"))
}

/// `_maybe_promote_resume_to_command`: answer an interrupted task with the message.
async fn promote_resume(r: &Req, parts: &[Value], context_id: Option<&str>, task_id: Option<&str>, mut input: Map<String, Value>) -> Result<(Option<Value>, Map<String, Value>), RpcErr> {
    let from_data = resume_from_parts(parts)?;
    let (value, source) = match from_data {
        Some(v) => (v, "data"),
        None => match text_from_parts(parts) {
            Some(t) => (json!(t), "text"),
            None => return Ok((None, input)),
        },
    };
    let context_id = context_id.filter(|c| !c.is_empty());
    let task_id = task_id.filter(|t| !t.is_empty());
    if source == "data" {
        let (Some(c), Some(_)) = (context_id, task_id) else {
            return Err(RpcErr::params("contextId and taskId are required when resuming a task"));
        };
        if !is_thread_interrupted(r, c).await {
            return Err(RpcErr::params("Task is not awaiting input"));
        }
        input.remove("resume");
        return Ok((Some(json!({ "resume": value })), input));
    }
    let (Some(c), Some(_)) = (context_id, task_id) else { return Ok((None, input)) };
    if !is_thread_interrupted(r, c).await {
        return Ok((None, input));
    }
    input.remove("messages");
    Ok((Some(json!({ "resume": value })), input))
}

/// `_map_runs_create_error_to_rpc`.
fn map_create_error(e: &crate::error::ApiError, assistant_id: &str, thread_id: &str) -> RpcErr {
    match e.status.as_u16() {
        404 => RpcErr {
            code: ERROR_CODE_INVALID_PARAMS,
            message: format!("Thread '{thread_id}' not found. Please create the thread first before sending messages to it."),
            data: Some(json!({"thread_id": thread_id, "error_type": "thread_not_found"})),
        },
        400 => RpcErr::params(format!("Invalid request: {}", e.detail)),
        403 => RpcErr::params("Access denied to assistant or thread"),
        s if s >= 500 => {
            let _ = assistant_id;
            RpcErr::internal()
        }
        _ => RpcErr::params(format!("Failed to create run: {}", e.detail)),
    }
}

/// `_a2ui_message_context`: the A2UI context of a message: its `metadata`, the requested
/// extensions and the A2UI MIME type of its first A2UI part (else `default_mime_type`).
fn message_context(message: &Map<String, Value>, headers: &HeaderMap, assistant: &Assistant, default_mime_type: &str) -> Result<A2ui, RpcErr> {
    let metadata = match message.get("metadata") {
        None => Map::new(),
        Some(v) if !truthy(Some(v)) => Map::new(),
        Some(Value::Object(m)) => m.clone(),
        Some(_) => return Err(RpcErr::params("Invalid A2A message metadata")),
    };
    let mut extensions: Vec<String> = Vec::new();
    for h in [A2A_EXTENSIONS_HEADER, A2UI_EXTENSIONS_HEADER] {
        for v in headers.get_all(h) {
            for e in v.to_str().unwrap_or_default().split(',') {
                let e = e.trim();
                if !e.is_empty() && !extensions.iter().any(|x| x == e) {
                    extensions.push(e.to_string());
                }
            }
        }
    }
    let mut mime_type = default_mime_type.to_string();
    if let Some(Value::Array(parts)) = message.get("parts") {
        for part in parts {
            let mime = part.get("metadata").and_then(Value::as_object).and_then(|m| m.get("mimeType"));
            if is_a2ui_mime(mime) {
                mime_type = mime.and_then(Value::as_str).unwrap_or(A2UI_MIME_TYPE).to_string();
                break;
            }
        }
    }
    let active = extensions.iter().any(|e| e == A2UI_EXTENSION_URI);
    Ok(A2ui { enabled: a2ui_enabled(assistant), active, metadata, extensions, drop_invalid: false, mime_type })
}

/// `_a2a_run_metadata`: the run's `metadata` (`a2a`: the assistant's A2A settings when A2UI is
/// enabled, the task stamps and the A2UI negotiation).
fn a2a_run_metadata(assistant: &Assistant, a2ui: &A2ui, task_id: Option<&str>, task_start_id: Option<&str>) -> Value {
    let mut a2a = Map::new();
    if a2ui.enabled
        && let Some(Value::Object(m)) = assistant.metadata.get("a2a")
    {
        for (k, v) in m {
            if k != "task_id" && k != "task_start_id" {
                a2a.insert(k.clone(), v.clone());
            }
        }
    }
    if let Some(t) = task_id.filter(|t| !t.is_empty()) {
        a2a.insert("task_id".into(), json!(t));
    }
    if let Some(t) = task_start_id.filter(|t| !t.is_empty()) {
        a2a.insert("task_start_id".into(), json!(t));
    }
    if a2ui.enabled {
        a2a.insert("a2ui".into(), json!(true));
        a2a.insert("a2ui_active".into(), json!(a2ui.active));
    }
    if a2ui.negotiated() {
        a2a.insert("a2ui_mime_type".into(), json!(a2ui.mime_type));
    }
    json!({ "a2a": a2a })
}

/// What a new message to an assistant starts or continues (shared by send and stream).
struct Prepared {
    assistant: Assistant,
    context_id: String,
    task_id: Option<String>,
    task_start_id: Option<String>,
    by_start: HashMap<String, String>,
    input: Map<String, Value>,
    command: Option<Value>,
    existing_task: bool,
    a2ui: A2ui,
}

/// Validate the message, resolve its task and build the run's input (send and stream).
async fn prepare_message(r: &Req, params: &Map<String, Value>, assistant_id: &str, parts_must_be_list: bool) -> Result<Prepared, RpcErr> {
    let message = match params.get("message") {
        Some(Value::Object(m)) if !m.is_empty() => m,
        _ => return Err(RpcErr::params("Missing 'message' in params")),
    };
    let message_id = message.get("messageId").filter(|v| truthy(Some(v))).ok_or_else(|| RpcErr::params("Missing required 'messageId' in message"))?;
    let role = message.get("role").filter(|v| truthy(Some(v))).ok_or_else(|| RpcErr::params("Missing required 'role' in message"))?;
    let parts_v = message.get("parts").cloned().unwrap_or(json!([]));
    let parts: Vec<Value> = match &parts_v {
        Value::Array(a) => a.clone(),
        _ if parts_must_be_list => return Err(RpcErr::params("Invalid params: 'parts' must be an array")),
        v if !truthy(Some(v)) => vec![],
        Value::String(s) => s.chars().map(|c| json!(c.to_string())).collect(),
        Value::Object(m) => m.keys().map(|k| json!(k)).collect(),
        _ => return Err(RpcErr::internal()),
    };
    if parts.is_empty() {
        return Err(RpcErr::params("Message must contain at least one part"));
    }
    let assistant = get_assistant(r, assistant_id).await.map_err(RpcErr::params)?;
    validate_supports_messages(r, &assistant, &parts).map_err(RpcErr::params)?;
    let requested_context = message.get("contextId").filter(|v| !v.is_null());
    let existing_task = message.get("taskId").filter(|v| !v.is_null());
    if requested_context.is_some_and(|c| !c.is_string()) {
        return Err(RpcErr::params("contextId must be a string"));
    }
    if existing_task.is_some_and(|t| !t.is_string()) {
        return Err(RpcErr::params("taskId must be a string"));
    }
    let requested_context = requested_context.and_then(Value::as_str);
    let existing_task = existing_task.and_then(Value::as_str);
    let (context_id, task_id, task_start_id, by_start, mime_type) = match existing_task {
        None => (requested_context.filter(|c| !c.is_empty()).map(String::from).unwrap_or_else(uuid4), None, Some(uuid7()), HashMap::new(), A2UI_MIME_TYPE.to_string()),
        Some(t) => {
            let Some(task) = resolve_task(r, t, requested_context, assistant_id).await? else {
                return Err(RpcErr::new(ERROR_CODE_TASK_NOT_FOUND, format!("Task not found: {t}")));
            };
            if TERMINAL_STATES.contains(&task.state) {
                return Err(RpcErr::new(ERROR_CODE_UNSUPPORTED_OPERATION, "A terminal task cannot accept another message"));
            }
            let mime = a2ui_context_for_run(&task.run).mime_type;
            (task.context_id, Some(task.task_id), None, task.by_start, mime)
        }
    };
    let a2ui = message_context(message, &r.headers, &assistant, &mime_type)?;
    let role = normalize_input_role(&py_str(role));
    let input = process_message_parts(
        &parts,
        &PartsInput {
            role: &role,
            message_id,
            task_id: task_id.as_deref(),
            task_start_id: task_start_id.as_deref(),
            a2ui: &a2ui,
        },
    )
    .map_err(|e| match e {
        PartsError::A2ui(m) => RpcErr::params(m),
        PartsError::Invalid(m) => RpcErr::new(ERROR_CODE_CONTENT_TYPE_NOT_SUPPORTED, m),
    })?;
    // `command` (LangGraph extension for resuming interrupts)
    let mut command = message.get("command").filter(|c| !c.is_null()).cloned();
    if let Some(c) = &command {
        let Some(c) = c.as_object() else { return Err(RpcErr::internal()) };
        if truthy(c.get("resume")) {
            if !requested_context.is_some_and(|c| !c.is_empty()) {
                return Err(RpcErr::params("contextId is required when resuming a task with command.resume"));
            }
            if existing_task.is_none() {
                return Err(RpcErr::params("taskId is required when resuming a task"));
            }
        }
    }
    let mut input = input;
    if command.is_none() {
        let ctx = if existing_task.is_some() { Some(context_id.as_str()) } else { requested_context };
        let (c, i) = promote_resume(r, &parts, ctx, existing_task, input).await?;
        command = c;
        input = i;
    }
    if existing_task.is_some() && command.is_none() {
        tracing::warn!(task_id = ?existing_task, "User requested to resume a task without specifying a Command.");
    }
    Ok(Prepared { assistant, context_id, task_id, task_start_id, by_start, input, command, existing_task: existing_task.is_some(), a2ui })
}

/// The run request of a prepared message.
fn run_request(r: &Req, p: &Prepared, params: &Map<String, Value>, stream: bool) -> RunRequest {
    let mut body = Map::new();
    body.insert("assistant_id".into(), json!(p.assistant.assistant_id));
    body.insert("input".into(), Value::Object(p.input.clone()));
    if let Some(c) = &p.command {
        body.insert("command".into(), c.clone());
    }
    if let Some(c) = params.get("context").filter(|c| !c.is_null()) {
        body.insert("context".into(), c.clone());
    }
    body.insert("metadata".into(), a2a_run_metadata(&p.assistant, &p.a2ui, p.task_id.as_deref(), p.task_start_id.as_deref()));
    body.insert("if_not_exists".into(), json!("create"));
    if stream {
        body.insert("stream_mode".into(), json!(["messages", "values"]));
    }
    RunRequest::from(body, r.who.clone(), r.app.http_cfg.configurable_headers(&r.headers))
}

// ---------------------------------------------------------------------------- methods

async fn message_send(r: &Req, params: &Map<String, Value>, assistant_id: &str) -> RpcResult {
    let configuration = match params.get("configuration") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(m)) => m.clone(),
        Some(_) => return Err(RpcErr::params("Invalid params: 'configuration' must be an object")),
    };
    for f in ["returnImmediately", "blocking"] {
        if configuration.get(f).is_some_and(|v| !v.is_null() && !v.is_boolean()) {
            return Err(RpcErr::params(format!("Invalid params: '{f}' must be a boolean")));
        }
    }
    let return_immediately = match configuration.get("returnImmediately").and_then(Value::as_bool) {
        Some(b) => b,
        None => configuration.get("blocking") == Some(&json!(false)),
    };
    let history_length = validate_history_length(configuration.get("historyLength")).map_err(RpcErr::params)?;
    let (scope, scope_err) = resolve_history_scope(&configuration, r.header(HISTORY_SCOPE_HEADER));
    if let Some(e) = scope_err {
        return Err(RpcErr::params(e));
    }
    let p = prepare_message(r, params, assistant_id, true).await?;
    let created = create_run(&r.app, Some(&p.context_id), run_request(r, &p, params, false)).await.map_err(|e| map_create_error(&e, assistant_id, &p.context_id))?;
    let context_id = created.run.thread_id.clone();
    let task_id = p.task_id.clone().unwrap_or_else(|| make_task_id(&context_id, &created.run.run_id));
    let mut by_start = p.by_start.clone();
    if return_immediately {
        let mut task = Map::new();
        task.insert("kind".into(), json!("task"));
        task.insert("id".into(), json!(task_id));
        task.insert("contextId".into(), json!(context_id));
        task.insert("status".into(), json!({"state": task_state_for_run(created.run.status.as_str(), None), "timestamp": run_timestamp(&created.run)}));
        if history_length.is_some_and(|n| n != 0) {
            let mut rm = load_run_messages(r, &context_id, &created.run.run_id).await?;
            if rm.messages.is_empty() {
                let msgs = match p.input.get("messages") {
                    Some(Value::Array(a)) => a.clone(),
                    _ => vec![],
                };
                rm = RunMessages { messages: msgs, added_from: Some(0) };
            }
            if let Some(s) = &p.task_start_id {
                by_start.entry(s.clone()).or_insert_with(|| task_id.clone());
            }
            let h = convert_messages(&rm.stamped(&task_id), &task_id, &context_id, history_length, scope, Some(&by_start), &p.a2ui).map_err(conv_rpc_err)?;
            task.insert("history".into(), Value::Array(h));
        }
        return Ok(json!({ "task": task }));
    }
    if !p.existing_task {
        let runs = r.app.meta.run_list(&context_id).await?;
        by_start = task_ids_by_start_id(&runs, &context_id, assistant_id);
        if let Some(s) = &p.task_start_id {
            by_start.entry(s.clone()).or_insert_with(|| task_id.clone());
        }
    }
    let out = crate::api::runs::run_output(&r.app, &created.handle).await.map_err(|_| RpcErr::internal())?;
    let Value::Object(mut result) = out else { return Err(RpcErr::internal()) };
    let data_only = p.command.is_none() && !p.input.contains_key("messages");
    let mut turn: Option<Vec<Value>> = None;
    if data_only || (scope == HistoryScope::Task && history_length != Some(0) && !p.input.contains_key("messages")) {
        let rm = load_run_messages(r, &context_id, &created.run.run_id).await?;
        result.insert("messages".into(), Value::Array(rm.stamped(&task_id)));
        if data_only {
            turn = rm.added().map(<[Value]>::to_vec);
        }
    }
    create_task_response(&task_id, &context_id, &result, assistant_id, history_length, scope, Some(&by_start), turn.as_deref(), &p.a2ui).map_err(conv_rpc_err)
}

/// The task id and context of `tasks/get` / `tasks/cancel` params.
fn task_params(params: &Map<String, Value>) -> Result<(String, Option<String>), RpcErr> {
    let id = params.get("id");
    if !truthy(id) {
        return Err(RpcErr::params("Missing required parameter: id (task_id)"));
    }
    let ctx = params.get("contextId").filter(|v| !v.is_null());
    match (id.and_then(Value::as_str), ctx) {
        (Some(id), None) => Ok((id.to_string(), None)),
        (Some(id), Some(Value::String(c))) => Ok((id.to_string(), Some(c.clone()))),
        _ => Err(RpcErr::params("Task id and contextId must be strings")),
    }
}

async fn tasks_get(r: &Req, params: &Map<String, Value>, assistant_id: &str) -> RpcResult {
    let (scope, scope_err) = resolve_history_scope(params, r.header(HISTORY_SCOPE_HEADER));
    let (task_id_raw, ctx_param) = task_params(params)?;
    let Some(task) = resolve_task(r, &task_id_raw, ctx_param.as_deref(), assistant_id).await? else {
        let loc = ctx_param.as_deref().filter(|c| !c.is_empty()).map(|c| format!(" in context '{c}'")).unwrap_or_default();
        return Err(RpcErr::new(ERROR_CODE_TASK_NOT_FOUND, format!("Task not found: {task_id_raw}{loc}")));
    };
    let history_length = validate_history_length(params.get("historyLength")).map_err(RpcErr::params)?;
    if let Some(e) = scope_err {
        return Err(RpcErr::params(e));
    }
    let (task_id, context_id, run) = (&task.task_id, &task.context_id, &task.run);
    let a2ui = a2ui_context_for_run(run);
    if matches!(task.state, "TASK_STATE_COMPLETED" | "TASK_STATE_INPUT_REQUIRED") {
        let states = latest_states(r, context_id, &[json!({"run_id": run.run_id}), json!({"run_id": run.run_id, "source": "input"})]).await?;
        let mut result = states[0].as_ref().map(state_values).unwrap_or_default();
        let messages = match result.get("messages") {
            Some(Value::Array(a)) => a.clone(),
            _ => vec![],
        };
        let rm = match &states[1] {
            Some(b) => RunMessages::between(&state_messages(b), messages),
            None => RunMessages { messages, added_from: None },
        };
        if result.contains_key("messages") {
            result.insert("messages".into(), Value::Array(rm.stamped(task_id)));
        }
        if task.state == "TASK_STATE_INPUT_REQUIRED" {
            let ints: Vec<Value> = states[0].as_ref().map(|s| s.interrupts.iter().map(|i| crate::jsonfmt::interrupt_json(i)).collect()).unwrap_or_default();
            result.insert("__interrupt__".into(), Value::Array(ints));
        }
        let mut response = create_task_response(task_id, context_id, &result, assistant_id, history_length, scope, Some(&task.by_start), rm.added(), &a2ui).map_err(conv_rpc_err)?;
        let mut t = response["task"].take();
        t["status"]["timestamp"] = json!(task.status_timestamp);
        return Ok(t);
    }
    let mut history = Vec::new();
    if history_length != Some(0) {
        let rm = load_run_messages(r, context_id, &run.run_id).await?;
        history = convert_messages(&rm.stamped(task_id), task_id, context_id, history_length, scope, Some(&task.by_start), &a2ui).map_err(conv_rpc_err)?;
    }
    let mut t = Map::new();
    t.insert("kind".into(), json!("task"));
    t.insert("id".into(), json!(task_id));
    t.insert("contextId".into(), json!(context_id));
    t.insert("status".into(), json!({"state": task.state, "timestamp": task.status_timestamp}));
    if history_length != Some(0) {
        t.insert("history".into(), Value::Array(history));
    }
    if task.state == "TASK_STATE_FAILED" {
        t["status"]["message"] = json!({
            "kind": "message", "role": "ROLE_AGENT",
            "parts": [{"kind": "text", "text": format!("Task failed with status: {}", run.status.as_str())}],
            "messageId": uuid4(), "taskId": task_id,
        });
    }
    Ok(Value::Object(t))
}

async fn tasks_cancel(r: &Req, params: &Map<String, Value>, assistant_id: &str) -> RpcResult {
    let (task_id_raw, ctx_param) = task_params(params)?;
    let task = resolve_task(r, &task_id_raw, ctx_param.as_deref(), assistant_id)
        .await
        .map_err(|_| RpcErr::new(ERROR_CODE_INTERNAL_ERROR, "Failed to check task status"))?;
    let Some(task) = task else {
        return Err(RpcErr::new(ERROR_CODE_TASK_NOT_FOUND, format!("Task not found: {task_id_raw}")));
    };
    if TERMINAL_STATES.contains(&task.state) {
        return Err(RpcErr::new(ERROR_CODE_TASK_NOT_CANCELABLE, "Task is not cancelable in its current state"));
    }
    let failed = |e: String| RpcErr::new(ERROR_CODE_INTERNAL_ERROR, format!("Failed to cancel task: {e}"));
    if task.state == "TASK_STATE_INPUT_REQUIRED" {
        // a canceled marker run carries the task id; the thread's interrupt is cleared
        let mut a2a = run_a2a(&task.run);
        a2a.insert("task_id".into(), json!(task_id_for_run(&task.context_id, &task.run)));
        let mut body = Map::new();
        body.insert("assistant_id".into(), json!(assistant_id));
        body.insert("metadata".into(), json!({ "a2a": a2a }));
        body.insert("after_seconds".into(), json!(3600));
        let req = RunRequest::from(body, r.who.clone(), r.app.http_cfg.configurable_headers(&r.headers));
        let marker = create_run(&r.app, Some(&task.context_id), req).await.map_err(|e| failed(e.detail))?;
        cancel_run(&r.app, &marker.run, "interrupt", &cancel_reason("interrupt")).await;
        marker.handle.wait_output().await;
        let body = Bytes::from(json!({"values": null, "as_node": "__end__"}).to_string());
        let updated = crate::api::threads::update_state(State(r.app.clone()), r.who.clone(), Path(task.context_id.clone()), body).await;
        if let Err(e) = updated {
            r.app.meta.run_delete(&marker.run.run_id).await?;
            r.app.runs.forget(&marker.run.run_id);
            tracing::error!(task_id = %task_id_raw, "Failed to cancel A2A task");
            return Err(failed(e.detail));
        }
    } else if !task.run.status.is_active() {
        return Err(RpcErr::new(ERROR_CODE_TASK_NOT_CANCELABLE, "Task has no active run to cancel"));
    } else {
        cancel_run(&r.app, &task.run, "interrupt", &cancel_reason("interrupt")).await;
        if let Some(h) = r.app.runs.handle(&task.run.run_id) {
            h.wait_output().await;
        }
    }
    Ok(json!({
        "kind": "task", "id": task_id_raw, "contextId": task.context_id,
        "status": {
            "state": "TASK_STATE_CANCELED", "timestamp": now(),
            "message": {
                "kind": "message", "role": "ROLE_AGENT", "parts": [{"kind": "text", "text": "Task was canceled"}],
                "messageId": uuid4(), "taskId": task_id_raw,
            },
        },
    }))
}

/// `datetime.fromisoformat` (with `Z`) accepts it.
fn is_iso_timestamp(s: &str) -> bool {
    let s = s.replace('Z', "+00:00");
    chrono::DateTime::parse_from_rfc3339(&s).is_ok()
        || chrono::DateTime::parse_from_str(&s, "%Y-%m-%dT%H:%M:%S%.f%:z").is_ok()
        || chrono::DateTime::parse_from_str(&s, "%Y-%m-%d %H:%M:%S%.f%:z").is_ok()
        || chrono::NaiveDateTime::parse_from_str(&s, "%Y-%m-%dT%H:%M:%S%.f").is_ok()
        || chrono::NaiveDateTime::parse_from_str(&s, "%Y-%m-%dT%H:%M").is_ok()
        || chrono::NaiveDateTime::parse_from_str(&s, "%Y-%m-%d %H:%M:%S%.f").is_ok()
        || chrono::NaiveDate::parse_from_str(&s, "%Y-%m-%d").is_ok()
}

async fn list_tasks(r: &Req, params: &Map<String, Value>, assistant_id: &str) -> RpcResult {
    let page_size = match params.get("pageSize").filter(|v| !v.is_null()) {
        None => 50,
        Some(v) => {
            let n = match v {
                Value::Bool(b) => Some(*b as i64),
                v => json_int(v),
            };
            match n {
                Some(n) if (1..=100).contains(&n) => n as usize,
                _ => return Err(RpcErr::params("pageSize must be an integer between 1 and 100.")),
            }
        }
    };
    let history_length = validate_history_length(params.get("historyLength")).map_err(RpcErr::params)?;
    let (scope, scope_err) = resolve_history_scope(params, r.header(HISTORY_SCOPE_HEADER));
    if let Some(e) = scope_err {
        return Err(RpcErr::params(e));
    }
    let status_filter = match params.get("status").filter(|v| !v.is_null()) {
        None => None,
        Some(v) => {
            let s = v.as_str().map(|s| state_legacy_to_v1(s).unwrap_or(s).to_string());
            match s.filter(|s| state_v1_to_legacy(s).is_some()) {
                Some(s) => Some(s),
                None => {
                    let shown = v.as_str().map(String::from).unwrap_or_else(|| py_str(v));
                    return Err(RpcErr::params(format!("Invalid status value: '{shown}'.")));
                }
            }
        }
    };
    let after = match params.get("statusTimestampAfter").filter(|v| !v.is_null()) {
        None => None,
        Some(Value::String(s)) if is_iso_timestamp(s) => Some(s.clone()),
        Some(_) => return Err(RpcErr::params("statusTimestampAfter must be a valid ISO 8601 timestamp.")),
    };
    let offset = match params.get("pageToken").filter(|v| !v.is_null()) {
        None => 0,
        Some(Value::String(t)) if t.is_empty() => 0,
        Some(Value::String(t)) => match t.trim().replace('_', "").parse::<i64>() {
            Ok(n) => n.max(0) as usize,
            Err(_) => return Err(RpcErr::params("Invalid pageToken.")),
        },
        Some(_) => return Err(RpcErr::params("pageToken must be a string.")),
    };
    let include_artifacts = truthy(params.get("includeArtifacts"));
    let context_id = match params.get("contextId").filter(|v| !v.is_null()) {
        None => None,
        Some(Value::String(c)) => Some(c.clone()),
        Some(_) => return Err(RpcErr::params("contextId must be a string.")),
    };
    let threads: Vec<Thread> = match &context_id {
        Some(c) => visible_thread(r, c).await?.into_iter().collect(),
        None => {
            let (auth, _) = r.app.authorize(&r.who, "threads", "search", json!({"limit": CONTEXT_SEARCH_LIMIT, "offset": 0})).await.map_err(|_| RpcErr::internal())?;
            let q = crate::meta::ThreadQuery { auth, sort_by: "created_at".into(), desc: true, limit: CONTEXT_SEARCH_LIMIT, offset: 0, ..Default::default() };
            r.app.meta.thread_search(&q).await?.0
        }
    };
    let mut tasks: Vec<Value> = Vec::new();
    let mut seen = HashSet::new();
    let mut run_of_task: HashMap<String, String> = HashMap::new();
    let mut a2ui_of_task: HashMap<String, A2ui> = HashMap::new();
    let mut by_start_ctx: HashMap<String, HashMap<String, String>> = HashMap::new();
    for t in &threads {
        let tid = &t.thread_id;
        let runs = r.app.meta.run_list(tid).await?;
        let latest = latest_run_id(&runs);
        by_start_ctx.insert(tid.clone(), task_ids_by_start_id(&runs, tid, assistant_id));
        for run in runs_for_assistant(&runs, assistant_id) {
            let task_id = task_id_for_run(tid, run);
            if !seen.insert(task_id.clone()) {
                continue;
            }
            let state = task_state_for_run(run.status.as_str(), (latest.as_deref() == Some(run.run_id.as_str())).then(|| t.status.as_str()));
            if status_filter.as_deref().is_some_and(|f| f != state) {
                continue;
            }
            let ts = run_timestamp(run);
            if after.as_deref().is_some_and(|a| ts.as_str() < a) {
                continue;
            }
            let mut task = json!({"kind": "task", "id": task_id, "contextId": tid, "status": {"state": state, "timestamp": ts}});
            if !include_artifacts {
                task["artifacts"] = json!([]);
            }
            tasks.push(task);
            a2ui_of_task.insert(task_id.clone(), a2ui_context_for_run(run));
            run_of_task.insert(task_id, run.run_id.clone());
        }
    }
    tasks.sort_by(|a, b| b["status"]["timestamp"].as_str().unwrap_or("").cmp(a["status"]["timestamp"].as_str().unwrap_or("")));
    let total = tasks.len();
    let mut page: Vec<Value> = tasks.into_iter().skip(offset).take(page_size).collect();
    if history_length != Some(0) {
        for task in &mut page {
            let (id, ctx) = (task["id"].as_str().unwrap_or("").to_string(), task["contextId"].as_str().unwrap_or("").to_string());
            let run_id = run_of_task.get(&id).cloned().unwrap_or_default();
            let rm = load_run_messages(r, &ctx, &run_id).await?;
            let a2ui = a2ui_of_task.get(&id).cloned().unwrap_or_default();
            let h = convert_messages(&rm.stamped(&id), &id, &ctx, history_length, scope, by_start_ctx.get(&ctx), &a2ui).map_err(conv_rpc_err)?;
            task["history"] = Value::Array(h);
        }
    }
    let next = offset + page.len();
    Ok(json!({
        "tasks": page.clone(), "totalSize": total, "pageSize": page.len(),
        "nextPageToken": if next < total { next.to_string() } else { String::new() },
    }))
}

// ---------------------------------------------------------------------------- agent card

enum CardError {
    Invalid(String),
    Internal,
}

/// Per-assistant `metadata.a2a.input_modes` / `output_modes` (defaults otherwise).
fn card_modes(a: &Assistant) -> Result<(Vec<String>, Vec<String>), String> {
    let defaults = || DEFAULT_MODES.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let a2a = match a.metadata.get("a2a") {
        None | Some(Value::Null) => return Ok((defaults(), defaults())),
        Some(Value::Object(m)) => m,
        Some(_) => return Err("Assistant metadata.a2a must be an object.".into()),
    };
    let modes = |field: &str| -> Result<Vec<String>, String> {
        let bad = || format!("Assistant metadata.a2a.{field} must be a non-empty array of strings.");
        match a2a.get(field) {
            None | Some(Value::Null) => Ok(defaults()),
            Some(Value::Array(v)) if !v.is_empty() => v.iter().map(|m| m.as_str().map(str::trim).filter(|m| !m.is_empty()).map(String::from).ok_or_else(&bad)).collect(),
            Some(_) => Err(bad()),
        }
    };
    Ok((modes("input_modes")?, modes("output_modes")?))
}

/// The URL the server is reached at (`QUANTUM_AGENT_API_URL`, else the request's).
fn base_url(r: &Req, assistant_id: &str) -> String {
    if let Ok(u) = std::env::var("QUANTUM_AGENT_API_URL")
        && !u.is_empty()
    {
        return u.trim_end_matches('/').to_string();
    }
    let scheme = r.header("x-forwarded-proto").filter(|s| !s.is_empty()).unwrap_or("http").to_string();
    let host_header = r.header("host").unwrap_or("localhost");
    let (host, port) = match host_header.rsplit_once(':') {
        Some((h, p)) if !h.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) && (h.starts_with('[') == h.ends_with(']')) => (h, p.parse::<u16>().ok()),
        _ => (host_header, None),
    };
    let host = host.trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
    let path = r.uri.path();
    let path = path.strip_suffix("/.well-known/agent-card.json").unwrap_or(path);
    let path = path.strip_suffix("/.well-known/agent.json").unwrap_or(path);
    let suffix = format!("/a2a/{assistant_id}");
    let path = path.strip_suffix(suffix.as_str()).unwrap_or(path);
    match port {
        Some(p) if (scheme == "http" && p != 80) || (scheme == "https" && p != 443) => format!("{scheme}://{host}:{p}{path}"),
        _ => format!("{scheme}://{host}{path}"),
    }
}

/// `generate_agent_card`.
async fn agent_card(r: &Req, assistant_id: &str) -> Result<Value, CardError> {
    let a = get_assistant(r, assistant_id).await.map_err(CardError::Invalid)?;
    let schema = assistant_input_schema(r, &a).map_err(|_| CardError::Internal)?;
    let props: Vec<String> = {
        let mut k: Vec<String> = schema.get("properties").and_then(Value::as_object).map(|p| p.keys().cloned().collect()).unwrap_or_default();
        k.sort();
        k
    };
    let required = schema.get("required").cloned().unwrap_or(json!([]));
    let description = a.description.clone().filter(|d| !d.is_empty()).unwrap_or_else(|| format!("{} assistant", a.name));
    let (mut input_modes, mut output_modes) = card_modes(&a).map_err(CardError::Invalid)?;
    let mut extensions = vec![json!({
        "uri": HISTORY_SCOPE_EXTENSION_URI,
        "description": "Choose task-only or full-context response history",
        "required": false,
        "params": {"header": HISTORY_SCOPE_HEADER, "values": ["context", "task"], "default": "context", "methods": ["SendMessage", "GetTask", "ListTasks"]},
    })];
    if a2ui_enabled(&a) {
        for modes in [&mut input_modes, &mut output_modes] {
            if !modes.iter().any(|m| m == A2UI_MIME_TYPE) {
                modes.push(A2UI_MIME_TYPE.into());
            }
        }
        extensions.push(json!({
            "uri": A2UI_EXTENSION_URI,
            "description": "Ability to render A2UI v0.9",
            "required": false,
            "params": {"v0.9": {"supportedCatalogIds": [], "acceptsInlineCatalogs": false}},
        }));
    }
    let url = format!("{}/a2a/{assistant_id}", base_url(r, assistant_id));
    let supports = props.iter().any(|p| p == "messages");
    Ok(json!({
        "name": a.name,
        "description": description,
        "url": url,
        "supportedInterfaces": [{"url": url, "protocolBinding": "JSONRPC", "protocolVersion": "1.0"}],
        "capabilities": {
            "streaming": true,
            "pushNotifications": false,
            "stateTransitionHistory": false,
            "extensions": extensions,
        },
        "defaultInputModes": input_modes,
        "defaultOutputModes": output_modes,
        "skills": [{
            "id": format!("{assistant_id}-main"),
            "name": format!("{} Capabilities", a.name),
            "description": description,
            "tags": ["assistant", "langgraph"],
            "examples": [],
            "inputModes": input_modes,
            "outputModes": output_modes,
            "metadata": {"inputSchema": {"required": required, "properties": props, "supportsA2A": supports}},
        }],
        "version": AGENT_CARD_VERSION,
    }))
}

fn card_response(res: Result<Value, CardError>) -> Response {
    match res {
        Ok(card) => axum::Json(card).into_response(),
        Err(CardError::Invalid(m)) => (StatusCode::BAD_REQUEST, axum::Json(json!({"error": {"code": ERROR_CODE_INVALID_PARAMS, "message": m}}))).into_response(),
        Err(CardError::Internal) => (StatusCode::INTERNAL_SERVER_ERROR, axum::Json(json!({"error": {"code": ERROR_CODE_INTERNAL_ERROR, "message": "Internal server error"}}))).into_response(),
    }
}

async fn assistant_card_endpoint(State(app): State<App>, who: ReqAuth, headers: HeaderMap, uri: Uri, Path(id): Path<String>) -> Response {
    let r = Req { app, who, headers, uri };
    card_response(agent_card(&r, &id).await)
}

async fn root_card_endpoint(State(app): State<App>, who: ReqAuth, headers: HeaderMap, uri: Uri, Query(q): Query<HashMap<String, String>>) -> Response {
    let r = Req { app, who, headers, uri };
    let id = q
        .get("assistant_id")
        .filter(|s| !s.is_empty())
        .cloned()
        .or_else(|| std::env::var("DEFAULT_A2A_ASSISTANT_ID").ok().filter(|s| !s.is_empty()))
        .or_else(|| std::fs::read_to_string("/tmp/langgraph_tck_assistant_id").ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()));
    let Some(id) = id else {
        return card_response(Err(CardError::Invalid("Missing required query parameter: assistant_id".into())));
    };
    card_response(agent_card(&r, &id).await)
}

// ---------------------------------------------------------------------------- JSON-RPC transport

fn rpc_error_response(code: i64, message: &str, id: Value) -> Response {
    axum::Json(json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})).into_response()
}

fn http_error(message: &str, status: StatusCode) -> Response {
    (status, axum::Json(json!({ "error": message }))).into_response()
}

async fn assistant_endpoint(State(app): State<App>, who: ReqAuth, method: Method, headers: HeaderMap, uri: Uri, Path(id): Path<String>, body: Bytes) -> Response {
    let r = Req { app, who, headers, uri };
    match method {
        Method::POST => post_request(r, id, body).await,
        Method::GET => card_response(agent_card(&r, &id).await),
        _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
    }
}

fn method_alias(m: &str) -> Option<&'static str> {
    Some(match m {
        "message/send" => "SendMessage",
        "message/stream" => "SendStreamingMessage",
        "tasks/get" => "GetTask",
        "tasks/cancel" => "CancelTask",
        _ => return None,
    })
}

async fn post_request(r: Req, assistant_id: String, body: Bytes) -> Response {
    let message: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => return rpc_error_response(ERROR_CODE_PARSE_ERROR, "Invalid JSON payload", Value::Null),
    };
    let Value::Object(message) = message else {
        return rpc_error_response(ERROR_CODE_INVALID_REQUEST, "Invalid message format: expected object", Value::Null);
    };
    let id = message.get("id").cloned().unwrap_or(Value::Null);
    if message.get("jsonrpc") != Some(&json!("2.0")) {
        return rpc_error_response(ERROR_CODE_INVALID_REQUEST, "Invalid JSON-RPC message: missing or invalid jsonrpc version", id);
    }
    let raw_method = message.get("method").cloned().unwrap_or(Value::Null);
    let (method, spec_format) = match raw_method.as_str().and_then(method_alias) {
        Some(m) => (json!(m), true),
        None => (raw_method, false),
    };
    if matches!(id, Value::Object(_) | Value::Array(_)) {
        return rpc_error_response(ERROR_CODE_INVALID_REQUEST, "Invalid JSON-RPC request: 'id' must be a string, number, or null", Value::Null);
    }
    if !method.is_null() && !method.is_string() {
        return rpc_error_response(ERROR_CODE_METHOD_NOT_FOUND, "Method not found: method must be a string", id);
    }
    let method_name = method.as_str().map(String::from);
    if let Some(m) = &method_name
        && !KNOWN_METHODS.contains(&m.as_str())
    {
        return rpc_error_response(ERROR_CODE_METHOD_NOT_FOUND, &format!("Method not found: {m}"), id);
    }
    let params = message.get("params").cloned().unwrap_or(json!({}));
    if matches!(method_name.as_deref(), Some("SendMessage" | "SendStreamingMessage")) {
        let Value::Object(p) = &params else {
            return rpc_error_response(ERROR_CODE_INVALID_PARAMS, "Invalid params: must be an object", id);
        };
        if !p.get("message").is_some_and(|m| m.as_object().is_some_and(|m| !m.is_empty())) {
            return rpc_error_response(ERROR_CODE_INVALID_PARAMS, "Missing or invalid 'message' in params", id);
        }
    }
    let accept = r.header("accept").unwrap_or("").to_string();
    if method_name.as_deref() == Some("SendStreamingMessage") {
        if !accepts_media_type(&accept, "text/event-stream") {
            return http_error("Accept header must include text/event-stream for streaming", StatusCode::BAD_REQUEST);
        }
    } else if !accepts_media_type(&accept, "application/json") {
        return http_error("Accept header must include application/json", StatusCode::BAD_REQUEST);
    }
    match (&id, method_name.as_deref().filter(|m| !m.is_empty())) {
        (Value::Null, _) => rpc_error_response(ERROR_CODE_INVALID_REQUEST, "Invalid message format: must be a JSON-RPC request or notification", Value::Null),
        (_, Some(m)) => jsonrpc_request(r, &assistant_id, m.to_string(), id.clone(), params, spec_format).await,
        (_, None) if message.contains_key("result") || message.contains_key("error") => StatusCode::ACCEPTED.into_response(),
        (_, None) => rpc_error_response(ERROR_CODE_INVALID_REQUEST, "Invalid JSON-RPC request: missing 'method' field", id),
    }
}

async fn jsonrpc_request(r: Req, assistant_id: &str, method: String, id: Value, params: Value, spec_format: bool) -> Response {
    let Ok(aid) = uuid::Uuid::parse_str(assistant_id) else {
        return rpc_error_response(ERROR_CODE_INVALID_PARAMS, "Invalid assistant ID: must be a UUID", id);
    };
    let aid = aid.to_string();
    if method == "SendStreamingMessage" {
        let params = params.as_object().cloned().unwrap_or_default();
        return message_stream(r, params, aid, id, spec_format);
    }
    let result = match params {
        Value::Object(p) => match method.as_str() {
            "SendMessage" => message_send(&r, &p, &aid).await,
            "GetTask" => tasks_get(&r, &p, &aid).await,
            "CancelTask" => tasks_cancel(&r, &p, &aid).await,
            "ListTasks" => list_tasks(&r, &p, &aid).await,
            "GetExtendedAgentCard" => match agent_card(&r, &aid).await {
                Ok(c) => Ok(c),
                Err(CardError::Invalid(m)) => Err(RpcErr::params(m)),
                Err(CardError::Internal) => Err(RpcErr::internal()),
            },
            m => Err(RpcErr::new(ERROR_CODE_METHOD_NOT_FOUND, format!("Method not found: {m}"))),
        },
        // params that are not an object fail where the reference reads them
        _ if method == "GetExtendedAgentCard" => match agent_card(&r, &aid).await {
            Ok(c) => Ok(c),
            Err(CardError::Invalid(m)) => Err(RpcErr::params(m)),
            Err(CardError::Internal) => Err(RpcErr::internal()),
        },
        _ => Err(RpcErr::internal()),
    };
    let mut body = Map::new();
    body.insert("jsonrpc".into(), json!("2.0"));
    body.insert("id".into(), id);
    match result {
        Ok(v) => body.insert("result".into(), v),
        Err(e) => body.insert("error".into(), e.json()),
    };
    let mut body = Value::Object(body);
    if spec_format {
        body = to_spec_format(body);
    }
    axum::Json(body).into_response()
}

// ---------------------------------------------------------------------------- streaming

/// One SSE frame (`event: message`), with the Unicode line separators escaped.
fn sse_frame(v: &Value) -> Bytes {
    let data = crate::jsonfmt::dumps(v).replace('\u{85}', "\\u0085").replace('\u{2028}', "\\u2028").replace('\u{2029}', "\\u2029");
    Bytes::from(format!("event: message\ndata: {data}\n\n"))
}

/// `SendStreamingMessage`: an SSE response fed by a task that drives the run.
fn message_stream(r: Req, params: Map<String, Value>, assistant_id: String, rpc_id: Value, spec_format: bool) -> Response {
    let (tx, rx) = tokio::sync::mpsc::channel::<Value>(256);
    let ctx = crate::encryption::current_context();
    let id = rpc_id.clone();
    tokio::spawn(crate::encryption::with_context(ctx, async move {
        let out = Out { tx: tx.clone(), id: id.clone() };
        if let Err(e) = stream_body(&r, &params, &assistant_id, &out).await {
            out.send_error(e).await;
        }
    }));
    let stream = futures::stream::unfold(rx, move |mut rx| async move {
        let v = rx.recv().await?;
        let v = if spec_format { to_spec_format(v) } else { v };
        Some((Ok::<Bytes, Infallible>(sse_frame(&v)), rx))
    });
    let mut resp = Response::new(axum::body::Body::from_stream(stream));
    crate::api::runs::sse_headers(&mut resp);
    resp
}

/// Where stream events go (JSON-RPC responses with the request's id).
struct Out {
    tx: tokio::sync::mpsc::Sender<Value>,
    id: Value,
}

impl Out {
    async fn send_result(&self, result: Value) {
        let _ = self.tx.send(json!({"jsonrpc": "2.0", "id": self.id, "result": result})).await;
    }

    async fn send_error(&self, e: RpcErr) {
        let _ = self.tx.send(json!({"jsonrpc": "2.0", "id": self.id, "error": e.json()})).await;
    }
}

async fn stream_body(r: &Req, params: &Map<String, Value>, assistant_id: &str, out: &Out) -> Result<(), RpcErr> {
    let p = prepare_message(r, params, assistant_id, false).await?;
    let message = params.get("message").and_then(Value::as_object).cloned().unwrap_or_default();
    let created = create_run(&r.app, Some(&p.context_id), run_request(r, &p, params, true)).await.map_err(|_| RpcErr::internal())?;
    let context_id = created.run.thread_id.clone();
    let run_id = created.run.run_id.clone();
    let task_id = p.task_id.clone().unwrap_or_else(|| make_task_id(&context_id, &run_id));
    let mut first = Map::new();
    first.insert("kind".into(), json!("message"));
    first.extend(message);
    first.insert("taskId".into(), json!(task_id));
    first.insert("contextId".into(), json!(context_id));
    out.send_result(json!({"task": {
        "kind": "task", "id": task_id, "contextId": context_id, "history": [first],
        "status": {"state": "TASK_STATE_SUBMITTED", "timestamp": now()},
    }}))
    .await;

    let mut result: Option<Value> = None;
    let mut err: Option<Value> = None;
    let mut notified_working = false;
    // the first event is the run's metadata (consumed by the reference before its loop)
    let mut events = Box::pin(created.handle.subscribe(0).skip(1));
    while let Some(ev) = events.next().await {
        match ev.event.as_str() {
            "metadata" => {
                if ev.data.get("run_id").is_some_and(|v| truthy(Some(v))) && !notified_working {
                    notified_working = true;
                    out.send_result(json!({"taskId": task_id, "contextId": context_id, "kind": "status-update", "status": {"state": "TASK_STATE_WORKING"}, "final": false}))
                        .await;
                }
            }
            "error" => err = Some(ev.data.clone()),
            "values" => {
                err = None;
                result = Some(ev.data.clone());
            }
            e if e.starts_with("messages") => {
                err = None;
                // the engine's `messages` events are `[message, metadata]` tuples
                let items: Vec<Value> = match (&ev.data, e) {
                    (Value::Array(a), "messages") if a.len() == 2 && a[1].is_object() && a[0].is_object() => vec![a[0].clone()],
                    (Value::Array(a), _) => a.clone(),
                    _ => vec![],
                };
                if items.is_empty() {
                    continue;
                }
                let msg = stream_items_to_message(&items, &task_id, &context_id);
                let has = msg["parts"].as_array().is_some_and(|ps| ps.iter().any(|p| truthy(p.get("text")) || truthy(p.get("data"))));
                if has {
                    out.send_result(json!({
                        "taskId": task_id, "contextId": context_id, "kind": "status-update",
                        "status": {"state": "TASK_STATE_WORKING", "message": msg, "timestamp": now()}, "final": false,
                    }))
                    .await;
                }
            }
            other => tracing::warn!("Ignoring unknown event type: {other}"),
        }
    }
    // the run ended: report its final state (failed > input-required > completed)
    let final_message = err.as_ref().and_then(Value::as_object).filter(|e| e.contains_key("__error__") || e.contains_key("error")).map(|e| {
        let msg = match e.get("__error__") {
            Some(Value::Object(inner)) => inner.get("error").cloned(),
            _ => e.get("message").cloned(),
        };
        let text = msg.filter(|m| truthy(Some(m))).map(|m| py_str(&m)).unwrap_or_default();
        json!({"kind": "message", "role": "ROLE_AGENT", "parts": [{"kind": "text", "text": text}], "messageId": uuid4(), "taskId": task_id, "contextId": context_id})
    });
    let interrupted = result.as_ref().and_then(Value::as_object).is_some_and(|m| m.contains_key("__interrupt__"));
    let state = if truthy(err.as_ref()) {
        "TASK_STATE_FAILED"
    } else if interrupted {
        "TASK_STATE_INPUT_REQUIRED"
    } else {
        "TASK_STATE_COMPLETED"
    };
    if state == "TASK_STATE_COMPLETED"
        && let Some(Value::Object(res)) = &result
    {
        let turn = if p.command.is_none() && !p.input.contains_key("messages") {
            load_run_messages(r, &context_id, &run_id).await?.added().map(<[Value]>::to_vec)
        } else {
            None
        };
        let parts = extract_response(res, turn.as_deref(), &p.a2ui).map_err(conv_rpc_err)?;
        out.send_result(response_artifact_update(&task_id, &context_id, parts, assistant_id)).await;
    }
    if interrupted && let Some(res) = &result {
        out.send_result(json!({"taskId": task_id, "contextId": context_id, "kind": "artifact-update", "artifact": interrupt_artifact(&res["__interrupt__"])})).await;
    }
    let mut status = Map::new();
    status.insert("state".into(), json!(state));
    if let Some(m) = final_message {
        status.insert("message".into(), m);
    }
    status.insert("timestamp".into(), json!(now()));
    out.send_result(json!({"taskId": task_id, "contextId": context_id, "kind": "status-update", "status": status, "final": true})).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_ids() {
        assert_eq!(make_task_id("c", "r"), "c:r");
        assert_eq!(parse_task_id("c:r"), ("c".into(), "r".into()));
        assert_eq!(parse_task_id("c:r:x"), ("c".into(), "r:x".into()));
        assert_eq!(parse_task_id("r"), ("".into(), "r".into()));
    }

    #[test]
    fn states() {
        assert_eq!(lg_status_to_a2a_state("pending"), "TASK_STATE_SUBMITTED");
        assert_eq!(lg_status_to_a2a_state("running"), "TASK_STATE_WORKING");
        assert_eq!(lg_status_to_a2a_state("success"), "TASK_STATE_COMPLETED");
        assert_eq!(lg_status_to_a2a_state("interrupted"), "TASK_STATE_CANCELED");
        assert_eq!(lg_status_to_a2a_state("timeout"), "TASK_STATE_FAILED");
        assert_eq!(lg_status_to_a2a_state("?"), "TASK_STATE_SUBMITTED");
        assert_eq!(task_state_for_run("success", Some("interrupted")), "TASK_STATE_INPUT_REQUIRED");
        assert_eq!(task_state_for_run("success", Some("idle")), "TASK_STATE_COMPLETED");
        assert_eq!(task_state_for_run("error", Some("interrupted")), "TASK_STATE_FAILED");
    }

    #[test]
    fn spec_format() {
        let v = json!({"result": {"task": {"status": {"state": "TASK_STATE_INPUT_REQUIRED"}, "history": [{"role": "ROLE_AGENT"}]}}});
        assert_eq!(to_spec_format(v), json!({"result": {"status": {"state": "input-required"}, "history": [{"role": "agent"}]}}));
        assert_eq!(to_spec_format(json!({"role": "x", "result": {"task": 1, "y": 2}})), json!({"role": "x", "result": {"task": 1, "y": 2}}));
    }

    #[test]
    fn accept_header() {
        assert!(accepts_media_type("application/json", "application/json"));
        assert!(accepts_media_type("text/html, */*;q=0.1", "application/json"));
        assert!(accepts_media_type("text/*", "text/event-stream"));
        assert!(!accepts_media_type("text/html", "application/json"));
        assert!(!accepts_media_type("", "application/json"));
    }

    #[test]
    fn history_length() {
        assert_eq!(validate_history_length(None), Ok(None));
        assert_eq!(validate_history_length(Some(&json!(3))), Ok(Some(3)));
        assert!(validate_history_length(Some(&json!(11))).unwrap_err().contains("cannot exceed 10"));
        assert!(validate_history_length(Some(&json!(-1))).is_err());
        assert!(validate_history_length(Some(&json!(true))).is_err());
        assert!(validate_history_length(Some(&json!(1.5))).is_err());
    }

    fn input(role: &str) -> (String, Value, A2ui) {
        (role.into(), json!("m1"), A2ui::new(false, false))
    }

    #[test]
    fn parts_text_data_file() {
        let (role, mid, md) = input("ROLE_USER");
        let p = PartsInput { role: &role, message_id: &mid, task_id: None, task_start_id: Some("s1"), a2ui: &md };
        let out = process_message_parts(&[json!({"kind": "text", "text": "hi"}), json!({"kind": "data", "data": {"x": 1}})], &p).unwrap();
        assert_eq!(
            Value::Object(out),
            json!({"messages": [{"role": "human", "content": "hi", "id": "m1", "additional_kwargs": {"a2a": {"task_start_id": "s1"}}}], "x": 1})
        );
        let p = PartsInput { task_start_id: None, ..p };
        let out = process_message_parts(&[json!({"text": "see"}), json!({"file": {"uri": "https://x/a.png", "mimeType": "image/png", "name": "a.png"}})], &p).unwrap();
        assert_eq!(
            out["messages"],
            json!([{"role": "human", "id": "m1", "content": [
                {"type": "text", "text": "see"},
                {"type": "image", "url": "https://x/a.png", "mime_type": "image/png", "extras": {"filename": "a.png"}},
            ]}])
        );
        assert!(matches!(process_message_parts(&[json!({"text": "a", "data": {}})], &p), Err(PartsError::Invalid(m)) if m.ends_with("Got multiple: ['text', 'data'].")));
        assert!(matches!(process_message_parts(&[json!({"data": [1]})], &p), Err(PartsError::Invalid(_))));
        assert!(matches!(process_message_parts(&[json!({"file": {}})], &p), Err(PartsError::Invalid(_))));
        assert!(matches!(process_message_parts(&[json!({"kind": "x"})], &p), Err(PartsError::Invalid(m)) if m.starts_with("Unsupported part type.")));
        let a2ui = json!({"data": {}, "metadata": {"mimeType": "application/json+a2ui"}});
        assert_eq!(process_message_parts(&[a2ui], &p), Err(PartsError::A2ui("A2UI is not enabled for this agent".into())));
        let (role, mid, md) = input("ROLE_AGENT");
        let p = PartsInput { role: &role, message_id: &mid, task_id: None, task_start_id: None, a2ui: &md };
        assert_eq!(process_message_parts(&[json!({"text": "x"})], &p).unwrap()["messages"][0]["role"], "assistant");
    }

    #[test]
    fn roles_and_content() {
        let off = A2ui::new(false, false);
        let m = |v: Value| v.as_object().unwrap().clone();
        assert_eq!(role_for_message(&m(json!({"type": "human"}))), Some("ROLE_USER"));
        assert_eq!(role_for_message(&m(json!({"type": "AIMessageChunk"}))), Some("ROLE_AGENT"));
        assert_eq!(role_for_message(&m(json!({"type": "tool"}))), None);
        assert_eq!(role_for_message(&m(json!({"type": "chat", "role": "assistant"}))), Some("ROLE_AGENT"));
        assert_eq!(role_for_message(&m(json!({"type": "human", "role": "assistant"}))), None);
        assert_eq!(content_to_parts(&json!(["a", {"type": "text", "text": "b"}]), &off, Direction::Server).unwrap(), vec![json!({"kind": "text", "text": "ab"})]);
        let file = content_to_parts(&json!([{"type": "image", "base64": "aGk", "mime_type": "image/png"}]), &off, Direction::Server).unwrap();
        assert_eq!(file, vec![json!({"kind": "file", "file": {"bytes": "aGk=", "mimeType": "image/png"}})]);
        assert!(content_to_parts(&json!([{"type": "image", "base64": "!!"}]), &off, Direction::Server).is_err());
        let tool = m(json!({"type": "tool", "tool_call_id": "c1", "name": "add", "content": "3", "status": "success"}));
        assert_eq!(tool_result_data(&tool), Some(json!({"toolCallId": "c1", "content": "3", "name": "add", "status": "success"})));
    }

    #[test]
    fn history_and_response() {
        let off = A2ui::new(false, false);
        let msgs = vec![
            json!({"type": "human", "content": "hi", "id": "m1", "additional_kwargs": {"a2a": {"task_start_id": "s1"}}}),
            json!({"type": "ai", "content": "", "id": "a1", "tool_calls": [{"id": "c1"}]}),
            json!({"type": "tool", "content": "3", "tool_call_id": "c1", "name": "add", "id": "t1"}),
            json!({"type": "ai", "content": "done", "id": "a2"}),
        ];
        let by = HashMap::from([("s1".to_string(), "ctx:r1".to_string())]);
        let h = convert_messages(&msgs, "ctx:r1", "ctx", None, HistoryScope::Context, Some(&by), &off).unwrap();
        assert_eq!(h.len(), 3);
        assert_eq!(h[0]["role"], "ROLE_USER");
        assert_eq!(h[1]["parts"][0]["data"]["tool_results"][0]["toolCallId"], "c1");
        assert!(h.iter().all(|m| m["taskId"] == "ctx:r1"));
        let h = convert_messages(&msgs, "ctx:r1", "ctx", Some(1), HistoryScope::Context, Some(&by), &off).unwrap();
        assert_eq!(h[0]["messageId"], "a2");
        assert!(convert_messages(&msgs, "ctx:other", "ctx", None, HistoryScope::Task, Some(&by), &off).unwrap().is_empty());
        let mut result = Map::new();
        result.insert("messages".into(), Value::Array(msgs.clone()));
        assert_eq!(extract_response(&result, None, &off).unwrap(), vec![json!({"kind": "text", "text": "done"})]);
        let mut odd = Map::new();
        odd.insert("x".into(), json!("it's"));
        assert_eq!(extract_response(&odd, None, &off).unwrap()[0]["text"], "{'x': \"it's\"}");
    }

    #[test]
    fn a2ui_parts() {
        let ui = json!({"version": "v0.9", "deleteSurface": {"surfaceId": "s"}});
        let action = json!({"version": "v0.9", "action": {"name": "go", "surfaceId": "s", "sourceComponentId": "b", "timestamp": "2026-01-02T03:04:05Z", "context": {}}});
        let md: Map<String, Value> = serde_json::from_value(json!({"mimeType": "application/a2ui+json"})).unwrap();
        let on = A2ui { mime_type: "application/a2ui+json".into(), ..A2ui::new(true, true) };
        // client parts: enabled, active, valid
        let (role, mid, _) = input("ROLE_USER");
        let part = json!({"kind": "data", "data": action, "metadata": md});
        let parts_in = |a2ui: &A2ui, parts: &[Value]| process_message_parts(parts, &PartsInput { role: &role, message_id: &mid, task_id: None, task_start_id: None, a2ui });
        assert_eq!(parts_in(&A2ui::new(true, false), std::slice::from_ref(&part)), Err(PartsError::A2ui("The A2UI extension must be activated".into())));
        let out = parts_in(&on, &[json!({"text": "hi"}), part.clone()]).unwrap();
        assert_eq!(out["messages"][0]["content"], json!([{"type": "text", "text": "hi"}, {"type": "data", "data": action, "metadata": {"mimeType": "application/a2ui+json"}}]));
        assert_eq!(parts_in(&on, &[json!({"data": ui, "metadata": md})]), Err(PartsError::A2ui("Invalid A2UI client message".into())));
        let bad_md = A2ui { metadata: serde_json::from_value(json!({"a2uiClientDataModel": {"version": "v0.8"}})).unwrap(), ..on.clone() };
        assert_eq!(parts_in(&bad_md, &[json!({"text": "x"})]), Err(PartsError::A2ui("Invalid A2UI message metadata".into())));
        // agent output: negotiated blocks become parts, invalid ones fail (or are dropped in history)
        let content = json!([{"type": "text", "text": "a"}, {"type": "data", "data": [ui, ui], "metadata": {"mimeType": "application/json+a2ui"}}, {"type": "data", "data": {"x": 1}}]);
        let parts = content_to_parts(&content, &on, Direction::Server).unwrap();
        assert_eq!(parts, vec![json!({"kind": "text", "text": "a"}), json!({"kind": "data", "data": [ui, ui], "metadata": {"mimeType": "application/a2ui+json"}})]);
        assert_eq!(content_to_parts(&content, &A2ui::new(true, false), Direction::Server).unwrap(), vec![json!({"kind": "text", "text": "a"})]);
        let bad = json!([{"type": "data", "data": {"v": 1}, "metadata": {"mimeType": "application/json+a2ui"}}]);
        assert!(matches!(content_to_parts(&bad, &on, Direction::Server), Err(ConvErr::A2ui(_))));
        assert_eq!(content_to_parts(&bad, &on.dropping(), Direction::Server).unwrap(), Vec::<Value>::new());
        assert_eq!(on.parts_per_message(&json!([ui, ui]), &md, Direction::Server).unwrap().len(), 2);
    }

    #[test]
    fn run_messages() {
        let before = vec![json!({"id": "a"})];
        let rm = RunMessages::between(&before, vec![json!({"id": "a"}), json!({"id": "b", "type": "human"})]);
        assert_eq!(rm.added_from, Some(1));
        assert_eq!(rm.stamped("t")[1]["additional_kwargs"]["a2a"]["task_id"], "t");
        let rm = RunMessages::between(&[json!({"id": "a", "v": 1})], vec![json!({"id": "a", "v": 2}), json!({"id": "c"})]);
        assert_eq!(rm.added_from, Some(1));
        assert_eq!(RunMessages::between(&[json!({"x": 1})], vec![json!({"y": 1})]).added_from, None);
    }

    #[test]
    fn repr() {
        assert_eq!(py_repr(&json!({"a": [1, null, true], "b": "x'y\"z"})), "{'a': [1, None, True], 'b': 'x\\'y\"z'}");
    }
}
