//! Quantum preview `/dc/v1` routes: list, prepare, start, attach, observe,
//! message, cancel, live `Last-Event-ID` recovery, and RoE approval.

pub mod roe;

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
const RUN_LIST_LIMIT: u64 = 100;

struct DcState {
    client: reqwest::Client,
    stream: reqwest::Client,
    upstream: String,
    roe: roe::RoeApprovals,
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
    resume: Option<Value>,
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
pub fn routes(upstream: String, roe: roe::RoeApprovals) -> Router {
    let client = http_client(Some(Duration::from_secs(5)));
    let stream = http_client(None);
    Router::new()
        .route("/dc/v1", get(contract))
        .route("/dc/v1/engagements", get(list_engagements).post(prepare))
        .route("/dc/v1/engagements/{engagement}", get(roe::status))
        .route("/dc/v1/engagements/{engagement}/roe", post(roe::propose))
        .route(
            "/dc/v1/engagements/{engagement}/roe/{version}",
            get(roe::read),
        )
        .route(
            "/dc/v1/engagements/{engagement}/roe/{version}/approval",
            post(roe::approve),
        )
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
            roe,
        }))
}

fn http_client(timeout: Option<Duration>) -> reqwest::Client {
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none());
    if let Some(timeout) = timeout {
        builder = builder.timeout(timeout);
    }
    builder = crate::api_auth::with_client_token(builder);
    builder.build().unwrap_or_else(|_| reqwest::Client::new())
}

async fn contract() -> Json<Value> {
    Json(json!({
        "contract": "dc/v1",
        "resources": ["engagement", "roe", "session", "attempt", "event"],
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
            "cancel",
            "roe_status",
            "roe_propose",
            "roe_read",
            "roe_approve"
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
    require_uuid(&session)?;
    let engagement = required_scope(query.engagement.as_deref(), "engagement")?;
    let workspace = required_scope(query.workspace.as_deref(), "workspace")?;
    let after = query.after_index.unwrap_or(0);
    let limit = query
        .limit
        .unwrap_or(DEFAULT_EVENT_LIMIT)
        .clamp(1, MAX_EVENT_LIMIT);
    // This projection authenticates the binding before reading the authoritative
    // messages channel. Never fall back to the unbounded /state response.
    let response = state
        .client
        .get(format!("{}/threads/{session}/transcript", state.upstream))
        .query(&[
            ("engagement", engagement.to_owned()),
            ("workspace", workspace.to_owned()),
            ("after_index", after.to_string()),
            ("limit", limit.to_string()),
        ])
        .send()
        .await
        .map_err(|_| unavailable())?;
    if response.status() == reqwest::StatusCode::NOT_IMPLEMENTED {
        return Err(error(
            StatusCode::BAD_GATEWAY,
            "compatible checkpointer does not support bounded transcript projection",
        ));
    }
    let page = read_json_value(response).await?;
    validate_transcript_page(&session, &page, after, limit)?;
    Ok(Json(page))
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
        require_uuid(session)?;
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
            bound_role(&thread, Some(role))?;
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
    require_uuid(&session)?;
    let thread = bound_thread(&state, &session, &query).await?;
    let role = bound_role(&thread, body.role.as_deref())?;
    let (engagement, workspace) = (query_engagement(&query)?, query_workspace(&query)?);
    state
        .roe
        .require_approved(engagement, workspace, &role)
        .await?;
    let run = create_run(
        &state,
        RunSpec {
            session: &session,
            role: &role,
            engagement,
            workspace,
            input: body.input.unwrap_or_else(|| json!({})),
            multitask: None,
            command: None,
            model: None,
        },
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
    require_uuid(&session)?;
    let thread = bound_thread(&state, &session, &query).await?;
    let role = bound_role(&thread, body.role.as_deref())?;
    let (input, command, model) = message_turn(&body)?;
    let (engagement, workspace) = (query_engagement(&query)?, query_workspace(&query)?);
    state
        .roe
        .require_approved(engagement, workspace, &role)
        .await?;
    let run = create_run(
        &state,
        RunSpec {
            session: &session,
            role: &role,
            engagement,
            workspace,
            input,
            multitask: Some("enqueue"),
            command,
            model,
        },
    )
    .await?;
    Ok(Json(attempt_view(&run)))
}

async fn cancel_attempt(
    State(state): State<Arc<DcState>>,
    Path(session): Path<String>,
    Query(query): Query<ScopeQuery>,
) -> Result<Json<Value>, DcError> {
    require_uuid(&session)?;
    bound_thread(&state, &session, &query).await?;
    let mut cancelled = None;
    for _ in 0..32 {
        let active = active_runs(&state, &session).await?;
        if active.is_empty() {
            break;
        }
        for run in active {
            let attempt = run
                .get("run_id")
                .and_then(Value::as_str)
                .ok_or_else(unavailable)?
                .to_owned();
            let response = state
                .client
                .post(format!(
                    "{}/threads/{session}/runs/{attempt}/cancel?wait=1",
                    state.upstream
                ))
                .send()
                .await
                .map_err(|_| unavailable())?;
            if response.status() == reqwest::StatusCode::NOT_FOUND {
                continue;
            }
            if !response.status().is_success() && response.status() != reqwest::StatusCode::ACCEPTED
            {
                return Err(upstream_status(response).await);
            }
            if cancelled.is_none() {
                cancelled = Some(attempt);
            }
        }
    }
    match cancelled {
        Some(attempt) => Ok(Json(json!({
            "session": session,
            "attempt": attempt,
            "cancelled": true,
        }))),
        None => Ok(Json(json!({
            "session": session,
            "attempt": Value::Null,
            "cancelled": false,
        }))),
    }
}

async fn observe_live(
    State(state): State<Arc<DcState>>,
    Path((session, attempt)): Path<(String, String)>,
    Query(query): Query<ScopeQuery>,
    headers: HeaderMap,
) -> Result<Response, DcError> {
    require_uuid(&session)?;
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
        return Err(upstream_status(upstream).await);
    }
    Ok(sse_proxy(upstream))
}

fn sse_proxy(upstream: reqwest::Response) -> Response {
    let stream = upstream
        .bytes_stream()
        .map(|chunk| chunk.map_err(|_| std::io::Error::other("upstream_event_stream_interrupted")));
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

async fn active_runs(state: &DcState, session: &str) -> Result<Vec<Value>, DcError> {
    let runs = get_json_array(
        state,
        &format!("/threads/{session}/runs?limit={RUN_LIST_LIMIT}"),
    )
    .await?;
    let mut active: Vec<Value> = runs
        .into_iter()
        .filter(|run| {
            matches!(
                run.get("status").and_then(Value::as_str),
                Some("pending" | "running")
            )
        })
        .collect();
    active.sort_by_key(|run| run.get("status").and_then(Value::as_str) != Some("running"));
    Ok(active)
}

struct RunSpec<'a> {
    session: &'a str,
    role: &'a str,
    engagement: &'a str,
    workspace: &'a str,
    input: Value,
    multitask: Option<&'a str>,
    command: Option<Value>,
    model: Option<&'a str>,
}

async fn create_run(state: &DcState, spec: RunSpec<'_>) -> Result<Value, DcError> {
    let mut body = json!({
        "assistant_id": spec.role,
        "input": spec.input,
        "stream_resumable": true,
        "config": {
            "configurable": {
                "engagement_name": spec.engagement,
                "workspace_path": spec.workspace,
            }
        }
    });
    if let Some(strategy) = spec.multitask {
        body["multitask_strategy"] = json!(strategy);
    }
    if let Some(command) = spec.command {
        body["command"] = command;
    }
    if let Some(model) = spec.model {
        body["config"]["configurable"]["model_override"] = json!(model);
    }
    post_json(state, &format!("/threads/{}/runs", spec.session), body).await
}

fn bound_role(thread: &Value, requested: Option<&str>) -> Result<String, DcError> {
    let bound = metadata_str(thread, "assistantId")
        .or_else(|| metadata_str(thread, "assistant_id"))
        .ok_or_else(|| error(StatusCode::BAD_REQUEST, "missing role binding"))?;
    if let Some(role) = requested.map(str::trim).filter(|item| !item.is_empty())
        && role != bound
    {
        return Err(error(
            StatusCode::CONFLICT,
            "session role does not match binding",
        ));
    }
    Ok(bound)
}

fn message_turn(body: &MessageBody) -> Result<(Value, Option<Value>, Option<&str>), DcError> {
    if let Some(resume) = body.resume.clone() {
        return Ok((json!({}), Some(json!({ "resume": resume })), None));
    }
    let message = required_scope(body.message.as_deref(), "message")?;
    let (model, content) = split_model(message);
    let messages = if content.is_empty() {
        json!([])
    } else {
        json!([{ "role": "user", "content": content }])
    };
    Ok((json!({ "messages": messages }), None, model))
}

fn split_model(message: &str) -> (Option<&str>, &str) {
    let trimmed = message.trim_start();
    let mut parts = trimmed.splitn(3, char::is_whitespace);
    match (parts.next(), parts.next(), parts.next()) {
        (Some(cmd), Some(model), rest)
            if cmd.eq_ignore_ascii_case("/model") && !model.is_empty() =>
        {
            (Some(model), rest.unwrap_or("").trim())
        }
        _ => (None, message),
    }
}

fn require_uuid(session: &str) -> Result<(), DcError> {
    uuid::Uuid::parse_str(session)
        .map(|_| ())
        .map_err(|_| error(StatusCode::BAD_REQUEST, "invalid session binding"))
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
    let status = response.status();
    let mut bytes = Vec::new();
    let mut chunks = response.bytes_stream();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(|_| unavailable())?;
        if chunk.len() > MAX_BODY - bytes.len() {
            return Err(error(
                StatusCode::BAD_GATEWAY,
                "compatible response exceeds byte limit",
            ));
        }
        bytes.extend_from_slice(&chunk);
    }
    if !status.is_success() {
        return Err(upstream_error(status, &bytes));
    }
    serde_json::from_slice(&bytes).map_err(|_| unavailable())
}

async fn read_json_array(response: reqwest::Response) -> Result<Vec<Value>, DcError> {
    let status = response.status();
    let bytes = response.bytes().await.map_err(|_| unavailable())?;
    if bytes.len() > MAX_BODY {
        return Err(unavailable());
    }
    if !status.is_success() {
        return Err(upstream_error(status, &bytes));
    }
    serde_json::from_slice(&bytes).map_err(|_| unavailable())
}

async fn upstream_status(response: reqwest::Response) -> DcError {
    let status = response.status();
    let bytes = response.bytes().await.unwrap_or_default();
    upstream_error(status, &bytes)
}

fn upstream_error(status: reqwest::StatusCode, bytes: &[u8]) -> DcError {
    if status.is_client_error() {
        let detail = serde_json::from_slice::<Value>(bytes)
            .ok()
            .and_then(|value| {
                value
                    .get("detail")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| "compatible request rejected".to_owned());
        let code = StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
        return error(code, &detail);
    }
    unavailable()
}

fn validate_transcript_page(
    session: &str,
    page: &Value,
    after: u64,
    limit: u64,
) -> Result<(), DcError> {
    let events = page
        .get("events")
        .and_then(Value::as_array)
        .ok_or_else(unavailable)?;
    if page.get("session").and_then(Value::as_str) != Some(session)
        || page.get("after_index").and_then(Value::as_u64) != Some(after)
        || events.len() as u64 > limit
        || page.get("next_index").and_then(Value::as_u64) != after.checked_add(events.len() as u64)
        || events.iter().enumerate().any(|(offset, event)| {
            event.get("index").and_then(Value::as_u64) != after.checked_add(offset as u64)
                || !event.get("type").is_some_and(Value::is_string)
                || event.get("content").is_none()
                || event.get("tool_calls").is_none()
        })
    {
        return Err(error(
            StatusCode::BAD_GATEWAY,
            "invalid authoritative transcript page",
        ));
    }
    Ok(())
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
