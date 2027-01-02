use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use super::McpError;
use super::auth::AuthVerifier;
use super::tools::McpServer;

#[derive(Clone)]
struct HttpState {
    server: Arc<McpServer>,
    auth: AuthVerifier,
}

pub(crate) async fn serve_stdio(server: Arc<McpServer>) -> Result<(), McpError> {
    let stdin = BufReader::new(tokio::io::stdin());
    let mut lines = stdin.lines();
    let mut stdout = tokio::io::stdout();
    while let Some(line) = lines
        .next_line()
        .await
        .map_err(|error| McpError::runtime(format!("stdin read failed: {error}")))?
    {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(response) = handle_line(&server, line).await {
            let encoded = serde_json::to_string(&response)
                .map_err(|error| McpError::runtime(format!("encode failed: {error}")))?;
            stdout
                .write_all(encoded.as_bytes())
                .await
                .map_err(|error| McpError::runtime(format!("stdout write failed: {error}")))?;
            stdout
                .write_all(b"\n")
                .await
                .map_err(|error| McpError::runtime(format!("stdout write failed: {error}")))?;
            stdout
                .flush()
                .await
                .map_err(|error| McpError::runtime(format!("stdout flush failed: {error}")))?;
        }
    }
    Ok(())
}

pub(crate) async fn serve_http(
    server: Arc<McpServer>,
    auth: AuthVerifier,
    host: &str,
    port: u16,
) -> Result<(), McpError> {
    let state = HttpState { server, auth };
    let app = Router::new()
        .route("/mcp", post(http_rpc).get(http_sse))
        .route("/", post(http_rpc))
        .with_state(state);
    let listener = tokio::net::TcpListener::bind((host, port))
        .await
        .map_err(|error| McpError::startup(format!("bind {host}:{port} failed: {error}")))?;
    axum::serve(listener, app)
        .await
        .map_err(|error| McpError::runtime(format!("streamable-http failed: {error}")))
}

async fn http_sse() -> impl IntoResponse {
    (StatusCode::METHOD_NOT_ALLOWED, "SSE is unused")
}

async fn http_rpc(
    State(state): State<HttpState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    let auth = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok());
    if !state.auth.authorize(auth).await {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "unauthorized"})),
        )
            .into_response();
    }
    match handle_value(&state.server, body).await {
        Some(response) => (StatusCode::OK, Json(response)).into_response(),
        None => StatusCode::ACCEPTED.into_response(),
    }
}

async fn handle_line(server: &McpServer, line: &str) -> Option<Value> {
    match serde_json::from_str::<Value>(line) {
        Ok(value) => handle_value(server, value).await,
        Err(error) => Some(json!({
            "jsonrpc": "2.0",
            "id": Value::Null,
            "error": { "code": -32700, "message": format!("parse error: {error}") }
        })),
    }
}

async fn handle_value(server: &McpServer, value: Value) -> Option<Value> {
    let method = value.get("method").and_then(Value::as_str).unwrap_or("");
    let id = value.get("id").cloned()?;
    let result = match method {
        "initialize" => Ok(json!({
            "protocolVersion": value
                .pointer("/params/protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or("2024-11-05"),
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "decepticon", "version": "0.0.0" }
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(server.list_tools()),
        "tools/call" => {
            let name = value
                .pointer("/params/name")
                .and_then(Value::as_str)
                .unwrap_or("");
            let arguments = value
                .pointer("/params/arguments")
                .cloned()
                .unwrap_or(json!({}));
            match server.call_tool(name, &arguments).await {
                Ok(payload) => Ok(tool_result(payload, false)),
                Err(error) => Ok(tool_result(json!({ "error": error }), true)),
            }
        }
        "notifications/initialized" | "notifications/cancelled" => return None,
        other => Err(format!("method not found: {other}")),
    };
    Some(match result {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err(message) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": message }
        }),
    })
}

fn tool_result(payload: Value, is_error: bool) -> Value {
    let text = if let Some(text) = payload.as_str() {
        text.to_owned()
    } else {
        payload.to_string()
    };
    json!({
        "content": [{ "type": "text", "text": text }],
        "structuredContent": payload,
        "isError": is_error
    })
}
