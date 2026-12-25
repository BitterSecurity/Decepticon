//! First `/dc/v1` server stage: list, attach, and transcript observe.

use std::sync::Arc;
use std::time::Duration;

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::get,
};
use serde::Deserialize;
use serde_json::{Value, json};

const MAX_BODY: usize = 1_048_576;
const SEARCH_LIMIT: u64 = 100;
const DEFAULT_EVENT_LIMIT: u64 = 40;
const MAX_EVENT_LIMIT: u64 = 100;

#[derive(Clone)]
struct DcState {
    client: reqwest::Client,
    upstream: String,
}

#[derive(Deserialize)]
struct ListQuery {
    limit: Option<u64>,
}

#[derive(Deserialize)]
struct ScopeQuery {
    engagement: Option<String>,
    workspace: Option<String>,
}

#[derive(Deserialize)]
struct EventQuery {
    engagement: Option<String>,
    workspace: Option<String>,
    after_index: Option<u64>,
    limit: Option<u64>,
}

type DcError = (StatusCode, Json<Value>);

/// Loopback URL of this process's LangGraph-compatible listener.
pub fn loopback_base() -> String {
    format!("http://127.0.0.1:{}", listen_port())
}

fn listen_port() -> u16 {
    let mut args = std::env::args();
    while let Some(arg) = args.next() {
        if arg == "--port"
            && let Some(port) = args.next().and_then(|value| value.parse().ok())
        {
            return port;
        }
        if let Some(port) = arg
            .strip_prefix("--port=")
            .and_then(|value| value.parse().ok())
        {
            return port;
        }
    }
    std::env::var("PORT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(2024)
}

/// Read-only `/dc/v1` routes that reuse the compatible thread API.
pub fn routes(upstream: String) -> Router {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    Router::new()
        .route("/dc/v1", get(contract))
        .route("/dc/v1/engagements", get(list_engagements))
        .route(
            "/dc/v1/engagements/{engagement}/sessions",
            get(list_sessions),
        )
        .route("/dc/v1/sessions/{session}", get(attach_session))
        .route("/dc/v1/sessions/{session}/events", get(observe_events))
        .with_state(Arc::new(DcState { client, upstream }))
}

async fn contract() -> Json<Value> {
    Json(json!({
        "contract": "dc/v1",
        "resources": ["engagement", "session", "attempt", "event"],
        "compatible_api": "langgraph",
        "default_path": false,
        "operations": ["list", "attach", "observe_transcript"],
    }))
}

async fn list_engagements(
    State(state): State<Arc<DcState>>,
    Query(query): Query<ListQuery>,
) -> Result<Json<Value>, DcError> {
    let limit = query.limit.unwrap_or(20).clamp(1, SEARCH_LIMIT);
    let threads = search_threads(&state, json!({"limit": SEARCH_LIMIT})).await?;
    let mut names = Vec::new();
    for thread in threads {
        if let Some(name) = metadata_str(&thread, "engagement_name")
            && !names.iter().any(|seen| seen == &name)
        {
            names.push(name);
        }
        if names.len() as u64 == limit {
            break;
        }
    }
    Ok(Json(json!({ "engagements": names })))
}

async fn list_sessions(
    State(state): State<Arc<DcState>>,
    Path(engagement): Path<String>,
    Query(query): Query<ScopeQuery>,
) -> Result<Json<Value>, DcError> {
    let workspace = required_scope(query.workspace.as_deref(), "workspace")?;
    let threads = search_threads(
        &state,
        json!({
            "metadata": {
                "engagement_name": engagement,
                "workspace_path": workspace,
            },
            "limit": SEARCH_LIMIT,
        }),
    )
    .await?;
    let sessions: Vec<Value> = threads
        .iter()
        .filter(|thread| scoped(thread, &engagement, workspace))
        .map(session_view)
        .collect();
    Ok(Json(json!({
        "engagement": engagement,
        "workspace": workspace,
        "sessions": sessions,
    })))
}

async fn attach_session(
    State(state): State<Arc<DcState>>,
    Path(session): Path<String>,
    Query(query): Query<ScopeQuery>,
) -> Result<Json<Value>, DcError> {
    let thread = bound_thread(&state, &session, &query).await?;
    Ok(Json(session_view(&thread)))
}

async fn observe_events(
    State(state): State<Arc<DcState>>,
    Path(session): Path<String>,
    Query(query): Query<EventQuery>,
) -> Result<Json<Value>, DcError> {
    let scope = ScopeQuery {
        engagement: query.engagement.clone(),
        workspace: query.workspace.clone(),
    };
    bound_thread(&state, &session, &scope).await?;
    let state_body = get_json(&state, &format!("/threads/{session}/state")).await?;
    let after = query.after_index.unwrap_or(0);
    let limit = query
        .limit
        .unwrap_or(DEFAULT_EVENT_LIMIT)
        .clamp(1, MAX_EVENT_LIMIT);
    Ok(Json(transcript_page(&session, &state_body, after, limit)))
}

async fn bound_thread(
    state: &DcState,
    session: &str,
    query: &ScopeQuery,
) -> Result<Value, DcError> {
    let engagement = required_scope(query.engagement.as_deref(), "engagement")?;
    let workspace = required_scope(query.workspace.as_deref(), "workspace")?;
    let thread = get_json(state, &format!("/threads/{session}")).await?;
    if thread.get("thread_id").and_then(Value::as_str) != Some(session) {
        return Err(not_found("session"));
    }
    if metadata_str(&thread, "engagement_name").is_none()
        || metadata_str(&thread, "workspace_path").is_none()
    {
        return Err(error(
            StatusCode::CONFLICT,
            "unbound session requires explicit adoption",
        ));
    }
    if !scoped(&thread, engagement, workspace) {
        return Err(not_found("session"));
    }
    Ok(thread)
}

async fn search_threads(state: &DcState, body: Value) -> Result<Vec<Value>, DcError> {
    let response = state
        .client
        .post(format!("{}/threads/search", state.upstream))
        .json(&body)
        .send()
        .await
        .map_err(|_| unavailable())?;
    read_json_array(response).await
}

async fn get_json(state: &DcState, path: &str) -> Result<Value, DcError> {
    let response = state
        .client
        .get(format!("{}{path}", state.upstream))
        .send()
        .await
        .map_err(|_| unavailable())?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Err(not_found("session"));
    }
    if !response.status().is_success() {
        return Err(unavailable());
    }
    let bytes = response.bytes().await.map_err(|_| unavailable())?;
    if bytes.len() > MAX_BODY {
        return Err(unavailable());
    }
    serde_json::from_slice(&bytes).map_err(|_| unavailable())
}

async fn read_json_array(response: reqwest::Response) -> Result<Vec<Value>, DcError> {
    if !response.status().is_success() {
        return Err(unavailable());
    }
    let bytes = response.bytes().await.map_err(|_| unavailable())?;
    if bytes.len() > MAX_BODY {
        return Err(unavailable());
    }
    serde_json::from_slice(&bytes).map_err(|_| unavailable())
}

fn transcript_page(session: &str, state: &Value, after: u64, limit: u64) -> Value {
    let messages = state
        .get("values")
        .and_then(|values| values.get("messages"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let start = usize::try_from(after).unwrap_or(usize::MAX);
    let window: Vec<Value> = messages
        .iter()
        .enumerate()
        .skip(start)
        .take(usize::try_from(limit).unwrap_or(0))
        .map(|(index, message)| event_view(index, message))
        .collect();
    let next_index = after.saturating_add(window.len() as u64);
    json!({
        "session": session,
        "after_index": after,
        "next_index": next_index,
        "events": window,
    })
}

fn event_view(index: usize, message: &Value) -> Value {
    json!({
        "index": index,
        "type": message.get("type").and_then(Value::as_str).unwrap_or("ai"),
        "content": message.get("content").cloned().unwrap_or(Value::Null),
        "tool_calls": message.get("tool_calls").cloned().unwrap_or(json!([])),
    })
}

fn session_view(thread: &Value) -> Value {
    json!({
        "session": thread.get("thread_id").cloned().unwrap_or(Value::Null),
        "engagement": metadata_str(thread, "engagement_name"),
        "workspace": metadata_str(thread, "workspace_path"),
        "role": metadata_str(thread, "assistantId")
            .or_else(|| metadata_str(thread, "assistant_id")),
        "status": thread.get("status").cloned().unwrap_or(Value::Null),
    })
}

fn scoped(thread: &Value, engagement: &str, workspace: &str) -> bool {
    metadata_str(thread, "engagement_name").as_deref() == Some(engagement)
        && metadata_str(thread, "workspace_path").as_deref() == Some(workspace)
}

fn metadata_str(thread: &Value, key: &str) -> Option<String> {
    thread
        .get("metadata")
        .and_then(|metadata| metadata.get(key))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn required_scope<'a>(value: Option<&'a str>, name: &str) -> Result<&'a str, DcError> {
    match value.map(str::trim).filter(|item| !item.is_empty()) {
        Some(item) => Ok(item),
        None => Err(error(
            StatusCode::BAD_REQUEST,
            &format!("missing {name} binding"),
        )),
    }
}

fn not_found(resource: &str) -> DcError {
    error(StatusCode::NOT_FOUND, &format!("{resource} not found"))
}

fn unavailable() -> DcError {
    error(StatusCode::BAD_GATEWAY, "compatible runtime is unavailable")
}

fn error(status: StatusCode, detail: &str) -> DcError {
    (status, Json(json!({ "detail": detail })))
}
