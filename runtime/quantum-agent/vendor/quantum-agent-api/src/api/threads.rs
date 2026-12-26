//! `/threads/*`: thread records and their state (checkpoints).

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use bytes::Bytes;
use quantum_agent::checkpoint::base::PruneStrategy;
use quantum_agent::checkpoint::value::CVal;
use quantum_agent::graph::{Graph, NodeOut};
use quantum_agent::types::StateSnapshot;
use serde_json::{Map, Value, json};

use super::{
    as_answer, body_valid, field, field_i64, field_obj, field_str, json_with, no_content, ok,
    pagination_headers, py_int, str_list, validate_uuid,
};
use crate::auth::passes;
use crate::error::{ApiError, ApiResult};
use crate::jsonfmt::{SnapCtx, lc, snapshot_json};
use crate::meta::{During, ThreadQuery};
use crate::model::{Thread, ThreadStatus, ThreadTtl, contains, now, select_fields};
use crate::runs::{copy_thread_data, delete_thread_data};
use crate::state::{App, ReqAuth};

pub async fn create(State(app): State<App>, who: ReqAuth, body: Bytes) -> ApiResult<Response> {
    let b = body_valid(&body, "ThreadCreate")?;
    let id = field_str(&b, "thread_id")
        .map(String::from)
        .unwrap_or_else(crate::model::new_id);
    let value = json!({"thread_id": id, "metadata": field_obj(&b, "metadata"), "if_exists": field(&b, "if_exists"), "ttl": field(&b, "ttl")});
    let (filter, value) = app.authorize(&who, "threads", "create", value).await?;
    let metadata = value
        .get("metadata")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let ttl = ThreadTtl::parse(b.get("ttl").unwrap_or(&Value::Null));
    let mut t = Thread::new(id.clone(), metadata);
    if let Ok(ttl) = &ttl {
        t.ttl = match ttl.clone() {
            Some(ttl) => Some(ttl),
            None => app.settings.default_thread_ttl.clone().map(|mut d| {
                d.refresh();
                d
            }),
        };
    }
    // stored unless the id is taken, in one statement; an existing thread answers as before
    // (and before a bad `ttl`)
    if !(ttl.is_ok()
        && app
            .meta
            .thread_insert_new(t.clone())
            .await
            .during(|| format!("failed to insert thread {id}"))?)
    {
        if let Some(t) = app.meta.thread_get(&id).await? {
            if field_str(&b, "if_exists") == Some("do_nothing")
                && passes(&t.metadata, filter.as_ref())
            {
                return Ok(ok(as_answer(&app, t.to_json())));
            }
            return Err(thread_taken(&app, &id));
        }
        ttl.map_err(ApiError::unprocessable)?;
        // gone again between the insert and the read: as a taken id
        return Err(thread_taken(&app, &id));
    }
    // `supersteps`: state updates applied to the new thread (needs `graph_id`)
    if let (Some(Value::Array(steps)), Some(gid)) =
        (field(&b, "supersteps"), field_str(&b, "graph_id"))
    {
        let g = app.graph(gid)?;
        let mut supersteps = Vec::new();
        for s in steps {
            let mut ups = Vec::new();
            for u in s
                .get("updates")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
            {
                ups.push(quantum_agent::types::StateUpdate {
                    values: u.get("values").map(values_out),
                    as_node: u.get("as_node").and_then(Value::as_str).map(String::from),
                    ..Default::default()
                });
            }
            supersteps.push(ups);
        }
        quantum_agent::pregel::bulk_update_state_with(
            &g,
            &app.saver,
            &id,
            None,
            supersteps,
            Some(update_metadata(gid, &id, None)),
            quantum_agent::pregel::MetadataMerge::Server,
        )
        .await?;
        app.meta
            .thread_modify(&id, &mut |t: &mut Thread| {
                t.metadata.insert("graph_id".into(), json!(gid));
            })
            .await?;
        sync_thread_record(&app, &id, &g, None).await?;
        return Ok(ok(app
            .meta
            .thread_get(&id)
            .await?
            .map(|t| as_answer(&app, t.to_json()))
            .unwrap_or(Value::Null)));
    }
    // the record as stored (no read back)
    Ok(ok(as_answer(&app, t.to_json())))
}

fn thread_taken(app: &App, id: &str) -> ApiError {
    app.worded(
        ApiError::conflict(format!("Thread with ID {id} already exists")),
        || format!("conflict: thread {id} already exists"),
    )
}

/// The thread `id` if the request may `action` it (custom auth filter), else 404.
pub(crate) async fn authorized_thread(
    app: &App,
    who: &ReqAuth,
    id: &str,
    action: &str,
    extra: Value,
) -> ApiResult<Thread> {
    let mut value = json!({"thread_id": id});
    if let (Value::Object(m), Value::Object(e)) = (&mut value, extra) {
        m.extend(e);
    }
    let (filter, _) = app.authorize(who, "threads", action, value).await?;
    let t = app
        .meta
        .thread_get(id)
        .await?
        .ok_or_else(|| app.thread_missing(id))?;
    if !passes(&t.metadata, filter.as_ref()) {
        return Err(app.thread_missing(id));
    }
    Ok(t)
}

/// 404 unless the thread exists and passes the request's custom auth filter, if it has one.
pub(crate) async fn hidden_by_filter(
    app: &App,
    id: &str,
    filter: Option<&Map<String, Value>>,
) -> ApiResult<()> {
    if let Some(f) = filter
        && !app
            .meta
            .thread_get(id)
            .await?
            .is_some_and(|t| passes(&t.metadata, Some(f)))
    {
        return Err(app.thread_missing(id));
    }
    Ok(())
}

pub async fn get_one(
    State(app): State<App>,
    who: ReqAuth,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    let t = authorized_thread(&app, &who, &id, "read", json!({})).await?;
    Ok(ok(as_answer(&app, t.to_json())))
}

pub async fn update(
    State(app): State<App>,
    who: ReqAuth,
    Path(id): Path<String>,
    body: Bytes,
) -> ApiResult<Response> {
    let b = body_valid(&body, "ThreadPatch")?;
    let (filter, value) = app
        .authorize(
            &who,
            "threads",
            "update",
            json!({"thread_id": id, "metadata": field_obj(&b, "metadata")}),
        )
        .await?;
    if let Some(f) = &filter
        && !app
            .meta
            .thread_get(&id)
            .await?
            .is_some_and(|t| crate::auth::filter_matches(&t.metadata, f))
    {
        return Err(app.worded(ApiError::not_found_generic(), || {
            format!("thread {id} not found")
        }));
    }
    let md = value
        .get("metadata")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let ttl = match b.get("ttl") {
        None | Some(Value::Null) => None,
        Some(v) => ThreadTtl::parse(v).map_err(ApiError::unprocessable)?,
    };
    let t = app
        .meta
        .thread_modify(&id, &mut |t: &mut Thread| {
            t.metadata.extend(md.clone());
            t.updated_at = now();
            if let Some(ttl) = &ttl {
                t.ttl = Some(ttl.clone());
            } else if let Some(ttl) = &mut t.ttl {
                ttl.refresh();
            }
        })
        .await
        .during(|| format!("failed to patch thread {id}"))?
        .ok_or_else(|| {
            app.worded(ApiError::not_found_generic(), || {
                format!("thread {id} not found")
            })
        })?;
    Ok(ok(as_answer(&app, t.to_json())))
}

pub async fn delete(
    State(app): State<App>,
    who: ReqAuth,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    authorized_thread(&app, &who, &id, "delete", json!({"run_id": null}))
        .await
        .map_err(|e| e.as_failure_of(|| format!("failed to delete thread {id}")))?;
    for r in app
        .meta
        .run_list(&id)
        .await
        .during(|| format!("failed to delete runs for thread {id}"))?
    {
        if let Some(h) = app.runs.handle(&r.run_id) {
            h.request_cancel("interrupt", "thread deleted");
        }
    }
    delete_thread_data(&app, &id).await?;
    Ok(no_content())
}

/// A thread search body (and the auth filter) as a [`ThreadQuery`].
async fn thread_query(app: &App, who: &ReqAuth, b: &Map<String, Value>) -> ApiResult<ThreadQuery> {
    let value = json!({
        "metadata": field_obj(b, "metadata"), "values": field_obj(b, "values"), "status": field(b, "status"),
        "limit": field_i64(b, "limit", 10), "offset": field_i64(b, "offset", 0), "ids": field(b, "ids"),
    });
    let (auth, value) = app.authorize(who, "threads", "search", value).await?;
    let md = value
        .get("metadata")
        .filter(|m| m.as_object().is_some_and(|m| !m.is_empty()))
        .cloned();
    Ok(ThreadQuery {
        metadata: md,
        values: field(b, "values").cloned(),
        status: field_str(b, "status").map(String::from),
        ids: str_list(field(b, "ids")),
        auth,
        // upstream's runtimes differ: in memory the latest update first, on Postgres the newest thread
        sort_by: field_str(b, "sort_by")
            .unwrap_or(if app.meta.is_postgres_runtime() {
                "created_at"
            } else {
                "updated_at"
            })
            .to_string(),
        desc: field_str(b, "sort_order").unwrap_or("desc") == "desc",
        limit: field_i64(b, "limit", 10).max(0) as usize,
        offset: field_i64(b, "offset", 0).max(0) as usize,
    })
}

pub async fn search(State(app): State<App>, who: ReqAuth, body: Bytes) -> ApiResult<Response> {
    let b = body_valid(&body, "ThreadSearchRequest")?;
    let extract = crate::extract::parse(field(&b, "extract"))?;
    let q = thread_query(&app, &who, &b).await?;
    let (page, more) = app.meta.thread_search(&q).await?;
    let select = str_list(field(&b, "select"));
    let page: Vec<Value> = page
        .iter()
        .map(|t| {
            let full = as_answer(&app, t.to_json());
            let mut v = select_fields(full.clone(), select.as_deref());
            if let (Some(ex), Value::Object(m)) = (&extract, &mut v) {
                m.insert("extracted".into(), crate::extract::apply(ex, &full));
            }
            v
        })
        .collect();
    let headers = pagination_headers(q.offset, q.limit, page.len(), more);
    Ok(json_with(StatusCode::OK, Value::Array(page), &headers))
}

pub async fn count(State(app): State<App>, who: ReqAuth, body: Bytes) -> ApiResult<Response> {
    let b = body_valid(&body, "ThreadCountRequest")?;
    let q = thread_query(&app, &who, &b).await?;
    Ok(ok(json!(app.meta.thread_count(&q).await?)))
}

pub async fn copy(
    State(app): State<App>,
    who: ReqAuth,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    let src = authorized_thread(&app, &who, &id, "read", json!({}))
        .await
        .map_err(|e| e.as_failure_of(|| format!("failed to copy thread {id}")))?;
    let new_id = uuid::Uuid::new_v4().to_string();
    let (_, value) = app
        .authorize(
            &who,
            "threads",
            "create",
            json!({"thread_id": new_id, "metadata": src.metadata}),
        )
        .await?;
    let md = value
        .get("metadata")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_else(|| src.metadata.clone());
    let mut t = Thread::new(new_id.clone(), md);
    t.values = src.values.clone();
    t.status = src.copy_status();
    t.has_next = src.has_next;
    t.interrupts = Some(src.interrupts.clone().unwrap_or_else(|| json!({})));
    t.error = src.error.clone();
    t.has_run_fields = true;
    t.ttl = src.ttl.clone();
    copy_thread_data(&app, &id, t.clone()).await?;
    Ok(ok(as_answer(&app, t.to_json())))
}

/// `POST /threads/prune`: `delete` removes the threads; `keep_latest` keeps each thread's latest
/// checkpoint (per namespace) with the values it references and drops the rest, as the
/// reference's Postgres runtime does; the in-memory runtime refuses `keep_latest` with the
/// reference in-memory runtime's 422 (after the auth check, as `Threads.prune` there).
pub async fn prune(State(app): State<App>, who: ReqAuth, body: Bytes) -> ApiResult<Response> {
    let b = body_valid(&body, "ThreadPruneRequest")?;
    let ids = str_list(field(&b, "thread_ids")).unwrap_or_default();
    // the reference's order: ids are UUIDs, an empty list is a no-op,
    // then the auth check (a thread the filter hides is a 404), then the runtime's support
    for id in &ids {
        if uuid::Uuid::parse_str(id).is_err() {
            return Err(ApiError::unprocessable("Invalid thread ID: must be a UUID"));
        }
    }
    let strategy = field_str(&b, "strategy").unwrap_or("delete");
    if ids.is_empty() {
        return Ok(ok(json!({"pruned_count": 0})));
    }
    let (filter, _) = app
        .authorize(&who, "threads", "delete", json!({"thread_ids": ids}))
        .await?;
    if filter.is_some() {
        for id in &ids {
            if !app
                .meta
                .thread_get(id)
                .await?
                .is_some_and(|t| passes(&t.metadata, filter.as_ref()))
            {
                return Err(ApiError::not_found(
                    "At least one thread not found or not authorized",
                ));
            }
        }
    }
    if strategy == "keep_latest" && !app.meta.is_postgres_runtime() {
        return Err(ApiError::unprocessable(
            "keep_latest strategy is not supported in in-memory runtime",
        ));
    }
    // the Postgres runtime (`grpc/ops/threads.py` `Threads.prune`) counts the threads it deleted,
    // and for `keep_latest` every id of the batches (of 100) it sent to the checkpointer's prune;
    // a thread or batch that fails is logged and skipped
    let mut n = 0;
    if strategy == "delete" {
        for id in &ids {
            let deleted = match app.meta.thread_get(id).await {
                Ok(None) => continue,
                Ok(Some(_)) => delete_thread_data(&app, id).await,
                Err(e) => Err(e),
            };
            match deleted {
                Ok(()) => n += 1,
                Err(e) => tracing::error!(thread_id = %id, error = %e, "Failed to delete thread."),
            }
        }
    } else {
        for batch in ids.chunks(100) {
            match app.saver.prune(batch, PruneStrategy::KeepLatest).await {
                Ok(()) => n += batch.len(),
                Err(e) => {
                    tracing::error!(error = %e.str_py(), "Failed to prune thread. Skipping batch.")
                }
            }
        }
    }
    Ok(ok(json!({"pruned_count": n})))
}

// ---------------------------------------------------------------------------------- state

/// The thread's graph (from the `graph_id` its runs recorded), if it ran.
async fn thread_graph(app: &App, t: &Thread) -> Option<Arc<Graph>> {
    metadata_graph(app, &t.metadata)
}

pub(super) fn metadata_graph(app: &App, metadata: &Map<String, Value>) -> Option<Arc<Graph>> {
    let gid = metadata.get("graph_id").and_then(Value::as_str)?;
    app.graphs.get(gid).map(|g| g.graph.clone())
}

fn empty_state(thread_id: &str, checkpoint_id: Option<&str>) -> Value {
    json!({
        "values": {}, "next": [], "tasks": [], "metadata": null, "created_at": null,
        "checkpoint": checkpoint_id.map(|c| json!({"checkpoint_id": c, "thread_id": thread_id})),
        "parent_checkpoint": null, "interrupts": [],
        "checkpoint_id": checkpoint_id, "parent_checkpoint_id": null,
    })
}

async fn render(
    app: &App,
    thread_id: &str,
    s: &StateSnapshot,
    bare: bool,
) -> Result<Value, quantum_agent::errors::Fail> {
    let cx = SnapCtx {
        saver: &app.saver,
        thread_id,
        bare_checkpoint: bare,
    };
    snapshot_json(&cx, s, None).await
}

async fn state_of(
    app: &App,
    t: &Thread,
    checkpoint_id: Option<&str>,
    subgraphs: bool,
    bare: bool,
) -> ApiResult<Value> {
    let id = t.thread_id.as_str();
    let Some(g) = thread_graph(app, t).await else {
        return Ok(empty_state(id, checkpoint_id));
    };
    if let Some(cid) = checkpoint_id
        && app.saver.get(id, "", cid).await?.is_none()
    {
        return Ok(empty_state(id, Some(cid)));
    }
    let s = quantum_agent::pregel::get_state(&g, &app.saver, id, checkpoint_id, subgraphs).await?;
    Ok(render(app, id, &s, bare).await?)
}

fn q_bool(q: &HashMap<String, String>, k: &str) -> bool {
    matches!(
        q.get(k).map(String::as_str),
        Some("true") | Some("True") | Some("1")
    )
}

pub async fn get_state(
    State(app): State<App>,
    who: ReqAuth,
    Path(id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult<Response> {
    let t = authorized_thread(&app, &who, &id, "read", json!({})).await?;
    Ok(ok(
        state_of(&app, &t, None, q_bool(&q, "subgraphs"), false).await?
    ))
}

pub async fn get_state_at(
    State(app): State<App>,
    who: ReqAuth,
    Path((id, cid)): Path<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult<Response> {
    let t = authorized_thread(&app, &who, &id, "read", json!({})).await?;
    Ok(ok(state_of(
        &app,
        &t,
        Some(&cid),
        q_bool(&q, "subgraphs"),
        true,
    )
    .await?))
}

pub async fn get_state_at_body(
    State(app): State<App>,
    who: ReqAuth,
    Path(id): Path<String>,
    body: Bytes,
) -> ApiResult<Response> {
    let b = body_valid(&body, "ThreadStateCheckpointRequest")?;
    let t = authorized_thread(&app, &who, &id, "read", json!({})).await?;
    let ck = field_obj(&b, "checkpoint");
    let cid = ck.get("checkpoint_id").and_then(Value::as_str);
    let sub = field(&b, "subgraphs")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Ok(ok(state_of(&app, &t, cid, sub, false).await?))
}

/// An update's `values` as node output.
fn values_out(v: &Value) -> NodeOut {
    match v {
        Value::Object(m) => NodeOut::Update(
            m.iter()
                .map(|(k, v)| (k.clone(), CVal::json(v.clone())))
                .collect(),
        ),
        Value::Array(a) => NodeOut::Many(a.iter().map(values_out).collect()),
        _ => NodeOut::Update(Vec::new()),
    }
}

/// Set a thread's values and status from its state at `checkpoint_id` (latest when `None`) and
/// clear a failed run's error, as upstream's `set_status` does without an exception.
async fn sync_thread_record(
    app: &App,
    id: &str,
    g: &Arc<Graph>,
    checkpoint_id: Option<&str>,
) -> ApiResult<StateSnapshot> {
    let mut s = quantum_agent::pregel::get_state(g, &app.saver, id, checkpoint_id, false).await?;
    loop {
        let t = now();
        app.meta
            .thread_modify(id, &mut |th: &mut Thread| {
                th.values = Some(lc(quantum_agent::stream::state_json(&s.values)));
                th.status = if s.next.is_empty() {
                    ThreadStatus::Idle
                } else {
                    ThreadStatus::Interrupted
                };
                th.has_next = Some(!s.next.is_empty());
                th.error = None;
                th.updated_at = t.clone();
                th.state_updated_at = t.clone();
            })
            .await
            .during(|| format!("failed to update thread {id} status"))?;
        let latest = quantum_agent::pregel::get_state(g, &app.saver, id, None, false).await?;
        let newer_checkpoint_landed = latest.checkpoint_id != s.checkpoint_id;
        if checkpoint_id.is_some() || !newer_checkpoint_landed {
            return Ok(latest);
        }
        s = latest;
    }
}

pub async fn update_state(
    State(app): State<App>,
    who: ReqAuth,
    Path(id): Path<String>,
    body: Bytes,
) -> ApiResult<Response> {
    let b = body_valid(&body, "ThreadStateUpdate")?;
    let (filter, _) = app
        .authorize(&who, "threads", "update", json!({"thread_id": id}))
        .await?;
    let t = app
        .meta
        .thread_get(&id)
        .await?
        .ok_or_else(|| app.thread_missing(&id))?;
    if !passes(&t.metadata, filter.as_ref()) {
        return Err(ApiError::forbidden());
    }
    if app
        .meta
        .run_list(&id)
        .await
        .during(|| "failed to count runs".into())?
        .iter()
        .any(|r| r.status.is_active())
    {
        return Err(ApiError::conflict(
            "Thread is busy with a running job. Cannot update state.",
        ));
    }
    let g = thread_graph(&app, &t)
        .await
        .ok_or_else(|| ApiError::bad_request("Thread has no graph ID"))?;
    let cid = field_str(&b, "checkpoint_id")
        .map(String::from)
        .or_else(|| {
            field(&b, "checkpoint")
                .and_then(|c| c.get("checkpoint_id"))
                .and_then(Value::as_str)
                .map(String::from)
        });
    let values = field(&b, "values").map(values_out);
    let as_node = field_str(&b, "as_node");
    let gid = t
        .metadata
        .get("graph_id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let md = update_metadata(gid, &id, cid.as_deref());
    let update = vec![vec![quantum_agent::types::StateUpdate {
        values,
        as_node: as_node.map(String::from),
        ..Default::default()
    }]];
    let new_id = quantum_agent::pregel::bulk_update_state_with(
        &g,
        &app.saver,
        &id,
        cid.as_deref(),
        update,
        Some(md),
        quantum_agent::pregel::MetadataMerge::Server,
    )
    .await?;
    let latest = sync_thread_record(&app, &id, &g, cid.as_deref()).await?;
    // `/threads/{id}/stream` subscribers see the new state
    let state = render(&app, &id, &latest, false).await?;
    app.runs.publish_thread(
        &id,
        "state_update",
        json!({"state": state, "thread_id": id}),
        true,
    );
    // key order is upstream's: its Postgres runtime puts checkpoint_id before checkpoint_ns
    let r = if app.meta.is_postgres_runtime() {
        json!({"thread_id": id, "checkpoint_id": new_id, "checkpoint_ns": ""})
    } else {
        json!({"thread_id": id, "checkpoint_ns": "", "checkpoint_id": new_id})
    };
    Ok(ok(
        json!({"checkpoint": r, "configurable": r, "checkpoint_id": new_id}),
    ))
}

/// The metadata the reference records on a state update's checkpoint.
fn update_metadata(
    graph_id: &str,
    thread_id: &str,
    checkpoint_id: Option<&str>,
) -> Map<String, Value> {
    let mut md = Map::new();
    if !graph_id.is_empty() {
        md.insert("graph_id".into(), json!(graph_id));
    }
    md.insert("thread_id".into(), json!(thread_id));
    if let Some(c) = checkpoint_id {
        md.insert("checkpoint_id".into(), json!(c));
    }
    md
}

/// `jsonschema`'s message for a `before` that is not an object.
fn before_type_error(v: &Value) -> ApiError {
    let s = v.to_string();
    ApiError::unprocessable(format!(
        "{s} is not of type \"object\"\n\nFailed validating \"type\" in schema[\"components\"][\"schemas\"][\"CheckpointConfig\"]\n\nOn instance[\"before\"]:\n    {s}"
    ))
}

async fn history_impl(app: &App, id: &str, b: &Map<String, Value>) -> ApiResult<Value> {
    let before = match field(b, "before") {
        None => None,
        // a config (`{"configurable": {"checkpoint_id": …}}`) or a bare checkpoint
        Some(Value::Object(o)) => o
            .get("configurable")
            .unwrap_or(&Value::Object(o.clone()))
            .get("checkpoint_id")
            .and_then(Value::as_str)
            .map(String::from),
        Some(other) => return Err(before_type_error(other)),
    };
    let t = app
        .meta
        .thread_get(id)
        .await?
        .ok_or_else(|| app.thread_missing(id))?;
    let Some(g) = thread_graph(app, &t).await else {
        return Ok(json!([]));
    };
    let limit = field_i64(b, "limit", 10).max(0) as usize;
    let md = field(b, "metadata").cloned();
    // `QUANTUM_AGENT_THREAD_HISTORY_MAX_STATE_BYTES` (default 0 = unlimited): the byte limit of the
    // JSON-encoded response. The next state past it ends the list — possibly fewer than
    // `limit` entries — but the most recent state is always included, so paging with `before`
    // still reaches older states. The limit also bounds the checkpoints read (and held).
    let max_bytes = app.settings.thread_history_max_state_bytes;
    let mut size = 4usize; // the JSON array brackets, roughly: "[]"
    let mut out = Vec::new();
    // upstream `aget_state_history(config, limit=…, before=…, filter=metadata)`: the saver lists
    // only what is returned (with a metadata filter the saver filters, so the limit applies to
    // the matches); the rendered metadata is checked again below
    let filter = md.as_ref().and_then(Value::as_object);
    for s in quantum_agent::pregel::get_state_history(
        &g,
        &app.saver,
        id,
        filter,
        before.as_deref(),
        Some(limit),
    )
    .await?
    {
        if out.len() >= limit {
            break;
        }
        let v = render(app, id, &s, false).await?;
        if let Some(m) = &md
            && !contains(&v["metadata"], m)
        {
            continue;
        }
        if max_bytes > 0 && !out.is_empty() {
            let entry = v.to_string().len() + 1; // + a comma
            if size + entry > max_bytes {
                break; // the server stops reading checkpoints once it reaches the limit
            }
            size += entry;
        }
        out.push(v);
    }
    Ok(Value::Array(out))
}

/// History reads: a thread the auth filter hides has no history.
async fn history_allowed(app: &App, who: &ReqAuth, id: &str) -> ApiResult<bool> {
    let (filter, _) = app
        .authorize(who, "threads", "read", json!({"thread_id": id}))
        .await?;
    if filter.is_none()
        || app
            .meta
            .thread_get(id)
            .await?
            .is_none_or(|t| passes(&t.metadata, filter.as_ref()))
    {
        Ok(true)
    } else {
        Err(app.thread_missing(id))
    }
}

pub async fn history(
    State(app): State<App>,
    who: ReqAuth,
    Path(id): Path<String>,
    body: Bytes,
) -> ApiResult<Response> {
    validate_uuid(&id, "thread")?;
    let b = body_valid(&body, "ThreadStateSearch")?;
    if !history_allowed(&app, &who, &id).await? {
        return Ok(ok(json!([])));
    }
    Ok(ok(history_impl(&app, &id, &b).await?))
}

pub async fn history_get(
    State(app): State<App>,
    who: ReqAuth,
    Path(id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult<Response> {
    validate_uuid(&id, "thread")?;
    let mut b = Map::new();
    let mut out_of_range = None;
    if let Some(l) = q.get("limit") {
        let (n, text) =
            py_int(l).map_err(|_| ApiError::unprocessable(format!("Invalid limit {l}")))?;
        let saturated = i64::try_from(n).unwrap_or(if n < 0 { i64::MIN } else { i64::MAX });
        // upstream's Postgres core takes `limit` as a signed 64-bit field, and fails only when it
        // actually reads checkpoints (hence the probe with `limit: 1` below)
        out_of_range = (saturated as i128 != n && app.meta.is_postgres_runtime()).then_some(text);
        b.insert("limit".into(), json!(saturated));
    }
    if !history_allowed(&app, &who, &id).await? {
        return Ok(ok(json!([])));
    }
    if let Some(bf) = q.get("before") {
        b.insert(
            "before".into(),
            json!({"configurable": {"checkpoint_id": bf}}),
        );
    }
    if let Some(text) = out_of_range {
        let mut one = b.clone();
        one.insert("limit".into(), json!(1));
        if history_impl(&app, &id, &one)
            .await?
            .as_array()
            .is_some_and(|a| !a.is_empty())
        {
            return Err(ApiError::bad_request(format!("Value out of range: {text}")));
        }
    }
    Ok(ok(history_impl(&app, &id, &b).await?))
}

// --------------------------------------------------------------------------- thread stream

/// Whether a thread stream with `modes` passes an event (`should_filter_event` negated):
/// `run_modes` = every run event, `state_update` = state updates, `lifecycle` = run start
/// (`metadata` with `run_id`/`attempt`) and completion (`run_done`).
fn thread_mode_passes(modes: &[String], event: &str, data: &Value) -> bool {
    let has = |m: &str| modes.iter().any(|x| x == m);
    if has("run_modes") && event != "state_update" {
        return true;
    }
    if has("state_update") && event == "state_update" {
        return true;
    }
    if has("lifecycle") && event == "metadata" {
        return data.get("status").and_then(Value::as_str) == Some("run_done")
            || (data.get("attempt").is_some() && data.get("run_id").is_some());
    }
    false
}

/// Whether a thread stream's `Last-Event-ID` passes upstream's `validate_stream_id`: `-`, a
/// negative integer, `<ms>`, `<ms>-<seq>` or `<ms>-*` (anything else: 422).
fn stream_id_format(v: &str) -> bool {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if let Some(n) = v.strip_prefix('-') {
        return n.is_empty() || (digits(n) && !n.starts_with('0'));
    }
    match v.split_once('-') {
        None => digits(v),
        Some((ms, seq)) => digits(ms) && (seq == "*" || digits(seq)),
    }
}

fn query_modes(uri: &axum::http::Uri, key: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (k, v) in url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes()) {
        if k != key {
            continue;
        }
        match serde_json::from_str::<Value>(&v) {
            Ok(Value::Array(a)) => {
                out.extend(a.iter().filter_map(|x| x.as_str().map(String::from)))
            }
            _ => out.extend(
                v.split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty()),
            ),
        }
    }
    out
}

/// `GET /threads/{id}/stream`: the events of every run on the thread (from the moment of
/// joining), run completions and state updates, until the client disconnects; also of a thread
/// that does not exist, as upstream's. With `Last-Event-ID`, the retained events of resumable
/// runs after that id come first.
pub async fn join_stream(
    State(app): State<App>,
    who: ReqAuth,
    Path(id): Path<String>,
    headers: axum::http::HeaderMap,
    uri: axum::http::Uri,
) -> ApiResult<Response> {
    use futures::StreamExt;
    super::validate_uuid(&id, "thread")?;
    let last = match headers.get("last-event-id").map(|v| v.to_str()) {
        None | Some(Ok("")) => None,
        Some(Ok(v)) if stream_id_format(v) => Some(v),
        Some(_) => {
            return Err(ApiError::unprocessable(
                "Invalid last-event-id: must be a valid Redis stream ID",
            ));
        }
    };
    let mut modes = query_modes(&uri, "stream_modes");
    if modes.is_empty() {
        modes = query_modes(&uri, "stream_mode");
    }
    if modes.is_empty() {
        modes.push("run_modes".into());
    }
    if let Some(bad) = modes
        .iter()
        .find(|m| !matches!(m.as_str(), "run_modes" | "lifecycle" | "state_update"))
    {
        return Err(ApiError::unprocessable(format!(
            "Invalid stream mode: {bad}"
        )));
    }
    let (filter, _) = app
        .authorize(&who, "threads", "read", json!({"thread_id": id}))
        .await?;
    hidden_by_filter(&app, &id, filter.as_ref()).await?;
    // a negative number is `-` (`validate_stream_id`); past a Redis Streams id's range, the end
    let after = match last {
        None => None,
        Some(v) if v.starts_with('-') => Some(crate::runs::START),
        Some(v) => match crate::runs::resume_key(v) {
            Some(k) => Some(k),
            None => return Ok(super::runs::stream_failed("500: stream error")),
        },
    };
    // subscribe before replaying, so nothing falls between the two
    let rx = app.runs.subscribe_thread(&id).await;
    let mut replay: Vec<Arc<crate::runs::SseEvent>> = Vec::new();
    if let Some(after) = after {
        replay = match &app.cluster {
            Some(c) => match c.thread_log(&id).await {
                Ok(log) => log,
                Err(e) => {
                    tracing::warn!(thread_id = %id, error = %e, "reading the thread's log for a resume failed");
                    return Ok(super::runs::stream_failed("500: stream error"));
                }
            },
            None => app.runs.hubs.kept(&id),
        };
        replay.retain(|e| crate::runs::id_key(&e.id).is_some_and(|k| k > after));
        replay.sort_by_key(|e| crate::runs::id_key(&e.id));
    }
    let replay_max = replay.last().map(|e| crate::runs::id_key(&e.id));
    let m1 = modes.clone();
    let head = futures::stream::iter(replay)
        .filter(move |e| futures::future::ready(thread_mode_passes(&m1, &e.event, &e.data)));
    let live = tokio_stream_from(rx).filter(move |e| {
        // replayed already (a non-resumable run's events never are)
        let fresh = !e.resumable || replay_max.is_none_or(|m| crate::runs::id_key(&e.id) > m);
        futures::future::ready(fresh && thread_mode_passes(&modes, &e.event, &e.data))
    });
    let body = head
        .chain(live)
        .map(|e| Ok::<_, std::convert::Infallible>(super::runs::sse_frame(&e, e.resumable)));
    let mut r = Response::new(axum::body::Body::from_stream(body));
    super::runs::sse_headers(&mut r);
    Ok(r)
}

/// A thread subscription as a stream of events (a lagging subscriber skips what it missed).
fn tokio_stream_from(
    rx: crate::runs::ThreadSubscription,
) -> impl futures::Stream<Item = Arc<crate::runs::SseEvent>> + Send + 'static {
    futures::stream::unfold(rx, |mut rx| async move {
        loop {
            match rx.recv().await {
                Ok(ev) => return Some((ev.ev.clone(), rx)),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    tracing::warn!(skipped = n, "thread stream subscriber lagged");
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
            }
        }
    })
}
