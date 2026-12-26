//! `/threads/{id}/runs/*` and stateless `/runs/*`: create, wait, stream (SSE), join, cancel.

use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures::StreamExt;
use serde_json::{Value, json};

use super::{as_answer, body_valid, body_valid_value, json_with, no_content, ok, py_int, validate_uuid};
use crate::error::{ApiError, ApiResult};
use crate::meta::{DbError, During};
use crate::model::{Run, RunStatus};
use crate::runs::{DISCONNECT_REASON, RunHandle, RunRequest, SseEvent, bulk_cancel_reason, cancel_run, cancel_reason, create_run};
use crate::state::{App, ReqAuth};

fn run_url(thread_id: &str, run_id: &str) -> String {
    format!("/threads/{thread_id}/runs/{run_id}")
}

/// Upstream's `sse.json_to_sse` frame, lines ended with CRLF.
pub(crate) fn sse_frame(ev: &SseEvent, with_id: bool) -> Bytes {
    let data = crate::jsonfmt::dumps(&ev.data);
    if with_id {
        Bytes::from(format!("event: {}\r\ndata: {}\r\nid: {}\r\n\r\n", ev.event, data, ev.id))
    } else {
        Bytes::from(format!("event: {}\r\ndata: {}\r\n\r\n", ev.event, data))
    }
}

/// One `error` event, then the end: how upstream's join answers a stream it cannot serve.
pub(crate) fn stream_failed(message: &str) -> Response {
    let ev = SseEvent { id: String::new(), event: "error".into(), data: json!({"error": "HTTPException", "message": message}), resumable: false };
    let mut r = Response::new(Body::from(sse_frame(&ev, false)));
    sse_headers(&mut r);
    r
}

/// Cancels its run when dropped before the run finished (`on_disconnect="cancel"`,
/// `cancel_on_disconnect=true`): the response body is dropped when the client goes away.
struct DisconnectGuard {
    app: App,
    handle: Arc<RunHandle>,
    cancel: bool,
}

impl Drop for DisconnectGuard {
    fn drop(&mut self) {
        if !self.cancel || self.handle.is_done() {
            return;
        }
        let (app, run_id) = (self.app.clone(), self.handle.run_id.clone());
        tracing::info!(run_id = %run_id, "stream client disconnected; cancelling run");
        tokio::spawn(async move {
            if let Some(r) = app.meta.run_get(&run_id).await.ok().flatten().filter(|r| r.status.is_active()) {
                cancel_run(&app, &r, "interrupt", DISCONNECT_REASON).await;
            }
        });
    }
}

pub(crate) fn sse_headers(r: &mut Response) {
    let hd = r.headers_mut();
    hd.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/event-stream; charset=utf-8"));
    hd.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    hd.insert("x-accel-buffering", HeaderValue::from_static("no"));
}

/// Which events a join with `stream_mode=…` passes (`_run_stream_mode_matches`): all without a
/// filter; the run's `error` always ("a run's error is its outcome, not a selectable mode, so no
/// filter drops it"); else those whose mode is listed, any `messages…` event when `messages` or
/// `messages-tuple` is, and namespaced ones (`mode|ns`) whose base mode is.
fn mode_matches(event: &str, modes: &[String]) -> bool {
    if modes.is_empty() || event == "error" {
        return true;
    }
    let listed = |m: &str| modes.iter().any(|x| x == m);
    if listed(event) {
        return true;
    }
    if (listed("messages") || listed("messages-tuple")) && event.starts_with("messages") {
        return true;
    }
    event.split_once('|').is_some_and(|(base, _)| listed(base))
}

/// An SSE response over a run's events from index `from`.
fn sse_response(app: &App, h: &Arc<RunHandle>, from: usize, modes: Vec<String>, location: String, cancel_on_disconnect: bool) -> Response {
    let guard = DisconnectGuard { app: app.clone(), handle: h.clone(), cancel: cancel_on_disconnect };
    let with_id = h.resumable;
    let stream = h.subscribe(from).filter(move |ev| futures::future::ready(mode_matches(&ev.event, &modes))).map(move |ev| {
        let _keep = &guard;
        Ok::<Bytes, Infallible>(sse_frame(&ev, with_id))
    });
    let mut r = Response::new(Body::from_stream(stream));
    sse_headers(&mut r);
    let hd = r.headers_mut();
    if let Ok(v) = HeaderValue::from_str(&location) {
        hd.insert(header::LOCATION, v);
    }
    if let Ok(v) = HeaderValue::from_str(&run_url(&h.thread_id, &h.run_id)) {
        hd.insert(header::CONTENT_LOCATION, v);
    }
    r
}

/// The run's output with the join `Location` headers. A run handed off while waited on (its
/// attempt failed on a database outage and another instance took it over, or it was
/// requeued, or drained by this server's shutdown) is followed to where it ends, as upstream's
/// join waits on the run, not on one attempt.
async fn joined(app: &App, h: &RunHandle) -> ApiResult<Response> {
    let out = run_output(app, h).await?;
    let url = run_url(&h.thread_id, &h.run_id);
    Ok(json_with(StatusCode::OK, out, &[("location", format!("{url}/join")), ("content-location", url)]))
}

/// The output of a run created on this instance, wherever it executes (`/wait`, `/join`, A2A,
/// MCP tools): on the split mode's API instance (it executes no runs, its handle never ends)
/// from the shared log once a worker finished the run; a run handed off while waited on is
/// followed to where it ends; otherwise its handle's. Never `null` for lack of an output:
/// the thread's state answers then, as upstream's join falls back to it.
pub(crate) async fn run_output(app: &App, h: &RunHandle) -> ApiResult<Value> {
    if let Some(cl) = api_only(app) {
        return match remote_output_of(app, &cl, &h.run_id, h.take_early()).await {
            Some(out) => Ok(out),
            None => thread_output(app, &h.thread_id).await,
        };
    }
    let out = h.wait_output().await;
    if h.released() {
        return followed_output(app, &h.thread_id, &h.run_id).await;
    }
    Ok(out)
}

/// The output of a run not executed by a handle here: from the shared log once it finishes on
/// another instance; a run whose log is gone (older, or from before a restart) or without a
/// shared log: its thread's state ([`thread_output`]). A run drained by this server's shutdown
/// is followed too, as upstream's wait follows the run until its process exits (the client
/// then reconnects to the `Location`); without a shared log it continues only in the next
/// process, so the waiter gets 503, not the thread's state from before the run.
async fn followed_output(app: &App, thread_id: &str, run_id: &str) -> ApiResult<Value> {
    if let Some(c) = app.cluster.clone() {
        if let Some(out) = remote_output(app, &c, run_id).await {
            return Ok(out);
        }
    } else if app.shutting_down() {
        return Err(ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "Server is shutting down; the run continues after the restart"));
    }
    thread_output(app, thread_id).await
}

pub(crate) fn run_request(app: &App, who: &ReqAuth, headers: &HeaderMap, body: &Bytes, schema: &str) -> ApiResult<RunRequest> {
    Ok(RunRequest::from(body_valid(body, schema)?, who.clone(), app.http_cfg.configurable_headers(headers)))
}

async fn create_impl(app: &App, thread_id: Option<&str>, req: RunRequest) -> ApiResult<Response> {
    let c = create_run(app, thread_id, req).await?;
    Ok(json_with(StatusCode::OK, as_answer(app, c.run.to_json()), &[("content-location", run_url(&c.run.thread_id, &c.run.run_id))]))
}

/// The split mode's API instance (`N_JOBS_PER_WORKER=0`, upstream's API pods with
/// `queue.enabled`) executes no runs: a run it creates is executed by a worker, so `wait` and
/// `stream` follow it in the shared log, as `/join` does for another instance's run.
fn api_only(app: &App) -> Option<Arc<dyn crate::cluster::Cluster>> {
    app.cluster.clone().filter(|_| app.workers_max == 0)
}

async fn wait_impl(app: &App, thread_id: Option<&str>, req: RunRequest) -> ApiResult<Response> {
    let c = create_run(app, thread_id, req).await?;
    joined(app, &c.handle).await
}

async fn stream_impl(app: &App, thread_id: Option<&str>, req: RunRequest) -> ApiResult<Response> {
    let cancel = req.cancel_on_disconnect();
    // an API-only instance follows the run from its notices: subscribed before the run exists,
    // so none of them is missed (as upstream subscribes to the run's channel before creating it)
    let notices = api_only(app).map(|cl| cl.subscribe());
    let c = create_run(app, thread_id, req).await?;
    let loc = format!("{}/stream", run_url(&c.run.thread_id, &c.run.run_id));
    if let (Some(cl), Some(rx)) = (api_only(app), notices) {
        // every event of the new run (the worker has not claimed it yet); ids on a resumable
        // run's, as on a run streamed where it executes
        let resumable = c.handle.resumable;
        let stream = remote_stream(app.clone(), cl, rx, c.run.run_id.clone(), None, Vec::new(), true, resumable, false)
            .map(move |ev| Ok::<Bytes, Infallible>(sse_frame(&ev, resumable)));
        let mut r = Response::new(Body::from_stream(stream));
        sse_headers(&mut r);
        if let Ok(v) = HeaderValue::from_str(&loc) {
            r.headers_mut().insert(header::CONTENT_LOCATION, v);
        }
        return Ok(r);
    }
    Ok(sse_response(app, &c.handle, 0, Vec::new(), loc, cancel))
}

pub async fn create(State(app): State<App>, who: ReqAuth, headers: HeaderMap, Path(id): Path<String>, body: Bytes) -> ApiResult<Response> {
    create_impl(&app, Some(&id), run_request(&app, &who, &headers, &body, "RunCreateStateful")?).await
}

pub async fn create_stateless(State(app): State<App>, who: ReqAuth, headers: HeaderMap, body: Bytes) -> ApiResult<Response> {
    create_impl(&app, None, run_request(&app, &who, &headers, &body, "RunCreateStateless")?).await
}

pub async fn wait(State(app): State<App>, who: ReqAuth, headers: HeaderMap, Path(id): Path<String>, body: Bytes) -> ApiResult<Response> {
    wait_impl(&app, Some(&id), run_request(&app, &who, &headers, &body, "RunCreateStreamingStateful")?).await
}

pub async fn wait_stateless(State(app): State<App>, who: ReqAuth, headers: HeaderMap, body: Bytes) -> ApiResult<Response> {
    wait_impl(&app, None, run_request(&app, &who, &headers, &body, "RunCreateStreamingStateless")?).await
}

pub async fn stream(State(app): State<App>, who: ReqAuth, headers: HeaderMap, Path(id): Path<String>, body: Bytes) -> ApiResult<Response> {
    stream_impl(&app, Some(&id), run_request(&app, &who, &headers, &body, "RunCreateStreamingStateful")?).await
}

pub async fn stream_stateless(State(app): State<App>, who: ReqAuth, headers: HeaderMap, body: Bytes) -> ApiResult<Response> {
    stream_impl(&app, None, run_request(&app, &who, &headers, &body, "RunCreateStreamingStateless")?).await
}

/// `POST /runs/batch`: several stateless runs.
pub async fn batch(State(app): State<App>, who: ReqAuth, headers: HeaderMap, body: Bytes) -> ApiResult<Response> {
    let Value::Array(items) = body_valid_value(&body, "RunBatchCreate")? else { unreachable!("RunBatchCreate requires an array") };
    let hdrs = app.http_cfg.configurable_headers(&headers);
    let mut out = Vec::new();
    for it in items {
        let body = it.as_object().cloned().unwrap_or_default();
        let c = create_run(&app, None, RunRequest::from(body, who.clone(), hdrs.clone())).await?;
        out.push(as_answer(&app, c.run.to_json()));
    }
    Ok(ok(Value::Array(out)))
}

async fn run_of(app: &App, thread_id: &str, run_id: &str) -> ApiResult<Option<Run>> {
    Ok(app.meta.run_of_thread(thread_id, run_id).await?)
}

/// The run if the request may `action` its thread (custom auth filter on the thread: a thread
/// filtered out is `Thread with ID … not found`, as the reference's `check_run_stream_auth`).
async fn authorized_run(app: &App, who: &ReqAuth, thread_id: &str, run_id: &str, action: &str, extra: Value) -> ApiResult<Option<Run>> {
    let mut value = json!({"thread_id": thread_id, "run_id": run_id});
    if let (Value::Object(m), Value::Object(e)) = (&mut value, extra) {
        m.extend(e);
    }
    let (filter, _) = app.authorize(who, "threads", action, value).await?;
    super::threads::hidden_by_filter(app, thread_id, filter.as_ref()).await?;
    run_of(app, thread_id, run_id).await
}

pub async fn list(State(app): State<App>, who: ReqAuth, Path(id): Path<String>, Query(q): Query<HashMap<String, String>>) -> ApiResult<Response> {
    validate_uuid(&id, "thread")?;
    // the id as stored, from any spelling upstream's `UUID()` takes
    let id = uuid::Uuid::parse_str(&id).map_or(id, |u| u.to_string());
    // upstream's `int(...)` of each; its Postgres runtime's core takes them as unsigned 64-bit
    let int = |k: &str, default: i128| q.get(k).map_or(Ok((default, default.to_string())), |v| py_int(v)).map_err(ApiError::bad_request);
    let (limit, offset) = (int("limit", 10)?, int("offset", 0)?);
    if app.meta.is_postgres_runtime()
        && let Some((_, n)) = [&limit, &offset].into_iter().find(|(n, _)| u64::try_from(*n).is_err())
    {
        return Err(ApiError::bad_request(format!("Value out of range: {n}")));
    }
    let (limit, offset) = (limit.0, offset.0);
    let (filter, _) = app.authorize(&who, "threads", "search", json!({"thread_id": id})).await?;
    if let Some(f) = &filter
        && !app.meta.thread_get(&id).await?.is_some_and(|t| crate::auth::filter_matches(&t.metadata, f))
    {
        return Ok(ok(json!([])));
    }
    let (limit, offset) = (usize::try_from(limit).unwrap_or(10), usize::try_from(offset).unwrap_or(0));
    let status = q.get("status").and_then(|s| RunStatus::parse(s));
    // the thread read with the runs, as upstream's `Threads.get` beside the search: a missing
    // thread is a 404, an unreadable one fails the search
    let runs = app.meta.thread_runs(&id).await.during(|| "failed to search runs".into())?;
    let Some(runs) = runs else { return Err(app.thread_missing(&id)) };
    let rows: Vec<Value> = runs
        .into_iter()
        .rev()
        .filter(|r| status.is_none_or(|s| r.status == s))
        .skip(offset)
        .take(limit)
        .map(|r| as_answer(&app, r.to_json()))
        .collect();
    Ok(ok(Value::Array(rows)))
}

fn run_missing(app: &App, run_id: &str, dev_error: ApiError) -> ApiError {
    app.worded(dev_error, || format!("run {run_id} not found"))
}

pub async fn get_one(State(app): State<App>, who: ReqAuth, Path((id, run_id)): Path<(String, String)>) -> ApiResult<Response> {
    let r = authorized_run(&app, &who, &id, &run_id, "read", json!({})).await?;
    match r {
        Some(r) => Ok(ok(as_answer(&app, r.to_json()))),
        None if app.meta.thread_get(&id).await?.is_none() => Err(app.thread_missing(&id)),
        None => Err(run_missing(&app, &run_id, ApiError::not_found_generic())),
    }
}

pub async fn delete(State(app): State<App>, who: ReqAuth, Path((id, run_id)): Path<(String, String)>) -> ApiResult<Response> {
    let r = authorized_run(&app, &who, &id, &run_id, "delete", json!({})).await?.ok_or_else(|| run_missing(&app, &run_id, ApiError::not_found_generic()))?;
    if r.status.is_active() {
        cancel_run(&app, &r, "interrupt", "run deleted").await;
    }
    if !app.meta.run_delete_with_checkpoints(&app.saver, &id, &run_id).await? {
        app.saver.delete_for_runs(std::slice::from_ref(&run_id)).await.map_err(|e| DbError::from(e).during(|| format!("failed to delete checkpoint data for run {run_id}")))?;
        app.meta.run_delete(&run_id).await.during(|| format!("failed to delete run {run_id} from database"))?;
    }
    app.runs.forget(&run_id);
    Ok(no_content())
}

fn q_true(q: &HashMap<String, String>, k: &str) -> bool {
    matches!(q.get(k).map(|v| v.to_ascii_lowercase()).as_deref(), Some("1" | "true" | "yes"))
}

pub async fn cancel(
    State(app): State<App>,
    who: ReqAuth,
    Path((id, run_id)): Path<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult<Response> {
    let wait = q_true(&q, "wait");
    let action = q.get("action").cloned().unwrap_or_else(|| "interrupt".into());
    let extra = json!({"action": action, "metadata": {"run_ids": [run_id], "status": null}});
    let Some(r) = authorized_run(&app, &who, &id, &run_id, "update", extra).await.map_err(|e| e.as_failure_of(|| CANCEL_LOOKUP_FAILED.into()))? else {
        return Err(app.worded(ApiError::not_found("No runs found to cancel."), || "no matching runs to cancel".into()));
    };
    if !r.status.is_active() {
        return Err(app.worded(ApiError::not_found(NOT_CANCELABLE), || "some runs were not found or not cancelable".into()));
    }
    cancel_run(&app, &r, &action, &cancel_reason(&action)).await;
    // a run held by another instance is followed through the shared log
    if wait && (app.runs.handle(&run_id).is_some() || app.cluster.is_some()) {
        return join_any(&app, &id, &run_id).await;
    }
    Ok(StatusCode::ACCEPTED.into_response())
}

const NOT_CANCELABLE: &str = "No matching runs to cancel. Please verify the thread ID and run IDs are correct, and the runs haven't been deleted or completed.";

/// The reference's answer when the runs to cancel cannot be read (its core's `Runs.Cancel`).
const CANCEL_LOOKUP_FAILED: &str = "failed to get run and thread IDs when canceling runs";

/// `POST /runs/cancel`: cancel the given runs, or every run of a thread / with a status.
pub async fn cancel_many(State(app): State<App>, who: ReqAuth, Query(q): Query<HashMap<String, String>>, body: Bytes) -> ApiResult<Response> {
    let b = body_valid(&body, "RunsCancel")?;
    let (thread_id, status) = (b.get("thread_id").and_then(Value::as_str).map(String::from), b.get("status").and_then(Value::as_str));
    let mut run_ids = super::str_list(b.get("run_ids")).unwrap_or_default();
    match status {
        Some(_) if thread_id.as_deref().is_some_and(|t| !t.is_empty()) || !run_ids.is_empty() => {
            return Err(ApiError::unprocessable(
                "When providing a 'status', 'thread_id' and 'run_ids' must be omitted. The 'status' parameter cancels all runs with the given status, regardless of thread or run ID.",
            ));
        }
        Some(_) => {}
        None => {
            validate_uuid(thread_id.as_deref().unwrap_or_default(), "thread")?;
            for id in &run_ids {
                validate_uuid(id, "run")?;
            }
        }
    }
    // the ids as stored, from any spelling upstream's `UUID()` takes
    let canonical = |id: &str| uuid::Uuid::parse_str(id).map_or_else(|_| id.to_string(), |u| u.to_string());
    let thread_id = thread_id.map(|t| canonical(&t));
    run_ids = run_ids.iter().map(|r| canonical(r)).collect();
    let action = q.get("action").map(String::as_str).filter(|a| matches!(*a, "interrupt" | "rollback")).unwrap_or("interrupt").to_string();
    let value = json!({"thread_id": b.get("thread_id"), "action": action, "metadata": {"run_ids": b.get("run_ids"), "status": b.get("status")}});
    let (filter, _) = app.authorize(&who, "threads", "update", value).await?;
    // upstream's Postgres runtime has nothing to do for an empty list
    if status.is_none() && run_ids.is_empty() && app.meta.is_postgres_runtime() {
        return Ok(no_content());
    }
    let mut targets: Vec<Run> = Vec::new();
    match (status, thread_id.as_deref()) {
        (Some(st), _) => {
            for r in app.meta.run_list_active().await.during(|| CANCEL_LOOKUP_FAILED.into())? {
                if st == "all" || r.status.as_str() == st {
                    targets.push(r);
                }
            }
        }
        (None, Some(tid)) => {
            for r in app.meta.run_list(tid).await.during(|| CANCEL_LOOKUP_FAILED.into())? {
                if run_ids.contains(&r.run_id) {
                    targets.push(r);
                }
            }
        }
        (None, None) => {}
    }
    if let Some(f) = &filter {
        let mut visible = Vec::new();
        for r in targets {
            if app.meta.thread_get(&r.thread_id).await?.is_some_and(|t| crate::auth::filter_matches(&t.metadata, f)) {
                visible.push(r);
            }
        }
        targets = visible;
    }
    if targets.is_empty() {
        return Err(app.worded(ApiError::not_found("No runs found to cancel."), || "no matching runs to cancel".into()));
    }
    let active: Vec<&Run> = targets.iter().filter(|r| r.status.is_active()).collect();
    if active.is_empty() {
        return Err(app.worded(ApiError::not_found(NOT_CANCELABLE), || "some runs were not found or not cancelable".into()));
    }
    for r in active {
        cancel_run(&app, r, &action, &bulk_cancel_reason(&action)).await;
    }
    Ok(no_content())
}

pub async fn join(State(app): State<App>, who: ReqAuth, Path((id, run_id)): Path<(String, String)>) -> ApiResult<Response> {
    let Some(run) = authorized_run(&app, &who, &id, &run_id, "read", json!({})).await? else {
        return Err(run_missing(&app, &run_id, ApiError::not_found_generic()));
    };
    // upstream's Postgres runtime answers a run that already ended from its thread's record
    if !run.status.is_active() && app.meta.is_postgres_runtime() {
        let url = run_url(&id, &run_id);
        let out = thread_output(&app, &id).await.map_err(|e| e.as_failure_of(|| format!("failed to get run {run_id} from database")))?;
        return Ok(json_with(StatusCode::OK, out, &[("location", format!("{url}/join")), ("content-location", url)]));
    }
    join_any(&app, &id, &run_id).await
}

/// The run's output once it ended, wherever it executes (`/join`, `cancel?wait=1`).
async fn join_any(app: &App, id: &str, run_id: &str) -> ApiResult<Response> {
    match app.runs.handle(run_id) {
        Some(h) => joined(app, &h).await,
        None => {
            // a run executed by another instance: its output from the shared log
            if let Some(c) = app.cluster.clone()
                && let Some(out) = remote_output(app, &c, run_id).await
            {
                let url = run_url(id, run_id);
                return Ok(json_with(StatusCode::OK, out, &[("location", format!("{url}/join")), ("content-location", url)]));
            }
            // a run whose log is gone (older, or from before a restart): the thread's values
            Ok(ok(thread_output(app, id).await?))
        }
    }
}

/// Upstream's `StreamMode` (`langgraph_api.schema`).
const STREAM_MODES: [&str; 11] = ["values", "messages", "updates", "events", "debug", "tasks", "checkpoints", "custom", "messages-tuple", "tools", "lifecycle"];

/// Upstream's `parse_stream_mode_param` for a run stream's `stream_mode`, without the values
/// that are not a `StreamMode` (the production server drops them).
fn run_stream_modes(uri: &axum::http::Uri) -> Vec<String> {
    let mut out = Vec::new();
    for (k, v) in url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes()) {
        if k != "stream_mode" {
            continue;
        }
        let items = match serde_json::from_str::<Value>(&v) {
            Ok(Value::Array(a)) if v.starts_with('[') => a,
            _ => vec![Value::String(v.into_owned())],
        };
        out.extend(items.into_iter().filter_map(|m| m.as_str().filter(|m| STREAM_MODES.contains(m)).map(String::from)));
    }
    out
}

/// `GET /threads/{id}/runs/{run_id}/stream`: live events from the moment of joining; with
/// `Last-Event-ID` a resumable run's events after that id first. A missing run, or another
/// thread's, ends the stream with an `error` event, as upstream's join.
pub async fn join_stream(
    State(app): State<App>,
    who: ReqAuth,
    Path((id, run_id)): Path<(String, String)>,
    headers: HeaderMap,
    uri: axum::http::Uri,
) -> ApiResult<Response> {
    super::validate_uuid(&id, "thread")?;
    super::validate_uuid(&run_id, "run")?;
    let found = authorized_run(&app, &who, &id, &run_id, "read", json!({})).await;
    let q: HashMap<String, String> = url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes()).into_owned().collect();
    let cancel = q_true(&q, "cancel_on_disconnect");
    let modes = run_stream_modes(&uri);
    let loc = match uri.query() {
        Some(q) if !q.is_empty() => format!("{}?{q}", uri.path()),
        _ => uri.path().to_string(),
    };
    let located = |mut r: Response| {
        for (k, v) in [(header::LOCATION, loc.clone()), (header::CONTENT_LOCATION, run_url(&id, &run_id))] {
            if let Ok(v) = HeaderValue::from_str(&v) {
                r.headers_mut().insert(k, v);
            }
        }
        r
    };
    let failed = |message: &str| located(stream_failed(message));
    let last = match headers.get("last-event-id").map(|v| v.to_str()) {
        None | Some(Ok("")) => None,
        Some(v) => match v.ok().and_then(crate::runs::resume_key) {
            Some(k) => Some(k),
            None => return Ok(failed("500: failed to replay cached events")),
        },
    };
    // upstream's join reports a failed status check in the stream
    let found = match found {
        Err(e) if e.db && e.status == StatusCode::INTERNAL_SERVER_ERROR => return Ok(failed("500: status check failed")),
        r => r?,
    };
    let Some(run) = found else {
        return Ok(failed(&format!("404: Run with ID '{run_id}' not found. Please verify the ID is correct and the run hasn't been deleted or expired.")));
    };
    let Some(h) = app.runs.handle(&run_id) else {
        // a run of another instance: from the shared log
        if let Some(c) = app.cluster.clone() {
            let resumable = run.kwargs.get("resumable").and_then(Value::as_bool).unwrap_or(false);
            // a finished resumable run replays what its log holds: its events are written before
            // its status is recorded, its output marker may still be on its way
            if run.status.is_active() || (last.is_some() && resumable) {
                let rx = c.subscribe();
                let stream = remote_stream(app.clone(), c, rx, run_id.clone(), last.filter(|_| resumable), modes, false, resumable, !run.status.is_active())
                    .map(move |ev| Ok::<Bytes, Infallible>(sse_frame(&ev, resumable)));
                let mut r = Response::new(Body::from_stream(stream));
                sse_headers(&mut r);
                return Ok(located(r));
            }
        }
        // nothing left to stream
        let mut r = Response::new(Body::empty());
        sse_headers(&mut r);
        return Ok(located(r));
    };
    // without `Last-Event-ID` the stream starts at the moment of joining (the reference's
    // `restore_messages` replays nothing then); a resumable run replays the events after the id
    let from = match last {
        Some(l) if h.resumable => h.index_after(l),
        _ => h.len(),
    };
    Ok(sse_response(&app, &h, from, modes, loc, cancel))
}

/// The output of a run executing on another instance, once it finished (`None` when no notice
/// or log gave it: the run already finished, or its end was missed; the thread's state answers
/// then, as upstream's join falls back to it).
async fn remote_output(app: &App, c: &Arc<dyn crate::cluster::Cluster>, run_id: &str) -> Option<Value> {
    remote_output_of(app, c, run_id, None).await
}

/// How long a waiter that saw a run finish waits for its output: the worker records the run's
/// status first and publishes its end right after (`runs.rs` `execute_run`), so the end usually
/// follows within milliseconds; past this (the log's backend is down) the thread's state
/// answers, as upstream's join falls back to it.
const OUTPUT_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

/// [`remote_output`]; `early`: a subscription taken before the run was created (by the request
/// that created it, on an API-only instance), so no notice of the run was missed: its end's
/// notice is in it or still to come even if the run is already seen finished. A run seen active
/// and then finished waits [`OUTPUT_GRACE`] for its end; a run already finished when first looked
/// at does not wait.
/// The Redis log keeps no output: the end's notice carries it, as upstream's waiters take the
/// run's last values from its channel; when that end may have been missed (a gap in the notices
/// since the run's last one) nothing is left to wait for, and the run's thread answers at once.
async fn remote_output_of(app: &App, c: &Arc<dyn crate::cluster::Cluster>, run_id: &str, early: Option<tokio::sync::broadcast::Receiver<crate::cluster::Notice>>) -> Option<Value> {
    let mut seen_active = early.is_some();
    let mut rx = early.unwrap_or_else(|| c.subscribe());
    let mut missed = false;
    let end_only_notified = c.announces_end();
    let mut until = None;
    // whether to read the run's status this round: at first and after a quiet wait or a gap in
    // the notices ([`next_run_notice`]). A notice of the run means it is still being logged (its
    // end, once written, is announced too), so only its output is read then — not the run's
    // record on every batch of its events.
    let mut ask = true;
    // whether its output may be logged: not after a notice that says it is not yet (the
    // Redis log's notices tell; without that, every round reads it)
    let mut maybe_out = true;
    let quiet = quiet(c.as_ref());
    loop {
        if maybe_out && let Some(out) = c.read_output(run_id).await {
            return Some(out);
        }
        if let Some(until) = until {
            // finished, its output on its way
            if tokio::time::Instant::now() >= until {
                return None;
            }
            maybe_out = true;
            tokio::select! {
                n = next_run_notice(&mut rx, run_id, quiet, &mut missed) => match n {
                    Some(n) if n.done == Some(true) => return n.output,
                    _ if missed && end_only_notified => return None,
                    n => maybe_out = n.is_none_or(|n| n.done != Some(false)),
                },
                _ = tokio::time::sleep_until(until) => {}
            }
            continue;
        }
        if ask {
            maybe_out = true;
            if app.meta.run_get(run_id).await.map_or(true, |r| r.is_some_and(|r| r.status.is_active())) {
                seen_active = true;
            } else {
                // finished: its output is logged after its status, it may still be on its way
                if !seen_active || (missed && end_only_notified) {
                    return c.read_output(run_id).await;
                }
                until = Some(tokio::time::Instant::now() + OUTPUT_GRACE);
                continue;
            }
        }
        match next_run_notice(&mut rx, run_id, quiet, &mut missed).await {
            None => ask = true,
            Some(n) if n.done == Some(true) => return n.output,
            Some(n) => {
                ask = false;
                maybe_out = n.done != Some(false);
            }
        }
    }
}

/// A finished run's output from its thread (upstream's `_thread_values_fallback`, for a join
/// without the run's output): the error of a thread that ended in one, the interrupts of an
/// interrupted thread, its values, `{}` without any (or without the thread: a stateless run's
/// is deleted with it) — never `null`.
async fn thread_output(app: &App, thread_id: &str) -> ApiResult<Value> {
    let Some(t) = app.meta.thread_get(thread_id).await? else { return Ok(json!({})) };
    if t.status == crate::model::ThreadStatus::Error
        && let Some(e) = t.error
    {
        return Ok(json!({ "__error__": e }));
    }
    if t.status == crate::model::ThreadStatus::Interrupted
        && let Some(Value::Object(m)) = &t.interrupts
    {
        let all: Vec<Value> = m.values().filter_map(Value::as_array).flatten().cloned().collect();
        if !all.is_empty() {
            return Ok(json!({ "__interrupt__": all }));
        }
    }
    Ok(match t.values {
        Some(v) if v.as_object().is_none_or(|m| !m.is_empty()) && !v.is_null() => v,
        _ => json!({}),
    })
}

/// How long a follower of a run on another instance waits for its next notice before it checks
/// the log and the run's record itself. The Postgres log's notices do not say whether the run
/// ended: 500 ms, the reference's check. The Redis log's announce it, and a gap in them
/// (`lgs_resync`, a lag) is checked at once, so the check is only for an end no notice announces
/// (the run's record deleted, its executor gone before it published the end): [`END_CHECK`].
fn quiet(c: &dyn crate::cluster::Cluster) -> std::time::Duration {
    if c.announces_end() { END_CHECK } else { std::time::Duration::from_millis(500) }
}

/// Upstream's API reads a followed run's record after 5 s without a message on its channel
/// (observed on the reference server version 0.18.3: one read per quiet
/// 5 s, none while events come every 3 s).
const END_CHECK: std::time::Duration = std::time::Duration::from_secs(5);

/// A shared-log notification about a run, as [`next_run_notice`] reads it.
struct RunNotice {
    /// Whether the run ended, when the notice says (the Redis log's).
    done: Option<bool>,
    /// The ended run's output, which the Redis log's end notice carries (it stores none).
    output: Option<Value>,
    carried: Option<Arc<crate::cluster::Carried>>,
}

/// Wait for a shared-log notification about `run_id` (`Some`), or `quiet` (`None`; also at once
/// when notices may have been missed, a lagged receiver or a new subscription (`lgs_resync`), and
/// none of the run's came after). `missed`: set at such a gap, cleared by a notice of the run.
async fn next_run_notice(rx: &mut tokio::sync::broadcast::Receiver<crate::cluster::Notice>, run_id: &str, quiet: std::time::Duration, missed: &mut bool) -> Option<RunNotice> {
    use tokio::sync::broadcast::error::{RecvError, TryRecvError};
    let wait = async {
        // after a gap (`lgs_resync`, a lag) the notices already queued come first: they were sent
        // after it, and a non-resumable run's events are only in them; none of the run queued:
        // check now
        let mut gap = false;
        loop {
            let n = if gap {
                match rx.try_recv() {
                    Ok(n) => n,
                    Err(TryRecvError::Lagged(_)) => continue,
                    Err(_) => return None,
                }
            } else {
                match rx.recv().await {
                    Ok(n) => n,
                    Err(RecvError::Lagged(_)) => {
                        gap = true;
                        *missed = true;
                        continue;
                    }
                    Err(RecvError::Closed) => std::future::pending().await,
                }
            };
            if n.channel == "lgs_stream" && n.payload.get("run_id").and_then(Value::as_str) == Some(run_id) {
                *missed = false;
                let mut n = n;
                let done = n.payload.get("done").and_then(Value::as_bool);
                let output = n.payload.get_mut("output").map(Value::take).filter(|o| !o.is_null());
                return Some(RunNotice { done, output, carried: n.carried });
            }
            if n.channel == "lgs_resync" {
                gap = true;
                *missed = true;
            }
        }
    };
    tokio::select! {
        n = wait => n,
        _ = tokio::time::sleep(quiet) => None,
    }
}

struct Remote {
    app: App,
    c: Arc<dyn crate::cluster::Cluster>,
    run_id: String,
    /// How far the log is read; `None` until the first read places it at the log's current end.
    cursor: Option<crate::cluster::Cursor>,
    last: Option<(i64, i64)>,
    buf: std::collections::VecDeque<Arc<SseEvent>>,
    rx: tokio::sync::broadcast::Receiver<crate::cluster::Notice>,
    modes: Vec<String>,
    /// Whether the run's record is read when the log has nothing new: not after a notice that
    /// says its output is not logged yet (its executor is still writing it; the output, once
    /// logged, is announced too), as [`remote_output_of`].
    ask: bool,
    /// The next round reads the log without waiting for a notice: at first, and after a quiet
    /// wait or a notice whose entries do not follow the cursor. Otherwise a notice comes first
    /// (one is published after every write of the run's events, so a read right after a read
    /// that found events finds nothing more).
    read: bool,
    /// Whether the run's events are in the log ([`Cluster::logs`](crate::cluster::Cluster::logs)):
    /// otherwise only its notices carry them, and the log is never read for them.
    logged: bool,
    /// The run ended (its end read or announced, or before the stream started): the log read on
    /// to its end has its last events, no notice follows.
    ended: bool,
    finished: bool,
}

impl Remote {
    /// Queue the events this stream shows: after `last` (a resume), of its modes.
    fn show(&mut self, evs: Vec<crate::cluster::LoggedEvent>) {
        for (_, ev) in evs {
            if self.last.is_some_and(|l| crate::runs::id_key(&ev.id).is_none_or(|k| k <= l)) {
                continue;
            }
            if mode_matches(&ev.event, &self.modes) {
                self.buf.push_back(ev);
            }
        }
    }
}

/// A run's events from the shared log: from the current point, or (resumable, `last_key`) after
/// that [`crate::runs::resume_key`]; until the run finishes. `rx`: the notices, subscribed before
/// the point the stream starts from.
/// `from_start`: every event of the run (a run just created here for a worker to execute, its
/// notices subscribed before it was created: they carry all of them). `ended`: the run had
/// finished when the stream started (a resume): the log is read to its end, no notice follows.
#[allow(clippy::too_many_arguments)]
fn remote_stream(
    app: App,
    c: Arc<dyn crate::cluster::Cluster>,
    rx: tokio::sync::broadcast::Receiver<crate::cluster::Notice>,
    run_id: String,
    last_key: Option<(i64, i64)>,
    modes: Vec<String>,
    from_start: bool,
    resumable: bool,
    ended: bool,
) -> impl futures::Stream<Item = Arc<SseEvent>> + Send {
    let logged = c.logs(resumable);
    // not logged: no place in the log to keep
    let cursor = (last_key.is_some() || from_start || !logged).then(crate::cluster::Cursor::start);
    // a run just created here is pending, and its first events come with notices: nothing to read
    // or ask first
    let st = Remote { app, c, run_id, cursor, last: last_key, buf: Default::default(), rx, modes, ask: !from_start, read: !from_start, logged, ended, finished: false };
    futures::stream::unfold(st, |mut st| async move {
        loop {
            if let Some(ev) = st.buf.pop_front() {
                return Some((ev, st));
            }
            if st.finished {
                return None;
            }
            if !st.read {
                st.read = true;
                if let Some(n) = next_run_notice(&mut st.rx, &st.run_id, quiet(st.c.as_ref()), &mut false).await {
                    st.ask = n.done != Some(false);
                    st.ended |= n.done == Some(true);
                    // the events it carries, when they follow what this stream has: no read
                    if let (Some(carried), Some(cursor)) = (&n.carried, &mut st.cursor)
                        && let Some(evs) = st.c.take_carried(carried, cursor)
                    {
                        st.show(evs);
                        // its end is written after its events: the run is complete here
                        st.finished = n.done == Some(true);
                        st.read = false;
                        continue;
                    }
                } else {
                    st.ask = true;
                }
            }
            if !st.logged {
                // nothing to read but whether it ended (its output, its record)
                if st.c.read_output(&st.run_id).await.is_some()
                    || (st.ask && !st.app.meta.run_get(&st.run_id).await.map_or(true, |r| r.is_some_and(|r| r.status.is_active())))
                {
                    st.finished = true;
                    continue;
                }
                st.read = false;
                continue;
            }
            let cursor = match &mut st.cursor {
                Some(c) => c,
                slot @ None => slot.insert(crate::cluster::Cursor::after(st.c.head().await)),
            };
            let Ok((evs, done)) = read_run(st.c.as_ref(), &st.run_id, cursor).await else {
                st.read = false;
                continue;
            };
            st.ended |= done.is_some();
            if !evs.is_empty() {
                st.show(evs);
                st.read = st.ended;
                continue;
            }
            if st.ended || (st.ask && !st.app.meta.run_get(&st.run_id).await.map_or(true, |r| r.is_some_and(|r| r.status.is_active()))) {
                // one more read for events written just before the end
                let Ok((evs, _)) = read_run(st.c.as_ref(), &st.run_id, cursor).await else {
                    st.read = false;
                    continue;
                };
                st.show(evs);
                st.finished = true;
                continue;
            }
            st.read = false;
        }
    })
}

async fn read_run(c: &dyn crate::cluster::Cluster, run_id: &str, cursor: &mut crate::cluster::Cursor) -> Result<(Vec<crate::cluster::LoggedEvent>, Option<Value>), ()> {
    c.read_run(run_id, cursor).await.map_err(|e| tracing::warn!(run_id, error = %e, "reading the run's events failed; reading them again"))
}

#[cfg(test)]
mod tests {
    use super::mode_matches;

    fn modes(m: &[&str]) -> Vec<String> {
        m.iter().map(|s| s.to_string()).collect()
    }

    /// `_run_stream_mode_matches`: a filtered join (a `Last-Event-ID` replay with `stream_mode`)
    /// still gets the run's `error` — the soak's live stream saw it, the replay did not.
    #[test]
    fn join_filter_as_the_reference() {
        let m = modes(&["values", "updates", "messages-tuple"]);
        assert!(mode_matches("error", &m));
        assert!(mode_matches("values", &m));
        assert!(mode_matches("updates|agent:1", &m));
        assert!(mode_matches("messages", &m));
        assert!(mode_matches("messages/partial", &m));
        assert!(mode_matches("messages|agent:1", &m));
        assert!(!mode_matches("custom", &m));
        assert!(!mode_matches("debug|x:1", &m));
        assert!(mode_matches("custom", &[]));
        assert!(mode_matches("messages/complete", &modes(&["messages"])));
    }
}

/// `/wait` on an API-only instance of the split mode answered `null` for ~1.6 % of runs (L3
/// smoke, rs-prod, 8 clients): the worker records a run's status before its output reaches the
/// shared log, and a waiter that saw the run finished in that window read no output once and
/// answered `null`. Upstream answers the run's output (or its thread's state), never `null`.
#[cfg(test)]
mod output_after_status {
    use super::*;
    use crate::cluster::{Cluster, LoggedEvent, Notice};
    use async_trait::async_trait;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use std::sync::Mutex;
    use std::time::Duration;
    use tokio::sync::broadcast;
    use tower::ServiceExt;

    /// A shared log holding only finished runs' outputs, written when the test says so.
    struct Log {
        done: Mutex<HashMap<String, Value>>,
        tx: broadcast::Sender<Notice>,
        announces: bool,
    }

    fn log(announces: bool) -> Arc<Log> {
        Arc::new(Log { done: Mutex::new(HashMap::new()), tx: broadcast::channel(16).0, announces })
    }

    #[async_trait]
    impl Cluster for Log {
        fn instance_id(&self) -> &str {
            "api"
        }
        fn lease(&self) -> Duration {
            Duration::from_secs(10)
        }
        fn announces_end(&self) -> bool {
            self.announces
        }
        fn append(&self, _: &str, _: &str, ev: Arc<SseEvent>, _: bool, written: Option<crate::cluster::Written>) {
            // taken as written (only outputs are kept)
            if let Some(w) = written {
                w.done(Some(ev));
            }
        }
        fn finish(&self, run_id: &str, thread_id: &str, output: Value, _: bool) {
            self.done.lock().unwrap().insert(run_id.into(), output);
            let _ = self.tx.send(Notice { channel: "lgs_stream".into(), payload: json!({"run_id": run_id, "thread_id": thread_id}), carried: None });
        }
        async fn read_run(&self, run_id: &str, _: &mut crate::cluster::Cursor) -> Result<(Vec<LoggedEvent>, Option<Value>), String> {
            Ok((Vec::new(), self.done.lock().unwrap().get(run_id).cloned()))
        }
        async fn read_thread(&self, _: &str, _: &mut crate::cluster::Cursor, _: i64) -> Result<Vec<(String, LoggedEvent)>, String> {
            Ok(Vec::new())
        }
        async fn thread_log(&self, _: &str) -> Result<Vec<Arc<SseEvent>>, String> {
            Ok(Vec::new())
        }
        async fn head(&self) -> i64 {
            0
        }
        fn subscribe(&self) -> broadcast::Receiver<Notice> {
            self.tx.subscribe()
        }
        async fn cancel(&self, _: &str, _: &str, _: &str) {}
        async fn run_done(&self, _: &str) {}
        async fn run_queued(&self, _: &str) {}
        async fn sweep(&self, _: Duration, _: Duration) {}
        async fn ping(&self) -> (&'static str, Result<(), String>) {
            ("test", Ok(()))
        }
    }

    async fn call(r: &axum::Router, method: &str, uri: &str, body: Value) -> Value {
        let req = Request::builder().method(method).uri(uri).header("content-type", "application/json").body(Body::from(body.to_string())).unwrap();
        let b = r.clone().oneshot(req).await.unwrap().into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&b).unwrap_or(Value::Null)
    }

    /// An in-memory server (with `cluster` as its shared log) with one finished run on a
    /// thread: (app, thread id, run id).
    async fn finished_run(cluster: Option<Arc<dyn Cluster>>) -> (App, String, String) {
        let mut graphs = crate::GraphRegistry::new();
        graphs.register_factory("g", crate::testing::counter(&["n0"], 0)).unwrap();
        let mut cfg = crate::ServerConfig::in_memory(graphs);
        cfg.cluster = cluster;
        let app = crate::AppState::new(cfg).await;
        let r = crate::api::router(app.clone(), None);
        let tid = call(&r, "POST", "/threads", json!({})).await["thread_id"].as_str().unwrap().to_string();
        assert_eq!(call(&r, "POST", &format!("/threads/{tid}/runs/wait"), json!({"assistant_id": "g", "input": {"count": 0}})).await, json!({"count": 1}));
        let rid = call(&r, "GET", &format!("/threads/{tid}/runs"), json!({})).await[0]["run_id"].as_str().unwrap().to_string();
        (app, tid, rid)
    }

    async fn set_status(app: &App, run_id: &str, s: RunStatus) {
        app.meta.run_modify(run_id, &mut |r: &mut Run| r.status = s).await.unwrap().unwrap();
    }

    /// The run is seen running, then finished with its output not yet logged (the worker's
    /// window between recording the status and logging the output): the waiter gets the
    /// output once it is logged, not `null`.
    #[tokio::test]
    async fn output_logged_after_the_status() {
        let (app, _, rid) = finished_run(None).await;
        set_status(&app, &rid, RunStatus::Running).await;
        let log = log(false);
        let c: Arc<dyn Cluster> = log.clone();
        let worker = {
            let (app, log, rid) = (app.clone(), log.clone(), rid.clone());
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(100)).await;
                set_status(&app, &rid, RunStatus::Success).await;
                tokio::time::sleep(Duration::from_millis(700)).await;
                log.finish(&rid, "t", json!({"count": 1}), false);
            })
        };
        let out = remote_output(&app, &c, &rid).await;
        worker.await.unwrap();
        assert_eq!(out, Some(json!({"count": 1})));
    }

    /// A run that ended without its output ever reaching the log (the log's backend down)
    /// answers its thread's state after the grace, as upstream's `_thread_values_fallback`;
    /// a thread without values (or gone, a stateless run's) answers `{}`, never `null`.
    #[tokio::test]
    async fn without_a_logged_output_the_thread_answers() {
        let (app, tid, rid) = finished_run(None).await;
        let log = log(false);
        let c: Arc<dyn Cluster> = log;
        // already finished when looked at: no grace, nothing logged
        assert_eq!(remote_output(&app, &c, &rid).await, None);
        assert_eq!(thread_output(&app, &tid).await.unwrap(), json!({"count": 1}));
        assert_eq!(thread_output(&app, "00000000-0000-0000-0000-000000000000").await.unwrap(), json!({}));
        app.meta
            .thread_modify(&tid, &mut |t: &mut crate::model::Thread| {
                t.status = crate::model::ThreadStatus::Error;
                t.error = Some(json!({"error": "ValueError", "message": "boom"}));
            })
            .await
            .unwrap();
        assert_eq!(thread_output(&app, &tid).await.unwrap(), json!({"__error__": {"error": "ValueError", "message": "boom"}}));
        app.meta
            .thread_modify(&tid, &mut |t: &mut crate::model::Thread| {
                t.status = crate::model::ThreadStatus::Interrupted;
                t.interrupts = Some(json!({"task-1": [{"value": "ask", "id": "i1"}]}));
            })
            .await
            .unwrap();
        assert_eq!(thread_output(&app, &tid).await.unwrap(), json!({"__interrupt__": [{"value": "ask", "id": "i1"}]}));
        // a run subscribed to before it was stored (just created for a worker), seen finished
        // first, still waits for its output
        let started = tokio::time::Instant::now();
        assert_eq!(remote_output_of(&app, &c, &rid, Some(c.subscribe())).await, None);
        assert!(started.elapsed() >= OUTPUT_GRACE);
    }

    /// A run this instance drains at shutdown (the SIGTERM of a rolling restart) is requeued
    /// and ends on another instance: a client waiting here gets that output, as upstream's wait
    /// follows the run until its process exits — not `null` (soak90-enc-d5d3-r3
    /// rh-e5bf695b1d: the resume's `/wait` answered 200 `null` 11 ms after the drain, its run
    /// succeeded on the next process 1.2 s later).
    #[tokio::test]
    async fn a_run_drained_at_shutdown_is_followed() {
        let log = log(false);
        let (app, tid, rid) = finished_run(Some(log.clone())).await;
        log.done.lock().unwrap().clear();
        set_status(&app, &rid, RunStatus::Running).await;
        let h = app.runs.new_handle(&rid, &tid, false);
        let r = crate::api::router(app.clone(), None);
        app.stop.send_replace(true);
        let elsewhere = {
            let (app, log, tid, rid) = (app.clone(), log.clone(), tid.clone(), rid.clone());
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(100)).await;
                h.release();
                tokio::time::sleep(Duration::from_millis(200)).await;
                set_status(&app, &rid, RunStatus::Success).await;
                log.finish(&rid, &tid, json!({"count": 7}), false);
            })
        };
        let out = call(&r, "GET", &format!("/threads/{tid}/runs/{rid}/join"), json!({})).await;
        elsewhere.await.unwrap();
        assert_eq!(out, json!({"count": 7}), "the join of a run drained at shutdown answered {out}");
    }

    /// The Redis log announces a run's end, so a follower of a quiet run does not check the run's
    /// record on a timer; an end it missed (the record finished without a notice it saw) is
    /// caught as soon as the notices say they may have had a gap (`lgs_resync`), not after
    /// [`END_CHECK`].
    #[tokio::test]
    async fn a_missed_end_is_caught_at_resync() {
        let (app, tid, rid) = finished_run(None).await;
        let log = log(true);
        let c: Arc<dyn Cluster> = log.clone();
        for follow_stream in [false, true] {
            set_status(&app, &rid, RunStatus::Running).await;
            log.done.lock().unwrap().clear();
            let ended = {
                let (app, c, rid) = (app.clone(), c.clone(), rid.clone());
                let rx = c.subscribe();
                tokio::spawn(async move {
                    if follow_stream {
                        remote_stream(app, c, rx, rid, None, Vec::new(), false, false, false).collect::<Vec<_>>().await;
                    } else {
                        remote_output(&app, &c, &rid).await;
                    }
                })
            };
            tokio::time::sleep(Duration::from_millis(300)).await;
            // finished with its end announced on a subscription that was then lost
            set_status(&app, &rid, RunStatus::Success).await;
            log.done.lock().unwrap().insert(rid.clone(), json!({"count": 1}));
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert!(!ended.is_finished(), "a quiet run was looked up before any notice said to");
            let _ = log.tx.send(Notice { channel: "lgs_resync".into(), payload: Value::Null, carried: None });
            tokio::time::timeout(Duration::from_secs(2), ended).await.expect("the follower missed the end after lgs_resync").unwrap();
        }
        let _ = tid;
    }

    /// The Redis log as it treats a non-resumable run: its events only ride on its notices, and
    /// `take_carried` hands them over (each raw entry an event name).
    struct Published {
        done: Mutex<HashMap<String, Value>>,
        tx: broadcast::Sender<Notice>,
    }

    #[async_trait]
    impl Cluster for Published {
        fn instance_id(&self) -> &str {
            "api"
        }
        fn lease(&self) -> Duration {
            Duration::from_secs(10)
        }
        fn announces_end(&self) -> bool {
            true
        }
        fn logs(&self, _: bool) -> bool {
            false
        }
        fn take_carried(&self, carried: &crate::cluster::Carried, _: &mut crate::cluster::Cursor) -> Option<Vec<LoggedEvent>> {
            Some(carried.raw.iter().map(|e| (0, Arc::new(SseEvent { id: String::new(), event: e.clone(), data: Value::Null, resumable: false }))).collect())
        }
        fn append(&self, _: &str, _: &str, _: Arc<SseEvent>, _: bool, _: Option<crate::cluster::Written>) {}
        fn finish(&self, _: &str, _: &str, _: Value, _: bool) {}
        async fn read_run(&self, run_id: &str, _: &mut crate::cluster::Cursor) -> Result<(Vec<LoggedEvent>, Option<Value>), String> {
            Ok((Vec::new(), self.done.lock().unwrap().get(run_id).cloned()))
        }
        async fn read_thread(&self, _: &str, _: &mut crate::cluster::Cursor, _: i64) -> Result<Vec<(String, LoggedEvent)>, String> {
            Ok(Vec::new())
        }
        async fn thread_log(&self, _: &str) -> Result<Vec<Arc<SseEvent>>, String> {
            Ok(Vec::new())
        }
        async fn head(&self) -> i64 {
            0
        }
        fn subscribe(&self) -> broadcast::Receiver<Notice> {
            self.tx.subscribe()
        }
        async fn cancel(&self, _: &str, _: &str, _: &str) {}
        async fn run_done(&self, _: &str) {}
        async fn run_queued(&self, _: &str) {}
        async fn sweep(&self, _: Duration, _: Duration) {}
        async fn ping(&self) -> (&'static str, Result<(), String>) {
            ("test", Ok(()))
        }
    }

    /// A pub/sub reconnect (`lgs_resync`) while a non-resumable run streams from another
    /// instance, its last events published after the new subscription and its status recorded
    /// before the follower handles the resync: the follower shows the events those notices carry
    /// before it looks at the run's record.
    #[tokio::test]
    async fn events_after_a_resync_are_shown() {
        let (app, _, rid) = finished_run(None).await;
        set_status(&app, &rid, RunStatus::Running).await;
        let log = Arc::new(Published { done: Mutex::new(HashMap::new()), tx: broadcast::channel(16).0 });
        let c: Arc<dyn Cluster> = log.clone();
        let rx = c.subscribe();
        let stream = {
            let (app, c, rid) = (app.clone(), c.clone(), rid.clone());
            tokio::spawn(async move { remote_stream(app, c, rx, rid, None, Vec::new(), false, false, false).map(|e| e.event.clone()).collect::<Vec<_>>().await })
        };
        tokio::time::sleep(Duration::from_millis(200)).await;
        let carried = |evs: &[&str]| Some(Arc::new(crate::cluster::Carried { prev: -1, logged: false, raw: evs.iter().map(|e| e.to_string()).collect() }));
        let _ = log.tx.send(Notice { channel: "lgs_resync".into(), payload: Value::Null, carried: None });
        let _ = log.tx.send(Notice { channel: "lgs_stream".into(), payload: json!({"run_id": rid, "done": false}), carried: carried(&["values"]) });
        set_status(&app, &rid, RunStatus::Success).await;
        log.done.lock().unwrap().insert(rid.clone(), json!({"count": 1}));
        let _ = log.tx.send(Notice { channel: "lgs_stream".into(), payload: json!({"run_id": rid, "done": true}), carried: carried(&[]) });
        let shown = tokio::time::timeout(Duration::from_secs(3), stream).await.expect("the stream did not end").unwrap();
        assert_eq!(shown, vec!["values".to_string()], "the run's last events, published after the resync, were not shown");
    }

    /// The Redis log stores no output: a waiter takes it from the run's end notice, and a run
    /// that ended unseen answers from its thread, as upstream's join (`_thread_values_fallback`).
    #[tokio::test]
    async fn the_end_notice_carries_the_output() {
        let (app, tid, rid) = finished_run(None).await;
        let log = log(true);
        let c: Arc<dyn Cluster> = log.clone();
        set_status(&app, &rid, RunStatus::Running).await;
        let waiter = {
            let (app, c, rid) = (app.clone(), c.clone(), rid.clone());
            tokio::spawn(async move { remote_output(&app, &c, &rid).await })
        };
        tokio::time::sleep(Duration::from_millis(200)).await;
        set_status(&app, &rid, RunStatus::Success).await;
        let end = json!({"run_id": rid, "thread_id": tid, "done": true, "output": {"count": 5}});
        let _ = log.tx.send(Notice { channel: "lgs_stream".into(), payload: end, carried: None });
        assert_eq!(waiter.await.unwrap(), Some(json!({"count": 5})));
        assert_eq!(remote_output(&app, &c, &rid).await, None);
    }

    /// A waiter subscribed before the run was stored takes its end even when the run ended
    /// before the waiter looked (a `/wait` on an API-only instance of a run that takes
    /// milliseconds). A waiter whose notices had a gap since the run's last one may have missed
    /// its end, and the Redis log keeps no output: it answers from the thread at once, not after
    /// `OUTPUT_GRACE`.
    #[tokio::test]
    async fn a_missed_end_answers_from_the_thread_at_once() {
        let (app, tid, rid) = finished_run(None).await;
        let log = log(true);
        let c: Arc<dyn Cluster> = log.clone();
        let early = c.subscribe();
        let end = json!({"run_id": rid, "thread_id": tid, "done": true, "output": {"count": 5}});
        let _ = log.tx.send(Notice { channel: "lgs_stream".into(), payload: end, carried: None });
        assert_eq!(remote_output_of(&app, &c, &rid, Some(early)).await, Some(json!({"count": 5})));

        set_status(&app, &rid, RunStatus::Running).await;
        let waiter = {
            let (app, c, rid) = (app.clone(), c.clone(), rid.clone());
            tokio::spawn(async move { remote_output(&app, &c, &rid).await })
        };
        tokio::time::sleep(Duration::from_millis(200)).await;
        set_status(&app, &rid, RunStatus::Success).await;
        let _ = log.tx.send(Notice { channel: "lgs_resync".into(), payload: Value::Null, carried: None });
        let out = tokio::time::timeout(Duration::from_secs(2), waiter).await.expect("waited out the grace for an end the gap may have lost");
        assert_eq!(out.unwrap(), None);
    }
}
