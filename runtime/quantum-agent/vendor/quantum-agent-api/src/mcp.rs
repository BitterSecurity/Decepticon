//! `/mcp`: the server's assistants as MCP tools (`langgraph_api.api.mcp`), over the streamable
//! HTTP transport, stateless with JSON responses.
//!
//! - `POST /mcp` takes one JSON-RPC message. Without an `MCP-Protocol-Version` header, or with a
//!   handshake version (`2024-11-05` … `2025-11-25`): `initialize`, `notifications/*` (202, no
//!   body), `ping`, `tools/list` (one tool per assistant visible to the caller, 100 per page with
//!   a numeric `nextCursor`; the name is the assistant's with whitespace runs as `_` and other
//!   characters outside `[A-Za-z0-9_.-]` removed, the first assistant of a name wins;
//!   `inputSchema` is the graph's input schema with LangChain message lists simplified to a
//!   string), `tools/call` (a thread-less run of the assistant with the arguments as input and
//!   `context`; its output as JSON text, a failed run as an error result `"<error>: <message>"`,
//!   a run stopped at an interrupt as an error result with the pause notice and the interrupts).
//! - Any other version header is the per-request protocol `2026-07-28` (`mcp::_streamable_http_modern`):
//!   each request carries its version and client capabilities in `params._meta`, checked against
//!   the `MCP-Protocol-Version` / `Mcp-Method` / `Mcp-Name` headers (`-32020`), other versions are
//!   `-32022`; `server/discover`, `tools/list` and `tools/call` are served (results carry
//!   `resultType` and the server info in `_meta`), errors get HTTP statuses (400, 404 for
//!   `-32601`). An interrupted `tools/call` asks the client with `elicitation/create` requests
//!   (`input_required`) and resumes with its answers: [`crate::mcp_calls`],
//!   [`crate::mcp_elicitation`], [`crate::mcp_forms`].
//! - Unknown tools / bad cursors are `-32602`, unknown methods `-32601`.
//! - `GET`/`DELETE` → 405 `Allow: POST`; an `Origin` the CORS policy does not list (loopback
//!   origins always pass) → 403 `{"error": "Origin is not allowed"}`.
//! - Requests are authenticated like the API and run with the caller's permissions.

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use bytes::Bytes;
use serde_json::{Map, Value, json};

use crate::auth::ReqAuth;
use crate::mcp_calls::{CallParams, McpError, Policy, Tool};
use crate::model::Assistant;
use crate::state::App;

const PAGE: usize = 100;
const MAX_ASSISTANTS: usize = 1000;
/// `HANDSHAKE_PROTOCOL_VERSIONS` of the MCP SDK: the versions of the `initialize` handshake.
const HANDSHAKE_VERSIONS: [&str; 4] = ["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"];
/// `MODERN_PROTOCOL_VERSIONS`: the per-request envelope.
const MODERN_VERSIONS: [&str; 1] = ["2026-07-28"];
const VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";
const CAPABILITIES_KEY: &str = "io.modelcontextprotocol/clientCapabilities";
const CLIENT_INFO_KEY: &str = "io.modelcontextprotocol/clientInfo";
const SERVER_INFO_KEY: &str = "io.modelcontextprotocol/serverInfo";
const HEADER_MISMATCH: i64 = -32020;
const UNSUPPORTED_PROTOCOL_VERSION: i64 = -32022;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_BODY: &str = "Body must be a single JSON-RPC request or notification object";
/// Client request methods of the protocol, by whether `2026-07-28` has them.
const SPEC_METHODS_MODERN: [&str; 10] = [
    "completion/complete", "prompts/get", "prompts/list", "resources/list", "resources/read", "resources/templates/list", "server/discover", "subscriptions/listen",
    "tools/call", "tools/list",
];
const SPEC_METHODS_HANDSHAKE_ONLY: [&str; 5] = ["initialize", "logging/setLevel", "ping", "resources/subscribe", "resources/unsubscribe"];

pub fn routes() -> axum::Router<App> {
    axum::Router::new().route("/mcp", any(handle))
}

/// `OriginPolicy.allows`.
fn origin_allowed(app: &App, origin: Option<&str>) -> bool {
    let Some(origin) = origin else { return true };
    if let Some(c) = &app.http_cfg.cors {
        if c.allow_origins.iter().any(|o| o != "*" && o == origin) {
            return true;
        }
        if c.allow_origin_regex.as_deref().is_some_and(|re| crate::http::regex_full_match(re, origin)) {
            return true;
        }
    }
    let Ok(u) = url::Url::parse(origin) else { return false };
    matches!(u.scheme(), "http" | "https")
        && u.username().is_empty()
        && (u.path().is_empty() || u.path() == "/")
        && !origin.trim_end_matches('/').ends_with('/')
        && u.query().is_none()
        && matches!(u.host_str().map(|h| h.trim_matches(['[', ']'])), Some("localhost" | "127.0.0.1" | "::1"))
}

async fn handle(State(app): State<App>, who: ReqAuth, method: axum::http::Method, headers: HeaderMap, body: Bytes) -> Response {
    if !origin_allowed(&app, headers.get("origin").and_then(|v| v.to_str().ok())) {
        return (StatusCode::FORBIDDEN, axum::Json(json!({"error": "Origin is not allowed"}))).into_response();
    }
    if method != axum::http::Method::POST {
        return (StatusCode::METHOD_NOT_ALLOWED, [("allow", "POST")]).into_response();
    }
    // era routing on the version header: the handshake versions are the older transport
    let pv = headers.get("mcp-protocol-version").map(|v| v.as_bytes().iter().map(|b| *b as char).collect::<String>());
    if let Some(pv) = pv.filter(|v| !HANDSHAKE_VERSIONS.contains(&v.as_str())) {
        return modern(&app, &who, &headers, &pv, &body).await;
    }
    let msg: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return rpc_error_response(Value::Null, -32700, &format!("Parse error: {e}")),
    };
    let id = msg.get("id").cloned();
    let method = msg.get("method").and_then(Value::as_str).unwrap_or_default().to_string();
    let Some(id) = id else {
        // a notification (or a response): accepted
        return StatusCode::ACCEPTED.into_response();
    };
    let params = msg.get("params").cloned().unwrap_or(json!({}));
    let result = match method.as_str() {
        "initialize" => Ok(initialize(&params)),
        "ping" => Ok(json!({})),
        "tools/list" => list_tools(&app, &who, params.get("cursor").and_then(Value::as_str)).await.map_err(|(c, m)| McpError::new(c, m)),
        "tools/call" => call_tool_full(&app, &who, &headers, &params, None).await,
        other => {
            return axum::Json(json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "Method not found", "data": other}})).into_response();
        }
    };
    match result {
        Ok(r) => axum::Json(json!({"jsonrpc": "2.0", "id": id, "result": r})).into_response(),
        Err(e) => {
            let mut err = json!({"code": e.code, "message": e.message});
            if let Some(d) = e.data {
                err["data"] = d;
            }
            axum::Json(json!({"jsonrpc": "2.0", "id": id, "error": err})).into_response()
        }
    }
}

fn rpc_error_response(id: Value, code: i64, message: &str) -> Response {
    axum::Json(json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})).into_response()
}

fn initialize(params: &Value) -> Value {
    let asked = params.get("protocolVersion").and_then(Value::as_str).unwrap_or("");
    let version = if HANDSHAKE_VERSIONS.contains(&asked) { asked } else { HANDSHAKE_VERSIONS[HANDSHAKE_VERSIONS.len() - 1] };
    json!({
        "protocolVersion": version,
        "capabilities": {"tools": {"listChanged": false}},
        "serverInfo": {"name": "LangGraph", "version": env!("CARGO_PKG_VERSION")},
    })
}

/// `normalize_name`.
pub fn normalize_name(name: &str) -> String {
    let mut out = String::new();
    let mut ws = false;
    for c in name.trim().chars() {
        if c.is_whitespace() {
            if !ws {
                out.push('_');
            }
            ws = true;
            continue;
        }
        ws = false;
        if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.') {
            out.push(c);
        }
    }
    out.chars().take(128).collect()
}

/// Assistants visible to the caller, newest first (`assistants.search`).
async fn visible_assistants(app: &App, who: &ReqAuth, offset: usize, limit: usize) -> Result<Vec<Assistant>, (i64, String)> {
    let (auth, _) = app.authorize(who, "assistants", "search", json!({"limit": limit, "offset": offset})).await.map_err(|e| (-32602, e.detail))?;
    let q = crate::meta::AssistantQuery { auth, sort_by: "created_at".into(), desc: true, limit, offset, ..Default::default() };
    Ok(app.meta.assistant_search(&q).await.map_err(|e| (-32603, e.to_string()))?.0)
}

const LC_MESSAGES: [&str; 12] = [
    "AIMessage", "AIMessageChunk", "HumanMessage", "HumanMessageChunk", "ChatMessage", "ChatMessageChunk", "SystemMessage", "SystemMessageChunk", "FunctionMessage",
    "FunctionMessageChunk", "ToolMessage", "ToolMessageChunk",
];
const LC_SUPPORT: [&str; 6] = ["ToolCall", "ToolCallChunk", "InvalidToolCall", "UsageMetadata", "InputTokenDetails", "OutputTokenDetails"];

/// `simplify_mcp_schema_inplace`: message lists become a string (the user message).
fn simplify(schema: &mut Value) {
    let Some(defs) = schema.get_mut("$defs").and_then(Value::as_object_mut) else { return };
    if !defs.keys().any(|k| LC_MESSAGES.contains(&k.as_str())) {
        return;
    }
    for k in LC_MESSAGES.iter().chain(LC_SUPPORT.iter()) {
        defs.remove(*k);
    }
    if defs.is_empty() {
        schema.as_object_mut().expect("object").remove("$defs");
    }
    if let Some(props) = schema.get_mut("properties").and_then(Value::as_object_mut) {
        for (k, p) in props.iter_mut() {
            let refs_messages = p.get("type").and_then(Value::as_str) == Some("array")
                && p.get("items").and_then(|i| i.get("oneOf").or_else(|| i.get("anyOf"))).and_then(Value::as_array).is_some_and(|alts| {
                    alts.iter().any(|a| a.get("$ref").and_then(Value::as_str).and_then(|r| r.strip_prefix("#/$defs/")).is_some_and(|n| LC_MESSAGES.contains(&n)))
                });
            if refs_messages {
                let title = p.get("title").cloned().unwrap_or_else(|| json!(k));
                *p = json!({"type": "string", "title": title, "description": "The user message to send to the agent."});
            }
        }
    }
}

async fn list_tools(app: &App, who: &ReqAuth, cursor: Option<&str>) -> Result<Value, (i64, String)> {
    let offset = match cursor {
        None => 0,
        Some(c) if !c.is_empty() && c.len() <= 19 && c.bytes().all(|b| b.is_ascii_digit()) => c.parse::<usize>().map_err(|_| (-32602, "Invalid cursor".to_string()))?,
        Some(_) => return Err((-32602, "Invalid cursor".into())),
    };
    let assistants = visible_assistants(app, who, offset, PAGE).await?;
    let mut seen = std::collections::HashSet::new();
    let mut tools = Vec::new();
    for a in &assistants {
        let name = normalize_name(&a.name);
        if !seen.insert(name.clone()) {
            continue;
        }
        let Some(g) = app.graphs.get(&a.graph_id) else { continue };
        let mut schema = crate::api::assistants::input_schema(&g.graph, &a.graph_id);
        simplify(&mut schema);
        if let Value::Object(m) = &mut schema {
            m.entry("type").or_insert(json!("object"));
        }
        tools.push(json!({
            "name": name,
            "title": a.name,
            "description": a.description.clone().unwrap_or_else(|| format!("Tool based on the {} assistant", a.name)),
            "inputSchema": schema,
            "annotations": {"readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": true},
        }));
    }
    let mut out = Map::new();
    out.insert("tools".into(), Value::Array(tools));
    if assistants.len() == PAGE {
        out.insert("nextCursor".into(), json!((offset + PAGE).to_string()));
    }
    Ok(Value::Object(out))
}

/// `tools/call`: `envelope` is the newer protocol's `_meta` (the elicitation policy).
async fn call_tool_full(app: &App, who: &ReqAuth, headers: &HeaderMap, params: &Value, envelope: Option<&Map<String, Value>>) -> Result<Value, McpError> {
    let Some(p) = call_params(params) else { return Err(invalid_request_params()) };
    let matching: Vec<Assistant> =
        visible_assistants(app, who, 0, MAX_ASSISTANTS).await.map_err(|(c, m)| McpError::new(c, m))?.into_iter().filter(|a| normalize_name(&a.name) == p.name).collect();
    let assistant = match matching.as_slice() {
        [a] => a.clone(),
        [] => return Err(McpError::invalid_params(format!("Unknown tool: {}", p.name))),
        _ => return Err(McpError::invalid_params("Multiple tools found with the same name.")),
    };
    let policy = Policy::of(envelope.is_some(), envelope.and_then(|m| m.get(CAPABILITIES_KEY)));
    let tool = Tool { app, who, headers, assistant_id: assistant.assistant_id.clone() };
    Ok(tool.call(&policy, &p).await?.render(envelope.is_some()))
}

/// `Invalid request parameters` (a pydantic validation error of the request).
fn invalid_request_params() -> McpError {
    McpError { code: crate::mcp_calls::INVALID_PARAMS, message: "Invalid request parameters".into(), data: Some(json!("")) }
}

fn opt_obj(v: Option<&Value>) -> Option<Option<Map<String, Value>>> {
    match v {
        None | Some(Value::Null) => Some(None),
        Some(Value::Object(m)) => Some(Some(m.clone())),
        Some(_) => None,
    }
}

/// `ToolCallParams` of a `tools/call` request, or `None` if it does not validate.
fn call_params(params: &Value) -> Option<CallParams> {
    let m = params.as_object()?;
    let name = m.get("name")?.as_str()?.to_string();
    let arguments = opt_obj(m.get("arguments"))?;
    let context = opt_obj(m.get("context"))?;
    let request_state = match m.get("requestState") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => return None,
    };
    let answers = opt_obj(m.get("inputResponses"))?.unwrap_or_default();
    if !answers.values().all(|a| crate::mcp_elicitation::input_response(a).is_some()) {
        return None;
    }
    Some(CallParams { name, arguments, context, request_state, answers })
}

// ---------------------------------------------------------------------------- 2026-07-28

/// A JSON-RPC answer with the HTTP status of its error code (`ERROR_CODE_HTTP_STATUS`).
fn modern_reply(id: Value, r: Result<Value, McpError>) -> Response {
    match r {
        Ok(result) => axum::Json(json!({"jsonrpc": "2.0", "id": id, "result": result})).into_response(),
        Err(e) => {
            let status = match e.code {
                -32700 | -32600 | -32602 | HEADER_MISMATCH | crate::mcp_calls::MISSING_REQUIRED_CLIENT_CAPABILITY | UNSUPPORTED_PROTOCOL_VERSION => StatusCode::BAD_REQUEST,
                METHOD_NOT_FOUND => StatusCode::NOT_FOUND,
                _ => StatusCode::OK,
            };
            let mut err = Map::new();
            err.insert("code".into(), json!(e.code));
            err.insert("message".into(), json!(e.message));
            if let Some(d) = e.data {
                err.insert("data".into(), d);
            }
            (status, axum::Json(json!({"jsonrpc": "2.0", "id": id, "error": err}))).into_response()
        }
    }
}

fn unsupported_version(requested: &str) -> McpError {
    McpError {
        code: UNSUPPORTED_PROTOCOL_VERSION,
        message: "Unsupported protocol version".into(),
        data: Some(json!({"supported": MODERN_VERSIONS, "requested": requested})),
    }
}

/// `decode_header_value`: a `=?base64?…?=` value decoded (`None` if malformed).
fn decode_header_value(v: &str) -> Option<String> {
    use base64::Engine as _;
    let Some(payload) = v.strip_prefix("=?base64?").and_then(|r| r.strip_suffix("?=")) else { return Some(v.to_string()) };
    let decoded = base64::engine::general_purpose::STANDARD.decode(payload).ok()?;
    if base64::engine::general_purpose::STANDARD.encode(&decoded) != payload {
        return None;
    }
    String::from_utf8(decoded).ok()
}

fn header_str(headers: &HeaderMap, name: &str) -> Option<String> {
    headers.get(name).map(|v| v.as_bytes().iter().map(|b| *b as char).collect())
}

/// `classify_inbound_request`: the envelope of a request, checked against the routing headers.
fn classify(msg: &Map<String, Value>, headers: &HeaderMap) -> Result<Map<String, Value>, McpError> {
    let Some(meta) = msg.get("params").and_then(|p| p.get("_meta")).and_then(Value::as_object) else {
        return Err(McpError::invalid_params(format!(
            "params._meta must be an object carrying the required '{VERSION_KEY}' and '{CAPABILITIES_KEY}' envelope keys"
        )));
    };
    let missing: Vec<&str> = [VERSION_KEY, CAPABILITIES_KEY].into_iter().filter(|k| !meta.contains_key(*k)).collect();
    if !missing.is_empty() {
        return Err(McpError::invalid_params(format!("params._meta is missing the required envelope key(s): {}", missing.join(", "))));
    }
    let version = &meta[VERSION_KEY];
    if header_str(headers, "mcp-protocol-version").is_none_or(|h| version.as_str() != Some(h.as_str())) {
        return Err(McpError::new(HEADER_MISMATCH, "mcp-protocol-version header does not match the request envelope's protocol version"));
    }
    let method = msg.get("method");
    if header_str(headers, "mcp-method").as_deref() != method.and_then(Value::as_str) || method.is_some_and(|m| !m.is_string()) {
        return Err(McpError::new(HEADER_MISMATCH, "mcp-method header does not match the request body's method"));
    }
    let name_key = match method.and_then(Value::as_str) {
        Some("tools/call" | "prompts/get") => Some("name"),
        Some("resources/read") => Some("uri"),
        _ => None,
    };
    if let Some(k) = name_key
        && let Some(body_value) = msg.get("params").and_then(|p| p.get(k)).filter(|v| !v.is_null())
        && header_str(headers, "mcp-name").and_then(|h| decode_header_value(&h)).as_deref() != body_value.as_str()
    {
        return Err(McpError::new(HEADER_MISMATCH, format!("mcp-name header does not match the request body's '{k}' parameter")));
    }
    let Some(v) = version.as_str() else { return Err(McpError::invalid_params("the protocol-version envelope value must be a string")) };
    if !MODERN_VERSIONS.contains(&v) {
        return Err(unsupported_version(v));
    }
    Ok(meta.clone())
}

fn null_or_obj(v: Option<&Value>) -> bool {
    matches!(v, None | Some(Value::Null) | Some(Value::Object(_)))
}

fn null_or_str(v: Option<&Value>) -> bool {
    matches!(v, None | Some(Value::Null) | Some(Value::String(_)))
}

/// The request surface of `2026-07-28` (`validate_client_request`): the envelope and the params.
fn surface_valid(method: &str, params: &Map<String, Value>) -> bool {
    let Some(meta) = params.get("_meta").and_then(Value::as_object) else { return false };
    let caps_ok = meta.get(CAPABILITIES_KEY).and_then(Value::as_object).is_some_and(|c| {
        let sub = |k: &str, fields: &[&str]| match c.get(k) {
            None | Some(Value::Null) => true,
            Some(Value::Object(o)) => fields.iter().all(|f| null_or_obj(o.get(*f))),
            Some(_) => false,
        };
        let maps = |k: &str| match c.get(k) {
            None | Some(Value::Null) => true,
            Some(Value::Object(o)) => o.values().all(Value::is_object),
            Some(_) => false,
        };
        sub("elicitation", &["form", "url"]) && sub("sampling", &["context", "tools"]) && null_or_obj(c.get("roots")) && maps("experimental") && maps("extensions")
    });
    let info_ok = match meta.get(CLIENT_INFO_KEY) {
        None | Some(Value::Null) => true,
        Some(Value::Object(i)) => {
            i.get("name").is_some_and(Value::is_string)
                && i.get("version").is_some_and(Value::is_string)
                && ["title", "description", "websiteUrl"].iter().all(|k| null_or_str(i.get(*k)))
                && matches!(i.get("icons"), None | Some(Value::Null) | Some(Value::Array(_)))
        }
        Some(_) => false,
    };
    let level_ok = match meta.get("io.modelcontextprotocol/logLevel") {
        None | Some(Value::Null) => true,
        Some(Value::String(l)) => ["alert", "critical", "debug", "emergency", "error", "info", "notice", "warning"].contains(&l.as_str()),
        Some(_) => false,
    };
    let progress_ok = matches!(meta.get("progressToken"), None | Some(Value::Null) | Some(Value::String(_))) || meta.get("progressToken").is_some_and(|t| t.is_i64() || t.is_u64());
    if !(meta.get(VERSION_KEY).is_some_and(Value::is_string) && caps_ok && info_ok && level_ok && progress_ok) {
        return false;
    }
    match method {
        "tools/call" => call_params(&Value::Object(params.clone())).is_some(),
        "tools/list" | "prompts/list" | "resources/list" | "resources/templates/list" => null_or_str(params.get("cursor")),
        _ => true,
    }
}

/// `serverInfo` stamped into `_meta` and `resultType` (default `complete`).
fn modern_result(mut result: Value) -> Value {
    if let Value::Object(m) = &mut result {
        m.entry("resultType").or_insert(json!("complete"));
        m.insert("_meta".into(), json!({ SERVER_INFO_KEY: {"name": "LangGraph", "version": env!("CARGO_PKG_VERSION")} }));
    }
    result
}

/// One request of the per-request protocol (`handle_modern_request`).
async fn modern(app: &App, who: &ReqAuth, headers: &HeaderMap, version_header: &str, body: &Bytes) -> Response {
    if !header_str(headers, "content-type").is_some_and(|c| c.to_lowercase().starts_with("application/json")) {
        return (StatusCode::BAD_REQUEST, "Invalid Content-Type header").into_response();
    }
    let accept: Vec<String> = header_str(headers, "accept")
        .unwrap_or_default()
        .split(',')
        .map(|t| t.trim().split(';').next().unwrap_or_default().trim().to_lowercase())
        .collect();
    let wildcard = accept.iter().any(|t| t == "*/*");
    let has_json = wildcard || accept.iter().any(|t| t == "application/json" || t == "application/*");
    let has_sse = wildcard || accept.iter().any(|t| t == "text/event-stream" || t == "text/*");
    if !has_json {
        return StatusCode::NOT_ACCEPTABLE.into_response();
    }
    let decoded: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(_) => return modern_reply(Value::Null, Err(McpError::new(-32700, "Parse error"))),
    };
    let invalid_body = || modern_reply(Value::Null, Err(McpError::new(-32600, INVALID_BODY)));
    let Some(msg) = decoded.as_object() else { return invalid_body() };
    let envelope_ok = msg.get("jsonrpc").and_then(Value::as_str) == Some("2.0") && msg.get("method").is_some_and(Value::is_string) && null_or_obj(msg.get("params"));
    let Some(id) = msg.get("id").cloned() else {
        // a notification: acknowledged at a served version
        if !envelope_ok {
            return invalid_body();
        }
        if !MODERN_VERSIONS.contains(&version_header) {
            return modern_reply(Value::Null, Err(unsupported_version(version_header)));
        }
        return StatusCode::ACCEPTED.into_response();
    };
    if !envelope_ok || !(id.is_string() || id.is_i64() || id.is_u64()) {
        return invalid_body();
    }
    let method = msg["method"].as_str().unwrap_or_default().to_string();
    if method == "subscriptions/listen" && !has_sse {
        return StatusCode::NOT_ACCEPTABLE.into_response();
    }
    for name in ["mcp-protocol-version", "mcp-method", "mcp-name"] {
        if headers.get_all(name).iter().count() > 1 {
            return modern_reply(id, Err(McpError::new(HEADER_MISMATCH, format!("{name} header appears more than once"))));
        }
    }
    let meta = match classify(msg, headers) {
        Ok(m) => m,
        Err(e) => return modern_reply(id, Err(e)),
    };
    let params = msg.get("params").and_then(Value::as_object).cloned().unwrap_or_default();
    modern_reply(id, modern_dispatch(app, who, headers, &method, &params, &meta).await.map(modern_result))
}

async fn modern_dispatch(app: &App, who: &ReqAuth, headers: &HeaderMap, method: &str, params: &Map<String, Value>, meta: &Map<String, Value>) -> Result<Value, McpError> {
    let not_found = || McpError { code: METHOD_NOT_FOUND, message: "Method not found".into(), data: Some(json!(method)) };
    if SPEC_METHODS_HANDSHAKE_ONLY.contains(&method) {
        return Err(not_found());
    }
    if SPEC_METHODS_MODERN.contains(&method) && !surface_valid(method, params) {
        return Err(invalid_request_params());
    }
    match method {
        "server/discover" => Ok(json!({"supportedVersions": MODERN_VERSIONS, "capabilities": {"tools": {"listChanged": false}}, "ttlMs": 0, "cacheScope": "private"})),
        "tools/list" => {
            let mut r = list_tools(app, who, params.get("cursor").and_then(Value::as_str)).await.map_err(|(c, m)| McpError::new(c, m))?;
            if let Value::Object(m) = &mut r {
                m.insert("ttlMs".into(), json!(0));
                m.insert("cacheScope".into(), json!("private"));
            }
            Ok(r)
        }
        "tools/call" => call_tool_full(app, who, headers, &Value::Object(params.clone()), Some(meta)).await,
        _ => Err(not_found()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(normalize_name("  my  agent!v2 "), "my_agentv2");
        assert_eq!(normalize_name("a.b-c_d"), "a.b-c_d");
    }
}
