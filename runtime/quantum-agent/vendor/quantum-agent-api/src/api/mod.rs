//! HTTP routes (the paths and shapes `langgraph_sdk` uses).

use axum::Router;
use axum::http::{HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use bytes::Bytes;
use serde_json::{Map, Value, json};

use crate::error::{ApiError, ApiResult};
use crate::state::{App, ReqAuth};

pub(crate) mod assistants;
pub(crate) mod crons;
pub(crate) mod meta;
pub(crate) mod runs;
pub(crate) mod store;
pub(crate) mod threads;
mod transcript;

/// The server's router: the API routes (groups per `http` options, custom auth on the protected
/// ones), custom routes, a request body limit, CORS, request ids, a trace span per request, and
/// panics answered as 500.
pub fn router(app: App, custom: Option<Router>) -> Router {
    base_router(app, custom, true)
}

/// The worker-only router (`serve_worker`, upstream's `queue_entrypoint`): `/ok` and `/metrics`
/// only — the health check and the autoscaling gauges. Everything else answers 404.
pub fn worker_router(app: App, custom: Option<Router>) -> Router {
    base_router(app, custom, false)
}

/// The router shared by [`router`] and [`worker_router`]: with `api` the full API, without it
/// just the health and metrics routes.
fn base_router(app: App, custom: Option<Router>, api: bool) -> Router {
    let limit = app.settings.max_body_bytes;
    let opts = app.http_cfg.clone();
    let log_headers = opts.logging_headers.clone();
    let protected = if api {
        protected_routes(app.clone()).layer(axum::middleware::from_fn_with_state(
            app.clone(),
            auth_middleware,
        ))
    } else {
        Router::new()
    };
    let mut shadowable = Router::new();
    let mut unshadowable = Router::new();
    if opts.disable_meta {
        shadowable = shadowable
            .route("/ok", get(health_disabled))
            .route("/", get(root_ok_disabled));
    } else if api {
        shadowable = shadowable
            .route("/", get(root_ok))
            .route("/info", get(info));
        unshadowable = unshadowable
            .route("/ok", get(health))
            .route("/metrics", get(metrics))
            .route("/docs", get(meta::docs))
            .route("/openapi.json", get(meta::openapi));
    } else {
        unshadowable = unshadowable
            .route("/ok", get(health))
            .route("/metrics", get(metrics));
    }
    let inner: Router = shadowable.with_state(app.clone()).merge(protected);
    // custom routes win over the core ones (a path they serve with another method falls through)
    let inner = match custom {
        Some(user) => {
            let user = if opts.enable_custom_route_auth {
                user.layer(axum::middleware::from_fn_with_state(
                    app.clone(),
                    custom_auth_middleware,
                ))
            } else {
                user
            };
            let core = inner.clone();
            let core2 = inner;
            user.fallback_service(core).method_not_allowed_fallback(
                move |req: axum::extract::Request| {
                    let core = core2.clone();
                    async move {
                        tower::ServiceExt::oneshot(core, req)
                            .await
                            .unwrap_or_else(|e| match e {})
                    }
                },
            )
        }
        None => inner,
    };
    let mut all: Router = unshadowable.with_state(app.clone()).fallback_service(inner);
    if let Some(prefix) = &opts.mount_prefix {
        // the API under the prefix, health checks at the root too
        all = Router::new()
            .route("/ok", get(health))
            .with_state(app.clone())
            .nest_service(prefix, all);
    }
    all.layer(axum::extract::DefaultBodyLimit::max(limit))
        .layer(axum::middleware::from_fn(metrics_middleware))
        .layer(axum::middleware::from_fn_with_state(std::sync::Arc::new(opts.cors_effective()), crate::http::cors_middleware))
        .layer(tower_http::catch_panic::CatchPanicLayer::new())
        .layer(
            tower_http::trace::TraceLayer::new_for_http()
                .make_span_with(move |req: &axum::http::Request<_>| {
                    let id = req.headers().get("x-request-id").and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
                    // `http.logging_headers`: request headers included in the request log
                    let logged: Vec<String> = req
                        .headers()
                        .iter()
                        .filter(|(k, _)| log_headers.matches(k.as_str()))
                        .map(|(k, v)| format!("{k}={}", v.to_str().unwrap_or("")))
                        .collect();
                    tracing::info_span!("request", method = %req.method(), path = %req.uri().path(), request_id = %id, req_header = %logged.join(","))
                })
                .on_response(tower_http::trace::DefaultOnResponse::new().level(tracing::Level::INFO)),
        )
        .layer(tower_http::request_id::PropagateRequestIdLayer::x_request_id())
        .layer(tower_http::request_id::SetRequestIdLayer::x_request_id(tower_http::request_id::MakeRequestUuid))
}

/// Counts every request and its latency (`lg_api_http_requests_total` — the counter always
/// records; `lg_api_http_requests_latency` — the histogram, the UI metric set).
async fn metrics_middleware(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let start = std::time::Instant::now();
    let res = next.run(req).await;
    crate::metrics::HTTP_REQUESTS_TOTAL.add_ui(1);
    crate::metrics::HTTP_REQUESTS_LATENCY.observe(start.elapsed().as_secs_f64());
    res
}

/// Custom routes with `enable_custom_route_auth`: every one is authenticated (also `/info` and
/// `/`, which they may shadow).
async fn custom_auth_middleware(
    state: axum::extract::State<App>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    authenticate(state, req, next, false).await
}

/// Authenticate a request to a protected route (custom auth), attaching the user as
/// [`ReqAuth`]; without custom auth the request goes through unauthenticated.
async fn auth_middleware(
    state: axum::extract::State<App>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    authenticate(state, req, next, true).await
}

async fn authenticate(
    axum::extract::State(app): axum::extract::State<App>,
    mut req: axum::extract::Request,
    next: axum::middleware::Next,
    public_paths: bool,
) -> Response {
    let Some(auth) = app.auth.clone() else {
        let h = req.headers().get("x-encryption-context").cloned();
        return crate::encryption::scope_request(&app, h, None, next.run(req)).await;
    };
    // public paths, and relative webhooks this server calls on itself (the reference's
    // in-process `/noauth` transport)
    let loopback = req
        .headers()
        .get(crate::webhook::LOOPBACK_HEADER)
        .is_some_and(|v| v.as_bytes() == app.settings.webhooks.loopback_secret.as_bytes());
    if loopback || (public_paths && crate::auth::is_public(req.method(), req.uri().path())) {
        return next.run(req).await;
    }
    let areq = crate::auth::AuthRequest {
        method: req.method().clone(),
        path: req.uri().path().to_string(),
        headers: req.headers().clone(),
        query_params: url::form_urlencoded::parse(req.uri().query().unwrap_or_default().as_bytes())
            .into_owned()
            .collect(),
        authorization: req
            .headers()
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .map(String::from),
    };
    match auth.authenticate_request(areq).await {
        Ok(user) => {
            let user = std::sync::Arc::new(user);
            req.extensions_mut().insert(ReqAuth(Some(user.clone())));
            let h = req.headers().get("x-encryption-context").cloned();
            crate::encryption::scope_request(&app, h, Some(user), next.run(req)).await
        }
        Err(resp) => *resp,
    }
}

/// `GET /ok`: liveness; with `?check_db=1` also the data stores (Postgres, Redis; each within
/// 3 s, the reference's `HEALTHCHECK_TIMEOUT_SECONDS`) and the background loops (running,
/// making progress). As the reference: `{"ok", "services": {name: "healthy" | "unhealthy"}}`,
/// 500 when a check failed. The in-memory runtime has no data dependency to probe
/// (`services: {}`, as upstream's).
async fn health(
    axum::extract::State(app): axum::extract::State<App>,
    uri: axum::http::Uri,
) -> Response {
    let check = uri.query().is_some_and(|q| {
        q.split('&')
            .any(|p| matches!(p, "check_db=1" | "check_db=true"))
    });
    if !check {
        return axum::Json(json!({"ok": true, "services": {}})).into_response();
    }
    const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);
    let timed = |name: &'static str, r: Result<Result<(), String>, tokio::time::error::Elapsed>| {
        (name, r.unwrap_or_else(|_| Err("timed out".into())))
    };
    let mut results: Vec<(&'static str, Result<(), String>)> = Vec::new();
    if app.meta.is_postgres_runtime() {
        results.push(timed(
            "postgres",
            tokio::time::timeout(TIMEOUT, app.meta.ping()).await,
        ));
    }
    if let Some(c) = &app.cluster {
        match tokio::time::timeout(TIMEOUT, c.ping()).await {
            Ok((name, r)) => results.push((name, r)),
            Err(_) => results.push(("cluster", Err("timed out".into()))),
        }
    }
    let problems = app.loops.problems();
    if !problems.is_empty() {
        results.push(("background_workers", Err(problems.join("; "))));
    }
    let mut services = Map::new();
    let mut failed = false;
    for (name, r) in results {
        if let Err(e) = &r {
            tracing::warn!(service = name, error = %e, "Healthcheck failed");
            failed = true;
        }
        services.insert(
            name.into(),
            json!(if r.is_ok() { "healthy" } else { "unhealthy" }),
        );
    }
    let status = if failed {
        StatusCode::INTERNAL_SERVER_ERROR
    } else {
        StatusCode::OK
    };
    (
        status,
        axum::Json(json!({"ok": !failed, "services": services})),
    )
        .into_response()
}

async fn health_disabled() -> Response {
    axum::Json(json!({"ok": true})).into_response()
}

/// The root health when metadata routes are disabled (`health_disabled`'s body; upstream serves
/// the alias on the same handler — the difference only shows up when a custom app mounts `/`).
async fn root_ok_disabled() -> Response {
    axum::Json(json!({"ok": true})).into_response()
}

async fn root_ok(app: axum::extract::State<App>, uri: axum::http::Uri) -> Response {
    // the root health is `/ok`'s alias for load balancers: the same body, `check_db` included
    health(app, uri).await
}

/// `GET /metrics[?format=json]`: run queue and worker gauges, Prometheus text by default (the
/// reference's `lg_api_*` names), or the reference's JSON snapshot.
async fn metrics(
    axum::extract::State(app): axum::extract::State<App>,
    uri: axum::http::Uri,
) -> Response {
    let active = match app.meta.run_list_active().await {
        Ok(a) => a,
        Err(e) => return crate::error::ApiError::from(e).into_response(),
    };
    let now = chrono::Utc::now();
    let mut waits: Vec<f64> = active
        .iter()
        .filter(|r| r.status == crate::model::RunStatus::Pending)
        .filter_map(|r| crate::crons::parse_iso(&r.created_at))
        .map(|t| (now - t).num_milliseconds() as f64 / 1000.0)
        .collect();
    waits.sort_by(f64::total_cmp);
    let pending = active
        .iter()
        .filter(|r| r.status == crate::model::RunStatus::Pending)
        .count();
    let running = active.len() - pending;
    let max_wait = waits.last().copied();
    let med_wait = (!waits.is_empty()).then(|| {
        let h = waits.len() / 2;
        if waits.len() % 2 == 1 {
            waits[h]
        } else {
            (waits[h - 1] + waits[h]) / 2.0
        }
    });
    let json_fmt = uri
        .query()
        .is_some_and(|q| q.split('&').any(|p| p == "format=json"));
    let max = app.workers_max;
    let available = app.worker_slots.available_permits();
    let active_here = app
        .workers_active
        .load(std::sync::atomic::Ordering::Relaxed);
    let pool = app.meta.pool_status();
    if json_fmt {
        let mut j = json!({
            "queue": {"n_pending": pending, "n_running": running, "pending_runs_wait_time_max_secs": max_wait,
                      "pending_runs_wait_time_med_secs": med_wait, "pending_unblocked_runs_wait_time_max_secs": max_wait},
            "workers": {"max": max, "active": active_here, "available": available},
        });
        if let Some(o) = j.as_object_mut() {
            for (k, v) in crate::metrics::histograms_json(&crate::metrics::prefix()) {
                o.insert(k, v);
            }
        }
        return axum::Json(j).into_response();
    }
    let p = crate::metrics::prefix();
    let mut text = String::new();
    let mut gauge = |name: &str, help: &str, v: f64| {
        text.push_str(&format!(
            "# HELP {p}{name} {help}\n# TYPE {p}{name} gauge\n{p}{name} {v}\n"
        ));
    };
    gauge(
        "num_pending_runs",
        "The number of runs currently pending.",
        pending as f64,
    );
    gauge(
        "num_running_runs",
        "The number of runs currently running.",
        running as f64,
    );
    gauge(
        "pending_runs_wait_time_max",
        "The maximum time a run has been pending, in seconds.",
        max_wait.unwrap_or(0.0),
    );
    gauge(
        "pending_runs_wait_time_med",
        "The median pending wait time, in seconds.",
        med_wait.unwrap_or(0.0),
    );
    gauge(
        "workers_max",
        "The number of runs this instance executes at once (`N_JOBS_PER_WORKER`).",
        max as f64,
    );
    gauge(
        "workers_active",
        "The number of runs executing on this instance.",
        active_here as f64,
    );
    gauge(
        "workers_available",
        "Run slots on this instance that are free.",
        available as f64,
    );
    // the Postgres pool (the reference's `lg_api_pg_pool_*`): max/size/available here, the
    // queued/error counters in the metrics module
    gauge(
        "pg_pool_max",
        "Maximum Postgres connection pool size.",
        pool.max as f64,
    );
    gauge(
        "pg_pool_size",
        "Connections currently managed by the Postgres pool.",
        pool.size as f64,
    );
    gauge(
        "pg_pool_available",
        "Idle connections in the Postgres pool.",
        pool.available as f64,
    );
    gauge(
        "pg_pool_waiting",
        "Requests waiting for a Postgres connection.",
        pool.waiting as f64,
    );
    // the Redis "pool": this server multiplexes one connection (`ConnectionManager`) rather
    // than a pool, so the pool gauges read as one connection in use (upstream's pool of
    // `REDIS_MAX_CONNECTIONS` does not apply)
    gauge("redis_pool_max", "Maximum Redis connection pool size.", 1.0);
    gauge(
        "redis_pool_size",
        "Redis connections currently in use.",
        1.0,
    );
    gauge(
        "redis_pool_available",
        "Idle connections in the Redis pool.",
        0.0,
    );
    text.push_str(&crate::metrics::counters_prometheus(&p));
    let lost = crate::cluster::STREAMING_DATA_LOSS.load(std::sync::atomic::Ordering::Relaxed);
    text.push_str(&format!(
        "# HELP {p}streaming_data_loss_counter Run events the shared stream log could not take.\n# TYPE {p}streaming_data_loss_counter counter\n{p}streaming_data_loss_counter {lost}\n"
    ));
    (
        [(
            axum::http::header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        text,
    )
        .into_response()
}

/// The API route groups enabled by the `http` options.
fn protected_routes(app: App) -> Router {
    let o = app.http_cfg.clone();
    let mut r: Router<App> = Router::new();
    if !o.disable_assistants {
        r = r
            .route("/assistants", post(assistants::create))
            .route("/assistants/search", post(assistants::search))
            .route("/assistants/count", post(assistants::count))
            .route(
                "/assistants/{id}",
                get(assistants::get_one)
                    .patch(assistants::update)
                    .delete(assistants::delete),
            )
            .route("/assistants/{id}/graph", get(assistants::graph))
            .route("/assistants/{id}/schemas", get(assistants::schemas))
            .route("/assistants/{id}/subgraphs", get(assistants::subgraphs))
            .route(
                "/assistants/{id}/subgraphs/{ns}",
                get(assistants::subgraphs_ns),
            )
            .route("/assistants/{id}/versions", post(assistants::versions))
            .route("/assistants/{id}/latest", post(assistants::set_latest));
    }
    if !o.disable_threads {
        r = r
            .route("/threads", post(threads::create))
            .route("/threads/search", post(threads::search))
            .route("/threads/count", post(threads::count))
            .route("/threads/prune", post(threads::prune))
            .route(
                "/threads/{id}",
                get(threads::get_one)
                    .patch(threads::update)
                    .delete(threads::delete),
            )
            .route("/threads/{id}/copy", post(threads::copy))
            .route(
                "/threads/{id}/state",
                get(threads::get_state).post(threads::update_state),
            )
            .route("/threads/{id}/transcript", get(transcript::get))
            .route(
                "/threads/{id}/state/checkpoint",
                post(threads::get_state_at_body),
            )
            .route(
                "/threads/{id}/state/{checkpoint_id}",
                get(threads::get_state_at),
            )
            .route(
                "/threads/{id}/history",
                post(threads::history).get(threads::history_get),
            )
            .route("/threads/{id}/stream", get(threads::join_stream))
            .route("/threads/{id}/storage", get(meta::thread_storage));
    }
    if !o.disable_runs {
        r = r
            .route("/threads/{id}/runs", post(runs::create).get(runs::list))
            .route("/threads/{id}/runs/stream", post(runs::stream))
            .route("/threads/{id}/runs/wait", post(runs::wait))
            .route(
                "/threads/{id}/runs/{run_id}",
                get(runs::get_one).delete(runs::delete),
            )
            .route("/threads/{id}/runs/{run_id}/cancel", post(runs::cancel))
            .route("/threads/{id}/runs/{run_id}/join", get(runs::join))
            .route("/threads/{id}/runs/{run_id}/stream", get(runs::join_stream))
            .route("/runs", post(runs::create_stateless))
            .route("/runs/stream", post(runs::stream_stateless))
            .route("/runs/wait", post(runs::wait_stateless))
            .route("/runs/batch", post(runs::batch))
            .route("/runs/cancel", post(runs::cancel_many))
            .route("/runs/crons", post(crons::create))
            .route("/runs/crons/search", post(crons::search))
            .route("/runs/crons/count", post(crons::count))
            .route(
                "/runs/crons/{cron_id}",
                get(crons::get_one)
                    .patch(crons::update)
                    .delete(crons::delete),
            )
            .route("/threads/{id}/runs/crons", post(crons::create_for_thread));
    }
    if !o.disable_store {
        r = r
            .route(
                "/store/items",
                get(store::get_item)
                    .put(store::put_item)
                    .delete(store::delete_item),
            )
            .route("/store/items/search", post(store::search))
            .route("/store/namespaces", post(store::namespaces));
    }
    if !o.disable_ui {
        r = r.merge(crate::ui::routes());
    }
    if meta::profiling_enabled() {
        r = r.route("/profile", get(meta::profile));
    }
    if !o.disable_mcp {
        r = r.merge(crate::mcp::routes());
    }
    if !o.disable_runs && !o.disable_event_streaming {
        r = r.merge(crate::event_streaming::routes());
    }
    if !o.disable_a2a {
        r = r.merge(crate::a2a::routes());
    }
    r.with_state(app)
}

async fn info() -> axum::Json<Value> {
    axum::Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "langgraph_py_version": quantum_agent::UPSTREAM_VERSION,
        "flags": {"assistants": true, "crons": true, "langsmith": false},
        "metadata": {},
    }))
}

/// Upstream's `validate_uuid`.
pub(crate) fn validate_uuid(id: &str, what: &str) -> ApiResult<()> {
    uuid::Uuid::parse_str(id)
        .map(drop)
        .map_err(|_| ApiError::unprocessable(format!("Invalid {what} ID: must be a UUID")))
}

/// Request body schemas embedded for compatible validation.
static REQUEST_SCHEMAS: std::sync::LazyLock<
    std::collections::HashMap<String, jsonschema::Validator>,
> = std::sync::LazyLock::new(|| {
    let all: Map<String, Value> = serde_json::from_str(include_str!("request_schemas.json"))
        .expect("request_schemas.json parses");
    all.into_iter()
        .map(|(name, s)| {
            (
                name,
                jsonschema::validator_for(&s).expect("request schema compiles"),
            )
        })
        .collect()
});

/// A JSON request body as upstream's `request.json(schema)` reads it: JSON (else 422 `Invalid
/// JSON in request body`), valid under its request `schema` (else 422 with the validator's first
/// error).
pub(crate) fn body_valid_value(body: &Bytes, schema: &str) -> ApiResult<Value> {
    let b: Value = serde_json::from_slice(body)
        .map_err(|_| ApiError::unprocessable("Invalid JSON in request body"))?;
    valid_under(&b, schema)?;
    Ok(b)
}

pub(crate) fn valid_under(v: &Value, schema: &str) -> ApiResult<()> {
    // upstream's validator (jsonschema_rs 0.44) reports the first invalid property in sorted key
    // order; this crate walks the instance's order, so validate a key-sorted copy
    let mut sorted = v.clone();
    sorted.sort_all_objects();
    REQUEST_SCHEMAS[schema]
        .validate(&sorted)
        .map_err(|e| ApiError::unprocessable(validation_error(&e)))
}

pub(crate) fn body_valid(body: &Bytes, schema: &str) -> ApiResult<Map<String, Value>> {
    let Value::Object(b) = body_valid_value(body, schema)? else {
        unreachable!("{schema} requires an object")
    };
    Ok(b)
}

/// `str(jsonschema_rs.ValidationError)`: the message, the failing keyword with its schema path
/// and the instance path, as `["key"]` / `[index]` segments.
fn validation_error(e: &jsonschema::ValidationError) -> String {
    use jsonschema::error::{TypeKind, ValidationErrorKind as K};
    use jsonschema::paths::LocationSegment as S;
    let path = |segs: Vec<S>| -> String {
        segs.into_iter()
            .map(|s| match s {
                S::Property(p) => format!("[{}]", Value::String(p.into_owned())),
                S::Index(i) => format!("[{i}]"),
            })
            .collect()
    };
    let mut schema: Vec<S> = e.schema_path().iter().collect();
    let keyword = schema.pop().map(|k| k.to_string()).unwrap_or_default();
    let message = match e.kind() {
        // upstream's validator names the types in alphabetical order
        K::Type {
            kind: TypeKind::Multiple(types),
        } => {
            let mut names: Vec<String> = types.iter().map(|t| format!("\"{t}\"")).collect();
            names.sort();
            format!("{} is not of types {}", e.instance(), names.join(", "))
        }
        _ => e.to_string(),
    };
    crate::jsonfmt::schema_error(
        &message,
        &keyword,
        &format!("schema{}", path(schema)),
        &path(e.instance_path().iter().collect()),
        e.instance().as_ref(),
    )
}

/// Python's `int(s)` in base 10, ASCII digits only (Python also takes other Unicode decimal
/// digits): the value saturated to `i128` and its `str`, or Python's `ValueError` message.
pub(crate) fn py_int(s: &str) -> Result<(i128, String), String> {
    let t = s.trim();
    let (negative, digits) = match t.strip_prefix('-') {
        Some(d) => (true, d),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let well_formed = !digits.is_empty()
        && !digits.starts_with('_')
        && !digits.ends_with('_')
        && !digits.contains("__")
        && digits.chars().all(|c| c.is_ascii_digit() || c == '_');
    if !well_formed {
        return Err(format!(
            "invalid literal for int() with base 10: {}",
            py_repr(s)
        ));
    }
    let digits = digits.replace('_', "");
    if digits.len() > 4300 {
        return Err(format!(
            "Exceeds the limit (4300 digits) for integer string conversion: value has {} digits; use sys.set_int_max_str_digits() to increase the limit",
            digits.len()
        ));
    }
    let digits = match digits.trim_start_matches('0') {
        "" => "0",
        d => d,
    };
    let text = if negative && digits != "0" {
        format!("-{digits}")
    } else {
        digits.to_string()
    };
    let value = text
        .parse()
        .unwrap_or(if negative { i128::MIN } else { i128::MAX });
    Ok((value, text))
}

/// Python's `repr` of a string.
fn py_repr(s: &str) -> String {
    let q = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::from(q);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == q => {
                out.push('\\');
                out.push(c);
            }
            // approximates `not str.isprintable()`: controls, separators other than the space, the common format characters
            c if c.is_control()
                || (c.is_whitespace() && c != ' ')
                || matches!(c, '\u{ad}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2064}' | '\u{feff}') =>
            {
                let n = c as u32;
                out.push_str(&if n < 0x100 {
                    format!("\\x{n:02x}")
                } else if n < 0x10000 {
                    format!("\\u{n:04x}")
                } else {
                    format!("\\U{n:08x}")
                });
            }
            c => out.push(c),
        }
    }
    out.push(q);
    out
}

/// A non-null field.
pub(crate) fn field<'a>(m: &'a Map<String, Value>, k: &str) -> Option<&'a Value> {
    m.get(k).filter(|v| !v.is_null())
}

pub(crate) fn field_str<'a>(m: &'a Map<String, Value>, k: &str) -> Option<&'a str> {
    field(m, k).and_then(Value::as_str)
}

pub(crate) fn field_i64(m: &Map<String, Value>, k: &str, default: i64) -> i64 {
    field(m, k).and_then(Value::as_i64).unwrap_or(default)
}

pub(crate) fn field_obj(m: &Map<String, Value>, k: &str) -> Map<String, Value> {
    field(m, k)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

pub(crate) fn str_list(v: Option<&Value>) -> Option<Vec<String>> {
    v.and_then(Value::as_array).map(|a| {
        a.iter()
            .filter_map(|x| x.as_str().map(String::from))
            .collect()
    })
}

/// A record (thread, assistant, run, cron) as the runtime answers it: on Postgres, as upstream's
/// Postgres runtime lays it out ([`crate::pg::as_read`]).
#[cfg_attr(not(feature = "postgres"), allow(unused_variables, unused_mut))]
pub(crate) fn as_answer(app: &App, mut v: Value) -> Value {
    #[cfg(feature = "postgres")]
    if app.meta.is_postgres_runtime() {
        crate::pg::as_read(&mut v);
    }
    v
}

/// Upstream's `get_pagination_headers`: with more matches, its total is the next offset + 1.
pub(crate) fn pagination_headers(
    offset: usize,
    limit: usize,
    len: usize,
    more: bool,
) -> Vec<(&'static str, String)> {
    if more {
        vec![
            ("x-pagination-total", (offset + limit + 1).to_string()),
            ("x-pagination-next", (offset + limit).to_string()),
        ]
    } else {
        vec![("x-pagination-total", (offset + len).to_string())]
    }
}

/// A JSON response with extra headers.
pub(crate) fn json_with(status: StatusCode, v: Value, headers: &[(&str, String)]) -> Response {
    let mut r = Response::new(axum::body::Body::from(crate::jsonfmt::dumps(&v)));
    *r.status_mut() = status;
    let h = r.headers_mut();
    h.insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    for (k, val) in headers {
        if let (Ok(k), Ok(v)) = (HeaderName::try_from(*k), HeaderValue::from_str(val)) {
            h.insert(k, v);
        }
    }
    r
}

pub(crate) fn ok(v: Value) -> Response {
    json_with(StatusCode::OK, v, &[])
}

pub(crate) fn no_content() -> Response {
    StatusCode::NO_CONTENT.into_response()
}

pub(crate) fn cmp_json(a: &Value, b: &Value) -> std::cmp::Ordering {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x
            .as_f64()
            .partial_cmp(&y.as_f64())
            .unwrap_or(std::cmp::Ordering::Equal),
        (Value::String(x), Value::String(y)) => x.cmp(y),
        _ => a.to_string().cmp(&b.to_string()),
    }
}
