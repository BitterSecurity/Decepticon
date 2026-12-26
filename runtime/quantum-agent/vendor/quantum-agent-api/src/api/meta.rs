//! Meta routes: `/openapi.json`, `/docs`, `/profile`, and `/threads/{id}/storage`.
//!
//! - `/openapi.json`: an OpenAPI 3.1 document of the routes this server mounts (generated from
//!   its route table; the reference serves its packaged spec), with `auth.openapi`
//!   (`securitySchemes`, `security`) merged in as upstream does.
//! - `/docs`: an API reference page rendering `/openapi.json`.
//! - `/profile?seconds=N` (mounted with `FF_PYSPY_PROFILING_ENABLED=true`, as upstream's; the
//!   duration is clamped to `FF_PYSPY_PROFILING_MAX_DURATION_SECS`, default 240): a CPU
//!   flamegraph (SVG) of the server process for N seconds — sampled in-process (upstream runs
//!   py-spy on its Python process).
//! - `/threads/{id}/storage`: bytes the thread's checkpoints occupy (checkpoints, channel values
//!   per channel, pending writes), the reference's shape.

use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value, json};

use crate::auth::ReqAuth;
use crate::error::{ApiError, ApiResult};
use crate::state::App;

/// (method, path, tag, summary) of the API routes.
const ROUTES: &[(&str, &str, &str, &str)] = &[
    ("post", "/assistants", "Assistants", "Create Assistant"),
    ("post", "/assistants/search", "Assistants", "Search Assistants"),
    ("post", "/assistants/count", "Assistants", "Count Assistants"),
    ("get", "/assistants/{assistant_id}", "Assistants", "Get Assistant"),
    ("patch", "/assistants/{assistant_id}", "Assistants", "Patch Assistant"),
    ("delete", "/assistants/{assistant_id}", "Assistants", "Delete Assistant"),
    ("get", "/assistants/{assistant_id}/graph", "Assistants", "Get Assistant Graph"),
    ("get", "/assistants/{assistant_id}/schemas", "Assistants", "Get Assistant Schemas"),
    ("get", "/assistants/{assistant_id}/subgraphs", "Assistants", "Get Assistant Subgraphs"),
    ("get", "/assistants/{assistant_id}/subgraphs/{namespace}", "Assistants", "Get Assistant Subgraphs by Namespace"),
    ("post", "/assistants/{assistant_id}/versions", "Assistants", "Get Assistant Versions"),
    ("post", "/assistants/{assistant_id}/latest", "Assistants", "Set Latest Assistant Version"),
    ("post", "/threads", "Threads", "Create Thread"),
    ("post", "/threads/search", "Threads", "Search Threads"),
    ("post", "/threads/count", "Threads", "Count Threads"),
    ("post", "/threads/prune", "Threads", "Prune Threads"),
    ("get", "/threads/{thread_id}", "Threads", "Get Thread"),
    ("patch", "/threads/{thread_id}", "Threads", "Patch Thread"),
    ("delete", "/threads/{thread_id}", "Threads", "Delete Thread"),
    ("post", "/threads/{thread_id}/copy", "Threads", "Copy Thread"),
    ("get", "/threads/{thread_id}/state", "Threads", "Get Thread State"),
    ("post", "/threads/{thread_id}/state", "Threads", "Update Thread State"),
    ("post", "/threads/{thread_id}/state/checkpoint", "Threads", "Get Thread State At Checkpoint"),
    ("get", "/threads/{thread_id}/state/{checkpoint_id}", "Threads", "Get Thread State At Checkpoint"),
    ("get", "/threads/{thread_id}/history", "Threads", "Get Thread History"),
    ("post", "/threads/{thread_id}/history", "Threads", "Get Thread History Post"),
    ("get", "/threads/{thread_id}/stream", "Threads", "Join Thread Stream"),
    ("get", "/threads/{thread_id}/storage", "Threads", "Get Thread Storage"),
    ("post", "/threads/{thread_id}/runs", "Thread Runs", "Create Background Run"),
    ("get", "/threads/{thread_id}/runs", "Thread Runs", "List Runs"),
    ("post", "/threads/{thread_id}/runs/stream", "Thread Runs", "Create Run, Stream Output"),
    ("post", "/threads/{thread_id}/runs/wait", "Thread Runs", "Create Run, Wait for Output"),
    ("get", "/threads/{thread_id}/runs/{run_id}", "Thread Runs", "Get Run"),
    ("delete", "/threads/{thread_id}/runs/{run_id}", "Thread Runs", "Delete Run"),
    ("post", "/threads/{thread_id}/runs/{run_id}/cancel", "Thread Runs", "Cancel Run"),
    ("get", "/threads/{thread_id}/runs/{run_id}/join", "Thread Runs", "Join Run"),
    ("get", "/threads/{thread_id}/runs/{run_id}/stream", "Thread Runs", "Join Run Stream"),
    ("post", "/runs", "Stateless Runs", "Create Background Run"),
    ("post", "/runs/stream", "Stateless Runs", "Create Run, Stream Output"),
    ("post", "/runs/wait", "Stateless Runs", "Create Run, Wait for Output"),
    ("post", "/runs/batch", "Stateless Runs", "Create Run Batch"),
    ("post", "/runs/cancel", "Thread Runs", "Cancel Runs"),
    ("post", "/runs/crons", "Crons", "Create Cron"),
    ("post", "/runs/crons/search", "Crons", "Search Crons"),
    ("post", "/runs/crons/count", "Crons", "Count Crons"),
    ("get", "/runs/crons/{cron_id}", "Crons", "Get Cron"),
    ("patch", "/runs/crons/{cron_id}", "Crons", "Update Cron"),
    ("delete", "/runs/crons/{cron_id}", "Crons", "Delete Cron"),
    ("post", "/threads/{thread_id}/runs/crons", "Crons", "Create Thread Cron"),
    ("put", "/store/items", "Store", "Store or update an item."),
    ("get", "/store/items", "Store", "Retrieve a single item."),
    ("delete", "/store/items", "Store", "Delete an item."),
    ("post", "/store/items/search", "Store", "Search for items within a namespace prefix."),
    ("post", "/store/namespaces", "Store", "List namespaces with optional match conditions."),
    ("post", "/mcp", "MCP", "MCP Post"),
    ("post", "/a2a/{assistant_id}", "A2A", "A2A JSON-RPC"),
    ("get", "/a2a/{assistant_id}", "A2A", "A2A Agent Card"),
    ("post", "/ui/{graph_id}", "UI", "Render UI"),
    ("get", "/ok", "System", "Health Check"),
    ("get", "/info", "System", "Server Information"),
    ("get", "/metrics", "System", "System Metrics"),
];

/// The OpenAPI document of this server.
pub fn spec(app: &App) -> Value {
    let o = &app.http_cfg;
    let mut paths = Map::new();
    for (method, path, tag, summary) in ROUTES {
        let skip = (tag.starts_with("Assistants") && o.disable_assistants)
            || (*tag == "Threads" && o.disable_threads)
            || ((tag.contains("Runs") || *tag == "Crons") && o.disable_runs)
            || (*tag == "Store" && o.disable_store)
            || (*tag == "MCP" && o.disable_mcp)
            || (*tag == "A2A" && o.disable_a2a)
            || (*tag == "UI" && o.disable_ui);
        if skip {
            continue;
        }
        let params: Vec<Value> = path
            .split('/')
            .filter_map(|seg| seg.strip_prefix('{').and_then(|s| s.strip_suffix('}')))
            .map(|p| json!({"name": p, "in": "path", "required": true, "schema": {"type": "string"}}))
            .collect();
        let mut op = json!({"tags": [tag], "summary": summary, "responses": {"200": {"description": "Success"}}});
        if !params.is_empty() {
            op["parameters"] = Value::Array(params);
        }
        if matches!(*method, "post" | "put" | "patch") {
            op["requestBody"] = json!({"content": {"application/json": {"schema": {"type": "object"}}}});
        }
        paths.entry(path.to_string()).or_insert_with(|| json!({}))[*method] = op;
    }
    let mut s = json!({
        "openapi": "3.1.0",
        "info": {"title": "QuantumAgent API", "version": env!("CARGO_PKG_VERSION")},
        "paths": paths,
    });
    // `auth.openapi`: security schemes and requirements
    if let Some(oa) = std::env::var("QUANTUM_AGENT_AUTH").ok().and_then(|a| serde_json::from_str::<Value>(&a).ok()).and_then(|a| a.get("openapi").cloned()) {
        if let Some(schemes) = oa.get("securitySchemes").or_else(|| oa.get("security_schemes")) {
            s["components"] = json!({"securitySchemes": schemes});
        }
        if let Some(sec) = oa.get("security") {
            s["security"] = sec.clone();
        }
    }
    s
}

pub async fn openapi(State(app): State<App>) -> Response {
    axum::Json(spec(&app)).into_response()
}

pub async fn docs() -> Response {
    let html = r#"<!doctype html>
<html><head><title>QuantumAgent API</title><meta charset="utf-8"/>
<meta name="viewport" content="width=device-width, initial-scale=1"/></head>
<body><script id="api-reference" data-url="./openapi.json"></script>
<script src="https://cdn.jsdelivr.net/npm/@scalar/api-reference"></script></body></html>"#;
    ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], html).into_response()
}

/// Whether `/profile` is mounted (`FF_PYSPY_PROFILING_ENABLED`).
pub fn profiling_enabled() -> bool {
    std::env::var("FF_PYSPY_PROFILING_ENABLED").is_ok_and(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

pub async fn profile(Query(q): Query<std::collections::HashMap<String, String>>) -> Response {
    if !profiling_enabled() {
        return (StatusCode::FORBIDDEN, axum::Json(json!({"error": "Profiling disabled"}))).into_response();
    }
    let Ok(seconds) = q.get("seconds").map(String::as_str).unwrap_or("15").parse::<i64>() else {
        return (StatusCode::BAD_REQUEST, axum::Json(json!({"error": "Invalid seconds"}))).into_response();
    };
    let max = std::env::var("FF_PYSPY_PROFILING_MAX_DURATION_SECS").ok().and_then(|v| v.parse::<i64>().ok()).unwrap_or(240).max(1);
    let seconds = seconds.max(1).min(max) as u64;
    #[cfg(feature = "profiling")]
    let svg = crate::profiling::flamegraph(seconds).await;
    #[cfg(not(feature = "profiling"))]
    let svg: Result<Vec<u8>, String> = Err(format!("built without `profiling` ({seconds} s)"));
    match svg {
        Ok(svg) => {
            let ts = chrono::Utc::now().timestamp();
            let mut r = ([(header::CONTENT_TYPE, "image/svg+xml")], svg).into_response();
            if let Ok(v) = format!("inline; filename=profile-{ts}.svg").parse() {
                r.headers_mut().insert(header::CONTENT_DISPOSITION, v);
            }
            r.headers_mut().insert(header::CACHE_CONTROL, axum::http::HeaderValue::from_static("no-store"));
            r
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, axum::Json(json!({"error": "profiling failed", "detail": e}))).into_response(),
    }
}

/// `GET /threads/{id}/storage`.
pub async fn thread_storage(State(app): State<App>, who: ReqAuth, Path(id): Path<String>) -> ApiResult<Response> {
    if uuid::Uuid::parse_str(&id).is_err() {
        return Err(ApiError::unprocessable("Invalid thread ID: must be a UUID"));
    }
    super::threads::authorized_thread(&app, &who, &id, "read", json!({})).await?;
    use quantum_agent::checkpoint::base::CheckpointConfig;
    let cfg = CheckpointConfig { thread_id: id.clone(), any_ns: true, ..Default::default() };
    let tuples = app.saver.list_tuples(Some(&cfg), None, None, None).await?;
    let mut by_channel: Map<String, Value> = Map::new();
    let mut seen_versions = std::collections::HashSet::new();
    let (mut ck_count, mut ck_bytes, mut w_count, mut w_bytes) = (0u64, 0u64, 0u64, 0u64);
    for t in &tuples {
        ck_count += 1;
        // the checkpoint record without its values (stored apart, per channel version)
        ck_bytes += serde_json::to_vec(&json!({
            "v": t.checkpoint.v, "id": t.checkpoint.id, "ts": t.checkpoint.ts, "channel_versions": t.checkpoint.channel_versions,
            "versions_seen": t.checkpoint.versions_seen, "metadata": t.metadata,
        }))
        .map(|b| b.len() as u64)
        .unwrap_or(0);
        for (ch, val) in &t.checkpoint.channel_values {
            let ver = t.checkpoint.channel_versions.get(ch).map(|v| v.to_string()).unwrap_or_default();
            if !seen_versions.insert((t.config.checkpoint_ns.clone(), ch.clone(), ver)) {
                continue;
            }
            let e = by_channel.entry(ch.clone()).or_insert_with(|| json!({"versions": 0, "bytes": 0}));
            e["versions"] = json!(e["versions"].as_u64().unwrap_or(0) + 1);
            e["bytes"] = json!(e["bytes"].as_u64().unwrap_or(0) + val.data.len() as u64);
        }
        for w in &t.pending_writes {
            w_count += 1;
            w_bytes += w.value.data.len() as u64;
        }
    }
    let ch_bytes: u64 = by_channel.values().map(|e| e["bytes"].as_u64().unwrap_or(0)).sum();
    let ch_count: u64 = by_channel.values().map(|e| e["versions"].as_u64().unwrap_or(0)).sum();
    Ok(axum::Json(json!({
        "thread_id": id,
        "total_bytes": ck_bytes + ch_bytes + w_bytes,
        "checkpoints": {"count": ck_count, "bytes": ck_bytes},
        "channel_values": {"count": ch_count, "bytes": ch_bytes, "by_channel": by_channel},
        "pending_writes": {"count": w_count, "bytes": w_bytes},
    }))
    .into_response())
}
