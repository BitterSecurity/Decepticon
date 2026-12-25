//! Quantum preview `/dc/v1` routes: list, prepare, start, attach, observe,
//! message, cancel, and live `Last-Event-ID` recovery.

use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::{
    Json, Router,
    body::Body,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::Response,
    routing::{get, post},
};
use futures::StreamExt;
use serde::Deserialize;
use serde_json::{Value, json};

const MAX_BODY: usize = 1_048_576;
const SEARCH_LIMIT: u64 = 100;
const DEFAULT_EVENT_LIMIT: u64 = 40;
const MAX_EVENT_LIMIT: u64 = 100;
const RUN_LIST_LIMIT: u64 = 20;

#[derive(Clone)]
struct DcState {
    client: reqwest::Client,
    stream: reqwest::Client,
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

#[derive(Deserialize)]
struct PrepareBody {
    engagement: Option<String>,
    workspace: Option<String>,
    role: Option<String>,
    session: Option<String>,
}

#[derive(Deserialize)]
struct StartBody {
    role: Option<String>,
    input: Option<Value>,
}

#[derive(Deserialize)]
struct MessageBody {
    message: Option<String>,
    role: Option<String>,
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

/// `/dc/v1` routes that reuse the compatible thread and run API.
pub fn routes(upstream: String) -> Router {
    let client = http_client(Some(Duration::from_secs(5)));
    let stream = http_client(None);
    Router::new()
        .route("/dc/v1", get(contract))
        .route("/dc/v1/engagements", get(list_engagements).post(prepare))
        .route(
            "/dc/v1/engagements/{engagement}/sessions",
            get(list_sessions),
        )
        .route("/dc/v1/sessions/{session}", get(attach_session))
        .route("/dc/v1/sessions/{session}/events", get(observe_events))
        .route("/dc/v1/sessions/{session}/attempts", post(start_attempt))
        .route(
            "/dc/v1/sessions/{session}/attempts/{attempt}/stream",
            get(observe_live),
        )
        .route("/dc/v1/sessions/{session}/messages", post(send_message))
        .route("/dc/v1/sessions/{session}/cancel", post(cancel_attempt))
        .with_state(Arc::new(DcState {
            client,
            stream,
            upstream,
        }))
}

fn http_client(timeout: Option<Duration>) -> reqwest::Client {
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none());
    if let Some(timeout) = timeout {
        builder = builder.timeout(timeout);
    }
    builder.build().unwrap_or_else(|_| reqwest::Client::new())
}

async fn contract() -> Json<Value> {
    Json(json!({
        "contract": "dc/v1",
        "resources": ["engagement", "session", "attempt", "event"],
        "compatible_api": "langgraph",
        "default_path": false,
        "operations": [
            "list",
            "prepare",
            "start",
            "attach",
            "observe_transcript",
            "observe_live",
            "message",
            "cancel"
        ],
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

async fn prepare(
    State(state): State<Arc<DcState>>,
    Json(body): Json<PrepareBody>,
) -> Result<Json<Value>, DcError> {
    let engagement = required_scope(body.engagement.as_deref(), "engagement")?;
    let workspace = required_scope(body.workspace.as_deref(), "workspace")?;
    let role = required_scope(body.role.as_deref(), "role")?;
    if let Some(session) = body
        .session
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        return reuse_prepared(&state, session, engagement, workspace, role).await;
    }
    let thread = post_json(
        &state,
        "/threads",
        json!({
            "metadata": {
                "engagement_name": engagement,
                "workspace_path": workspace,
                "assistantId": role,
            }
        }),
    )
    .await?;
    Ok(Json(session_view(&thread)))
}

async fn reuse_prepared(
    state: &DcState,
    session: &str,
    engagement: &str,
    workspace: &str,
    role: &str,
) -> Result<Json<Value>, DcError> {
    let query = ScopeQuery {
        engagement: Some(engagement.to_owned()),
        workspace: Some(workspace.to_owned()),
    };
    match get_json(state, &format!("/threads/{session}")).await {
        Ok(_) => {
            let thread = bound_thread(state, session, &query).await?;
            Ok(Json(session_view(&thread)))
        }
        Err((StatusCode::NOT_FOUND, _)) => {
            create_named_session(state, session, engagement, workspace, role).await
        }
        Err(error) => Err(error),
    }
}

async fn create_named_session(
    state: &DcState,
    session: &str,
    engagement: &str,
    workspace: &str,
    role: &str,
) -> Result<Json<Value>, DcError> {
    let thread = post_json(
        state,
        "/threads",
        json!({
            "thread_id": session,
            "metadata": {
                "engagement_name": engagement,
                "workspace_path": workspace,
                "assistantId": role,
            }
        }),
    )
    .await?;
    Ok(Json(session_view(&thread)))
}

async fn start_attempt(
    State(state): State<Arc<DcState>>,
    Path(session): Path<String>,
    Query(query): Query<ScopeQuery>,
    Json(body): Json<StartBody>,
) -> Result<Json<Value>, DcError> {
    let thread = bound_thread(&state, &session, &query).await?;
    let role = attempt_role(&thread, body.role.as_deref())?;
    let run = create_run(
        &state,
        &session,
        &role,
        query_engagement(&query)?,
        query_workspace(&query)?,
        body.input.unwrap_or_else(|| json!({})),
        None,
    )
    .await?;
    Ok(Json(attempt_view(&run)))
}

async fn send_message(
    State(state): State<Arc<DcState>>,
    Path(session): Path<String>,
    Query(query): Query<ScopeQuery>,
    Json(body): Json<MessageBody>,
) -> Result<Json<Value>, DcError> {
    let thread = bound_thread(&state, &session, &query).await?;
    let message = required_scope(body.message.as_deref(), "message")?;
    let role = attempt_role(&thread, body.role.as_deref())?;
    let run = create_run(
        &state,
        &session,
        &role,
        query_engagement(&query)?,
        query_workspace(&query)?,
        json!({ "messages": [{ "role": "user", "content": message }] }),
        Some("enqueue"),
    )
    .await?;
    Ok(Json(attempt_view(&run)))
}

async fn cancel_attempt(
    State(state): State<Arc<DcState>>,
    Path(session): Path<String>,
    Query(query): Query<ScopeQuery>,
) -> Result<Json<Value>, DcError> {
    bound_thread(&state, &session, &query).await?;
    let Some(run) = active_run(&state, &session).await? else {
        return Ok(Json(json!({
            "session": session,
            "attempt": Value::Null,
            "cancelled": false,
        })));
    };
    let attempt = run
        .get("run_id")
        .and_then(Value::as_str)
        .ok_or_else(unavailable)?;
    let response = state
        .client
        .post(format!(
            "{}/threads/{session}/runs/{attempt}/cancel",
            state.upstream
        ))
        .send()
        .await
        .map_err(|_| unavailable())?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(Json(json!({
            "session": session,
            "attempt": Value::Null,
            "cancelled": false,
        })));
    }
    if !response.status().is_success() && response.status() != reqwest::StatusCode::ACCEPTED {
        return Err(unavailable());
    }
    Ok(Json(json!({
        "session": session,
        "attempt": attempt,
        "cancelled": true,
    })))
}

async fn observe_live(
    State(state): State<Arc<DcState>>,
    Path((session, attempt)): Path<(String, String)>,
    Query(query): Query<ScopeQuery>,
    headers: HeaderMap,
) -> Result<Response, DcError> {
    bound_thread(&state, &session, &query).await?;
    bound_attempt(&state, &session, &attempt).await?;
    let mut request = state.stream.get(format!(
        "{}/threads/{session}/runs/{attempt}/stream?cancel_on_disconnect=0",
        state.upstream
    ));
    if let Some(cursor) = headers
        .get("last-event-id")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        request = request.header("Last-Event-ID", cursor);
    }
    let upstream = request.send().await.map_err(|_| unavailable())?;
    if upstream.status() == reqwest::StatusCode::NOT_FOUND {
        return Err(not_found("attempt"));
    }
    if !upstream.status().is_success() {
        return Err(unavailable());
    }
    Ok(sse_proxy(upstream))
}

fn sse_proxy(upstream: reqwest::Response) -> Response {
    let stream = upstream.bytes_stream().map(|chunk| match chunk {
        Ok(bytes) => Ok::<_, Infallible>(bytes),
        Err(_) => Ok(axum::body::Bytes::new()),
    });
    let mut response = Response::new(Body::from_stream(stream));
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("text/event-stream; charset=utf-8"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response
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

async fn bound_attempt(state: &DcState, session: &str, attempt: &str) -> Result<Value, DcError> {
    let run = match get_json(state, &format!("/threads/{session}/runs/{attempt}")).await {
        Ok(run) => run,
        Err((StatusCode::NOT_FOUND, _)) => return Err(not_found("attempt")),
        Err(error) => return Err(error),
    };
    if run.get("run_id").and_then(Value::as_str) != Some(attempt)
        || run.get("thread_id").and_then(Value::as_str) != Some(session)
    {
        return Err(not_found("attempt"));
    }
    Ok(run)
}

async fn active_run(state: &DcState, session: &str) -> Result<Option<Value>, DcError> {
    let runs = get_json_array(
        state,
        &format!("/threads/{session}/runs?limit={RUN_LIST_LIMIT}"),
    )
    .await?;
    Ok(runs.into_iter().find(|run| {
        matches!(
            run.get("status").and_then(Value::as_str),
            Some("pending" | "running")
        )
    }))
}

async fn create_run(
    state: &DcState,
    session: &str,
    role: &str,
    engagement: &str,
    workspace: &str,
    input: Value,
    multitask: Option<&str>,
) -> Result<Value, DcError> {
    let mut body = json!({
        "assistant_id": role,
        "input": input,
        "stream_resumable": true,
        "config": {
            "configurable": {
                "engagement_name": engagement,
                "workspace_path": workspace,
            }
        }
    });
    if let Some(strategy) = multitask {
        body["multitask_strategy"] = json!(strategy);
    }
    post_json(state, &format!("/threads/{session}/runs"), body).await
}

fn attempt_role(thread: &Value, requested: Option<&str>) -> Result<String, DcError> {
    if let Some(role) = requested.map(str::trim).filter(|item| !item.is_empty()) {
        return Ok(role.to_owned());
    }
    metadata_str(thread, "assistantId")
        .or_else(|| metadata_str(thread, "assistant_id"))
        .ok_or_else(|| error(StatusCode::BAD_REQUEST, "missing role binding"))
}

fn query_engagement(query: &ScopeQuery) -> Result<&str, DcError> {
    required_scope(query.engagement.as_deref(), "engagement")
}

fn query_workspace(query: &ScopeQuery) -> Result<&str, DcError> {
    required_scope(query.workspace.as_deref(), "workspace")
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
    read_json_value(response).await
}

async fn get_json_array(state: &DcState, path: &str) -> Result<Vec<Value>, DcError> {
    let response = state
        .client
        .get(format!("{}{path}", state.upstream))
        .send()
        .await
        .map_err(|_| unavailable())?;
    read_json_array(response).await
}

async fn post_json(state: &DcState, path: &str, body: Value) -> Result<Value, DcError> {
    let response = state
        .client
        .post(format!("{}{path}", state.upstream))
        .json(&body)
        .send()
        .await
        .map_err(|_| unavailable())?;
    read_json_value(response).await
}

async fn read_json_value(response: reqwest::Response) -> Result<Value, DcError> {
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

fn attempt_view(run: &Value) -> Value {
    json!({
        "session": run.get("thread_id").cloned().unwrap_or(Value::Null),
        "attempt": run.get("run_id").cloned().unwrap_or(Value::Null),
        "role": run.get("assistant_id").cloned().unwrap_or(Value::Null),
        "status": run.get("status").cloned().unwrap_or(Value::Null),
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
