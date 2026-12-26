//! `/assistants/*`.

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use bytes::Bytes;
use quantum_agent::graph::Graph;
use serde_json::{Map, Value, json};

use super::{as_answer, body_valid, valid_under, field, field_i64, field_obj, field_str, json_with, no_content, ok, pagination_headers, str_list};
use crate::error::{ApiError, ApiResult};
use crate::model::{Assistant, contains, select_fields};
use crate::auth::passes;
use crate::meta::{AssistantQuery, During, SetLatest};
use crate::state::{App, ReqAuth, new_assistant};

/// `config` and `context` mirror each other: `context` is `config["configurable"]` and the
/// reverse, whichever the request gives (context wins when both are given).
fn sync_config_context(config: Option<&Value>, context: Option<&Value>) -> (Value, Value) {
    match (config, context) {
        (_, Some(Value::Object(ctx))) => {
            let mut cfg = match config {
                Some(Value::Object(c)) => c.clone(),
                _ => Map::new(),
            };
            cfg.insert("configurable".into(), Value::Object(ctx.clone()));
            (Value::Object(cfg), Value::Object(ctx.clone()))
        }
        (Some(Value::Object(c)), _) => {
            let ctx = c.get("configurable").cloned().unwrap_or(json!({}));
            (Value::Object(c.clone()), ctx)
        }
        _ => (json!({}), json!({})),
    }
}

pub async fn create(State(app): State<App>, who: ReqAuth, body: Bytes) -> ApiResult<Response> {
    let b = body_valid(&body, "AssistantCreate")?;
    let graph_id = field_str(&b, "graph_id").unwrap_or_default().to_string();
    let id = field_str(&b, "assistant_id").map(String::from).unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    assistant_uuid(&id)?;
    config_valid(&b)?;
    let value = json!({
        "assistant_id": id, "graph_id": graph_id, "config": field_obj(&b, "config"), "context": field_obj(&b, "context"),
        "metadata": field_obj(&b, "metadata"), "if_exists": field(&b, "if_exists"), "name": field(&b, "name"),
    });
    let (filter, value) = app.authorize(&who, "assistants", "create", value).await?;
    let metadata = value.get("metadata").and_then(Value::as_object).cloned().unwrap_or_default();
    if app.graphs.get(&graph_id).is_none() {
        return Err(app.graph_not_found(&graph_id));
    }
    if let Some(existing) = app.meta.assistant_get(&id).await? {
        if field_str(&b, "if_exists") == Some("do_nothing") && passes(&existing.metadata, filter.as_ref()) {
            return Ok(ok(as_answer(&app, existing.to_json())));
        }
        return Err(app.worded(ApiError::conflict(format!("Assistant {id} already exists")), || format!("conflict: assistant {id} already exists")));
    }
    let (config, context) = sync_config_context(field(&b, "config"), field(&b, "context"));
    let a = new_assistant(
        id,
        graph_id,
        config,
        context,
        metadata,
        field_str(&b, "name").unwrap_or("Untitled").to_string(),
        field_str(&b, "description").map(String::from),
    );
    app.meta.assistant_create(a.clone(), vec![a.current_version()]).await?;
    Ok(ok(as_answer(&app, a.to_json())))
}

/// An assistant search body (and the auth filter) as an [`AssistantQuery`].
async fn assistant_query(app: &App, who: &ReqAuth, b: &Map<String, Value>) -> ApiResult<AssistantQuery> {
    let value = json!({"graph_id": field(b, "graph_id"), "metadata": field_obj(b, "metadata"), "limit": field_i64(b, "limit", 10), "offset": field_i64(b, "offset", 0)});
    let (auth, value) = app.authorize(who, "assistants", "search", value).await?;
    Ok(AssistantQuery {
        metadata: value.get("metadata").filter(|m| m.as_object().is_some_and(|m| !m.is_empty())).cloned(),
        graph_id: field_str(b, "graph_id").map(String::from),
        name: field_str(b, "name").map(String::from),
        auth,
        sort_by: field_str(b, "sort_by").unwrap_or("created_at").to_string(),
        desc: field_str(b, "sort_order").unwrap_or("desc") == "desc",
        limit: field_i64(b, "limit", 10).max(0) as usize,
        offset: field_i64(b, "offset", 0).max(0) as usize,
    })
}

fn config_valid(b: &Map<String, Value>) -> ApiResult<()> {
    match b.get("config") {
        Some(c) if c.as_object().is_some_and(|c| !c.is_empty()) => valid_under(c, "ConfigValidator"),
        _ => Ok(()),
    }
}

pub async fn search(State(app): State<App>, who: ReqAuth, body: Bytes) -> ApiResult<Response> {
    let b = body_valid(&body, "AssistantSearchRequest")?;
    config_valid(&b)?;
    let q = assistant_query(&app, &who, &b).await?;
    let (rows, more) = app.meta.assistant_search(&q).await?;
    let select = str_list(field(&b, "select"));
    let page: Vec<Value> = rows.iter().map(|a| select_fields(as_answer(&app, a.to_json()), select.as_deref())).collect();
    let headers = pagination_headers(q.offset, q.limit, page.len(), more);
    Ok(json_with(StatusCode::OK, Value::Array(page), &headers))
}

pub async fn count(State(app): State<App>, who: ReqAuth, body: Bytes) -> ApiResult<Response> {
    let b = body_valid(&body, "AssistantCountRequest")?;
    let q = assistant_query(&app, &who, &b).await?;
    Ok(ok(json!(app.meta.assistant_count(&q).await?)))
}

/// Upstream's `validate_uuid(assistant_id, "Invalid assistant ID: must be a UUID")`: the
/// assistant routes take assistant ids only (a graph id names its default assistant on
/// `/assistants/{id}/graph` and in runs, not here).
fn assistant_uuid(id: &str) -> ApiResult<()> {
    uuid::Uuid::parse_str(id).map(drop).map_err(|_| ApiError::unprocessable("Invalid assistant ID: must be a UUID"))
}

/// The assistant `id` (a UUID, else 422) if the request may `action` it.
async fn authorized(app: &App, who: &ReqAuth, id: &str, action: &str) -> ApiResult<Option<Assistant>> {
    assistant_uuid(id)?;
    let (filter, _) = app.authorize(who, "assistants", action, json!({"assistant_id": id})).await?;
    Ok(app.meta.assistant_get(id).await?.filter(|a| passes(&a.metadata, filter.as_ref())))
}

fn assistant_missing(app: &App, id: &str, dev_error: ApiError) -> ApiError {
    app.worded(dev_error, || format!("assistant {id} not found"))
}

pub async fn get_one(State(app): State<App>, who: ReqAuth, Path(id): Path<String>) -> ApiResult<Response> {
    let a = authorized(&app, &who, &id, "read").await?.ok_or_else(|| assistant_missing(&app, &id, ApiError::not_found_generic()))?;
    Ok(ok(as_answer(&app, a.to_json())))
}

pub async fn update(State(app): State<App>, who: ReqAuth, Path(id): Path<String>, body: Bytes) -> ApiResult<Response> {
    assistant_uuid(&id)?;
    let b = body_valid(&body, "AssistantPatch")?;
    config_valid(&b)?;
    let value = json!({
        "assistant_id": id, "graph_id": field(&b, "graph_id"), "config": field_obj(&b, "config"), "context": field_obj(&b, "context"),
        "metadata": field_obj(&b, "metadata"), "name": field(&b, "name"), "version": field(&b, "version"),
    });
    let (filter, value) = app.authorize(&who, "assistants", "update", value).await?;
    // as the reference: the graph checked before the assistant is read
    let graph_id = field_str(&b, "graph_id");
    if let Some(g) = graph_id
        && app.graphs.get(g).is_none()
    {
        return Err(app.graph_not_found(g));
    }
    let config_context = (field(&b, "config").is_some() || field(&b, "context").is_some()).then(|| sync_config_context(field(&b, "config"), field(&b, "context")));
    let metadata = value.get("metadata").and_then(Value::as_object);
    let (name, description) = (field_str(&b, "name"), field_str(&b, "description"));
    let updated = app
        .meta
        .assistant_update(&id, &mut |a: &mut Assistant| {
            if !passes(&a.metadata, filter.as_ref()) {
                return false;
            }
            if let Some(g) = graph_id {
                a.graph_id = g.into();
            }
            if let Some((config, context)) = &config_context {
                a.config = config.clone();
                a.context = context.clone();
            }
            if let Some(m) = metadata {
                a.metadata.extend(m.clone());
            }
            if let Some(n) = name {
                a.name = n.into();
            }
            if let Some(d) = description {
                a.description = Some(d.into());
            }
            true
        })
        .await?
        .ok_or_else(|| assistant_missing(&app, &id, ApiError::not_found(format!("Assistant {id} not found"))))?;
    Ok(ok(as_answer(&app, updated.to_json())))
}

/// The reference's answer when the assistant's runs to cancel cannot be read.
const CANCEL_IN_FLIGHT_FAILED: &str = "failed to cancel in-flight runs for assistant";

/// `DELETE /assistants/{id}[?delete_threads=true]`: the assistant's pending and running runs are
/// cancelled (`interrupt`, as upstream's); with `delete_threads`, also the threads whose
/// `metadata.assistant_id` is the assistant (those the request may delete).
pub async fn delete(State(app): State<App>, who: ReqAuth, Path(id): Path<String>, Query(q): Query<HashMap<String, String>>) -> ApiResult<Response> {
    let not_found = || assistant_missing(&app, &id, ApiError::not_found(format!("Assistant with ID {id} not found")));
    let failed = || format!("failed to delete assistant {id}");
    let a = authorized(&app, &who, &id, "delete").await.map_err(|e| e.as_failure_of(failed))?;
    let real = match &a {
        Some(a) => a.assistant_id.clone(),
        None if app.meta.assistant_get(&id).await.map_err(|e| ApiError::from(e).as_failure_of(failed))?.is_some() => return Err(not_found()),
        None => id.clone(),
    };
    if !app.meta.assistant_delete(&real).await.during(failed)? {
        return Err(not_found());
    }
    let reason = format!("assistant {real} was deleted");
    for r in &app.meta.assistant_runs_in_flight(&real).await.during(|| CANCEL_IN_FLIGHT_FAILED.into())? {
        crate::runs::cancel_run(&app, r, "interrupt", &reason).await;
    }
    let delete_threads = q.get("delete_threads").is_some_and(|v| v.eq_ignore_ascii_case("true"));
    if delete_threads {
        let (tfilter, _) = app.authorize(&who, "threads", "delete", json!({"assistant_id": real})).await.unwrap_or((None, Value::Null));
        for t in app.meta.threads_of_assistant(&real).await.during(|| CANCEL_IN_FLIGHT_FAILED.into())? {
            if !passes(&t.metadata, tfilter.as_ref()) {
                tracing::warn!(thread_id = %t.thread_id, assistant_id = %real, "not allowed to delete thread of deleted assistant");
                continue;
            }
            for r in app.meta.run_list(&t.thread_id).await?.iter().filter(|r| r.status.is_active()) {
                crate::runs::cancel_run(&app, r, "interrupt", &reason).await;
            }
            crate::runs::delete_thread_data(&app, &t.thread_id).await?;
        }
    }
    Ok(no_content())
}

pub async fn versions(State(app): State<App>, who: ReqAuth, Path(id): Path<String>, body: Bytes) -> ApiResult<Response> {
    assistant_uuid(&id)?;
    let b = body_valid(&body, "AssistantVersionsSearchRequest")?;
    let (filter, _) = app.authorize(&who, "assistants", "read", json!({"assistant_id": id})).await?;
    let versions = app
        .meta
        .assistant_versions(&id, &|a: &Assistant| passes(&a.metadata, filter.as_ref()))
        .await?
        .ok_or_else(|| app.worded(ApiError::not_found_generic(), || format!("Assistant {id} not found")))?;
    let md = field(&b, "metadata").cloned();
    let (limit, offset) = (field_i64(&b, "limit", 10).max(0) as usize, field_i64(&b, "offset", 0).max(0) as usize);
    let rows: Vec<Value> = versions
        .iter()
        .filter(|v| md.as_ref().is_none_or(|m| contains(&Value::Object(v.metadata.clone()), m)))
        .skip(offset)
        .take(limit)
        .map(|v| as_answer(&app, v.to_json(&id)))
        .collect();
    Ok(ok(Value::Array(rows)))
}

pub async fn set_latest(State(app): State<App>, who: ReqAuth, Path(id): Path<String>, body: Bytes) -> ApiResult<Response> {
    assistant_uuid(&id)?;
    let b = body_valid(&body, "AssistantVersionChange")?;
    let version = field_i64(&b, "version", 0);
    let (filter, _) = app.authorize(&who, "assistants", "update", json!({"assistant_id": id, "version": version})).await?;
    match app.meta.assistant_set_latest(&id, version, &|a: &Assistant| passes(&a.metadata, filter.as_ref())).await? {
        SetLatest::Set(a) => Ok(ok(as_answer(&app, a.to_json()))),
        SetLatest::NoAssistant => Err(app.worded(ApiError::not_found(format!("Assistant {id} not found")), || format!("assistant {id} version {version} not found"))),
        SetLatest::NoVersion => Err(app.worded(ApiError::not_found(format!("Version {version} not found for assistant {id}")), || format!("assistant {id} version {version} not found"))),
    }
}

/// `xray` query value: `true` = every level, `false` = none, an integer = that many levels.
fn xray_level(q: &HashMap<String, String>) -> i64 {
    match q.get("xray").map(String::as_str) {
        Some("true") | Some("True") => -1,
        Some("false") | Some("False") | None => 0,
        Some(n) => n.parse().unwrap_or(0),
    }
}

async fn assistant_graph(app: &App, who: &ReqAuth, id: &str) -> ApiResult<(Assistant, Arc<Graph>)> {
    let a = authorized(app, who, id, "read").await?.ok_or_else(|| assistant_missing(app, id, ApiError::not_found_generic()))?;
    let g = app.graph(&a.graph_id)?;
    Ok((a, g))
}

pub async fn graph(State(app): State<App>, who: ReqAuth, Path(id): Path<String>, Query(q): Query<HashMap<String, String>>) -> ApiResult<Response> {
    // the one assistant route where a graph id names its default assistant (upstream's
    // `get_assistant_graph` resolves it with `get_assistant_id`)
    let (_, g) = assistant_graph(&app, &who, &app.assistant_id(&id)).await?;
    let drawn = quantum_agent::draw::get_graph(&g, xray_level(&q)).await.map_err(|e| ApiError::unprocessable(e.repr()))?;
    let nodes: Vec<Value> = drawn
        .nodes
        .values()
        .map(|n| {
            if n.id == quantum_agent::constants::END {
                return json!({"id": n.id});
            }
            let mut m = Map::new();
            m.insert("id".into(), json!(n.id));
            m.insert("type".into(), json!("runnable"));
            m.insert("data".into(), json!({"name": n.id}));
            if let Some(md) = &n.metadata {
                m.insert("metadata".into(), Value::Object(md.clone()));
            }
            Value::Object(m)
        })
        .collect();
    let edges: Vec<Value> = drawn
        .edges
        .iter()
        .map(|e| {
            let mut m = Map::new();
            m.insert("source".into(), json!(e.source));
            m.insert("target".into(), json!(e.target));
            if let Some(d) = &e.data {
                m.insert("data".into(), json!(d));
            }
            if e.conditional {
                m.insert("conditional".into(), json!(true));
            }
            Value::Object(m)
        })
        .collect();
    Ok(ok(json!({"nodes": nodes, "edges": edges})))
}

/// `{input,output,state,config,context}_schema` of a graph, titles prefixed with `prefix`.
fn graph_schemas(g: &Graph, input_title: &str, output_title: &str, state_title: &str) -> Map<String, Value> {
    let input = retitle(quantum_agent::draw::input_jsonschema(g), input_title);
    let output = retitle(quantum_agent::draw::output_jsonschema(g), output_title);
    // the state schema: every input/output field, optional (`default: null`)
    let mut props = Map::new();
    for s in [&input, &output] {
        if let Some(Value::Object(p)) = s.get("properties") {
            for (k, v) in p {
                if props.contains_key(k) {
                    continue;
                }
                let mut f = Map::new();
                f.insert("default".into(), Value::Null);
                if let Value::Object(fv) = v {
                    for (fk, fvv) in fv {
                        f.insert(fk.clone(), fvv.clone());
                    }
                }
                let mut sorted: Vec<(String, Value)> = f.into_iter().collect();
                sorted.sort_by(|a, b| a.0.cmp(&b.0));
                props.insert(k.clone(), Value::Object(sorted.into_iter().collect()));
            }
        }
    }
    let state = json!({"properties": props, "title": state_title, "type": "object"});
    let mut m = Map::new();
    m.insert("input_schema".into(), input);
    m.insert("output_schema".into(), output);
    m.insert("state_schema".into(), state);
    m.insert("config_schema".into(), json!({}));
    m.insert("context_schema".into(), Value::Null);
    m
}

/// A graph's input schema as `/assistants/{id}/schemas` reports it.
pub(crate) fn input_schema(g: &Graph, graph_id: &str) -> Value {
    retitle(quantum_agent::draw::input_jsonschema(g), &format!("{graph_id}_input"))
}

/// Name the schema `title` unless the graph names its own state schema (e.g. a prebuilt
/// agent's `AgentState`): the engine's defaults are `LangGraphInput`/`LangGraphOutput`.
fn retitle(mut s: Value, title: &str) -> Value {
    if let Value::Object(m) = &mut s {
        let named = m.get("title").and_then(Value::as_str).is_some_and(|t| !matches!(t, "LangGraphInput" | "LangGraphOutput"));
        if !named {
            m.insert("title".into(), json!(title));
        }
    }
    s
}

pub async fn schemas(State(app): State<App>, who: ReqAuth, Path(id): Path<String>) -> ApiResult<Response> {
    let (a, g) = assistant_graph(&app, &who, &id).await?;
    let gid = &a.graph_id;
    let mut m = Map::new();
    m.insert("graph_id".into(), json!(gid));
    m.extend(graph_schemas(&g, &format!("{gid}_input"), &format!("{gid}_output"), &format!("{gid}_state")));
    Ok(ok(Value::Object(m)))
}

/// `{namespace: schemas}` of the subgraph nodes (`recurse`: nested ones as `a|b`).
fn collect_subgraphs(g: &Graph, prefix: &str, recurse: bool, out: &mut Map<String, Value>) {
    for (name, node) in &g.nodes {
        if let Some((sub, _)) = &node.subgraph {
            let ns = if prefix.is_empty() { name.clone() } else { format!("{prefix}|{name}") };
            out.insert(ns.clone(), Value::Object(graph_schemas(sub, "LangGraphInput", "LangGraphOutput", "LangGraphState")));
            if recurse {
                collect_subgraphs(sub, &ns, recurse, out);
            }
        }
    }
}

async fn subgraphs_impl(app: &App, who: &ReqAuth, id: &str, ns: Option<&str>, q: &HashMap<String, String>) -> ApiResult<Response> {
    let (_, g) = assistant_graph(app, who, id).await?;
    let recurse = matches!(q.get("recurse").map(String::as_str), Some("true") | Some("True") | Some("1"));
    let mut all = Map::new();
    collect_subgraphs(&g, "", recurse || ns.is_some(), &mut all);
    if let Some(ns) = ns {
        all.retain(|k, _| k == ns);
    }
    Ok(ok(Value::Object(all)))
}

pub async fn subgraphs(State(app): State<App>, who: ReqAuth, Path(id): Path<String>, Query(q): Query<HashMap<String, String>>) -> ApiResult<Response> {
    subgraphs_impl(&app, &who, &id, None, &q).await
}

pub async fn subgraphs_ns(
    State(app): State<App>,
    who: ReqAuth,
    Path((id, ns)): Path<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult<Response> {
    subgraphs_impl(&app, &who, &id, Some(&ns), &q).await
}
