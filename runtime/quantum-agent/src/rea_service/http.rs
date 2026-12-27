//! The routes, with the answers of the Starlette application.

use std::sync::Arc;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use quantum_agent_harness::prelude::Fail;
use serde_json::{Map, Value, json};
use tokio::sync::Mutex;

use super::session::Session;
use crate::python_json::loads_bytes;
use crate::python_object::error_text;
use crate::python_tool::{item, python_error, type_name};

type Shared = Arc<Mutex<Session>>;

/// The classes that `except (KeyError, TypeError, ValueError)` catches.
const REQUEST_ERRORS: [&str; 5] = [
    "KeyError",
    "TypeError",
    "ValueError",
    "JSONDecodeError",
    "UnicodeDecodeError",
];

pub(super) fn router(session: Shared) -> Router {
    Router::new()
        .route("/health", get(health).fallback(|| not_allowed("GET, HEAD")))
        .route("/find", post(find).fallback(|| not_allowed("POST")))
        .route("/call", post(call).fallback(|| not_allowed("POST")))
        .fallback(not_found)
        .layer(DefaultBodyLimit::disable())
        .with_state(session)
}

fn reply(status: StatusCode, body: &Value) -> Response {
    let headers = [(header::CONTENT_TYPE, "application/json")];
    (status, headers, body.to_string()).into_response()
}

async fn not_allowed(allowed: &'static str) -> Response {
    let headers = [(header::ALLOW, allowed)];
    (
        StatusCode::METHOD_NOT_ALLOWED,
        headers,
        "Method Not Allowed",
    )
        .into_response()
}

/// Sends `/find/` to `/find`, as Starlette does.
async fn not_found(uri: Uri, headers: HeaderMap) -> Response {
    let path = uri.path().trim_end_matches('/');
    let host = headers
        .get(header::HOST)
        .and_then(|host| host.to_str().ok());
    let (true, Some(host)) = (matches!(path, "/health" | "/find" | "/call"), host) else {
        return (StatusCode::NOT_FOUND, "Not Found").into_response();
    };
    let query = uri.query().map(|query| format!("?{query}"));
    let location = format!("http://{host}{path}{}", query.unwrap_or_default());
    let headers = [(header::LOCATION, location)];
    (StatusCode::TEMPORARY_REDIRECT, headers, Body::empty()).into_response()
}

async fn health() -> Response {
    let body = json!({"ready": true, "backend": "rea", "provider": "ghidra"});
    reply(StatusCode::OK, &body)
}

/// Runs `work` to its end even when the caller hangs up, because a call that
/// stops halfway would leave REA and the session with different binaries.
async fn answer(
    failure: &str,
    work: impl Future<Output = Result<Value, Fail>> + Send + 'static,
) -> Response {
    match tokio::spawn(work).await {
        Ok(Ok(body)) if body["isError"] == true => reply(StatusCode::UNPROCESSABLE_ENTITY, &body),
        Ok(Ok(body)) => reply(StatusCode::OK, &body),
        Ok(Err(error)) if REQUEST_ERRORS.contains(&error.kind()) => {
            let body = json!({"error": error_text(&error)});
            reply(StatusCode::BAD_REQUEST, &body)
        }
        _ => reply(StatusCode::SERVICE_UNAVAILABLE, &json!({"error": failure})),
    }
}

/// The JSON object of a request, or the error of Python's `body["binary_path"]`.
fn request_body(body: &[u8]) -> Result<Map<String, Value>, Fail> {
    let message = match loads_bytes(body)? {
        Value::Object(map) => return Ok(map),
        Value::Array(_) => "list indices must be integers or slices, not str".into(),
        Value::String(_) => "string indices must be integers, not 'str'".into(),
        other => format!("'{}' object is not subscriptable", type_name(&other)),
    };
    Err(python_error("TypeError", message))
}

/// A Python `int`, which a boolean also is. Numbers beyond 128 bits are clamped.
fn integer(value: Option<&Value>, default: i128) -> Option<i128> {
    let text = match value {
        None => return Some(default),
        Some(Value::Bool(value)) => return Some((*value).into()),
        Some(Value::Number(number)) => number.to_string(),
        Some(_) => return None,
    };
    let digits = text.strip_prefix('-').unwrap_or(&text);
    let whole = digits.bytes().all(|byte| byte.is_ascii_digit());
    let limit = if digits.len() < text.len() {
        i128::MIN
    } else {
        i128::MAX
    };
    whole.then(|| text.parse().unwrap_or(limit))
}

struct Search {
    path: String,
    query: String,
    cursor: i128,
    limit: i128,
}

fn read_search(body: &[u8]) -> Result<Search, Fail> {
    let body = request_body(body)?;
    let path = item(&body, "binary_path")?.as_str();
    let query = body.get("query").map_or(Some(""), Value::as_str);
    let cursor = integer(body.get("cursor"), 0).filter(|cursor| *cursor >= 0);
    let limit = integer(body.get("limit"), 20).filter(|limit| (1..=100).contains(limit));
    match (path, query, cursor, limit) {
        (Some(path), Some(query), Some(cursor), Some(limit)) => Ok(Search {
            path: path.into(),
            query: query.into(),
            cursor,
            limit,
        }),
        _ => Err(python_error("ValueError", "Invalid REA search request")),
    }
}

async fn find(State(session): State<Shared>, body: Bytes) -> Response {
    answer("REA search failed", async move {
        let search = read_search(&body)?;
        let mut session = session.lock().await;
        session
            .find(&search.path, &search.query, search.cursor, search.limit)
            .await
    })
    .await
}

fn read_call(body: &[u8]) -> Result<(String, String, Map<String, Value>), Fail> {
    let body = request_body(body)?;
    let path = item(&body, "binary_path")?.as_str();
    let name = item(&body, "name")?.as_str();
    let arguments = match body.get("arguments") {
        None => Some(Map::new()),
        Some(arguments) => arguments.as_object().cloned(),
    };
    match (path, name, arguments) {
        (Some(path), Some(name), Some(arguments)) => Ok((path.into(), name.into(), arguments)),
        _ => Err(python_error("ValueError", "Invalid REA call request")),
    }
}

async fn call(State(session): State<Shared>, body: Bytes) -> Response {
    answer("REA call or Evidence persistence failed", async move {
        let (path, name, arguments) = read_call(&body)?;
        session.lock().await.call(&path, &name, arguments).await
    })
    .await
}
