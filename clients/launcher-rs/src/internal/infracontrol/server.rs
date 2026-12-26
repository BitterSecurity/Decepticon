use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, Method, StatusCode, Uri, header};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{get, post};
use serde::{Deserialize, Serialize};
use tokio::sync::OwnedMutexGuard;

use super::registry::{Registry, RegistryEntry};
use super::{Allowlist, Backend, Context, Error, Handle, Logger, WorkloadState};
use crate::internal::platform::go::CancelFlag;
use crate::internal::platform::gojson::json_html_escape;

const NOT_ALLOWED: &str = "workload not in allowlist or contains illegal characters";

/// The HTTP API the agent calls. It binds a Unix domain socket and never TCP;
/// the langgraph-only bind mount of that socket is the capability grant.
pub struct Server {
    pub(super) backend: Arc<dyn Backend>,
    pub(super) allowlist: Allowlist,
    pub(super) registry: Registry,
    pub(super) logger: Logger,
}

/// `/v1/health` lists the allowlist so that an operator sees a wrong
/// `DECEPTICON_OPS_ALLOWLIST_EXTRA` without reading logs.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct HealthResponse {
    pub ok: bool,
    pub backend: String,
    pub allowlist: Vec<String>,
}

/// What a bulk engagement teardown stopped, and what stayed up.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct CleanupResponse {
    pub engagement: String,
    pub stopped: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub errors: BTreeMap<String, String>,
}

#[derive(Serialize)]
struct ErrorEnvelope<'a> {
    error: &'a str,
}

impl Server {
    #[must_use]
    pub fn new(backend: Arc<dyn Backend>, allowlist: Allowlist, logger: Logger) -> Arc<Self> {
        Arc::new(Self {
            backend,
            allowlist,
            registry: Registry::default(),
            logger,
        })
    }

    pub(super) fn router(self: &Arc<Self>) -> Router {
        Router::new()
            .route("/v1/health", get(health))
            .route("/v1/profiles", get(list))
            .route("/v1/profiles/{workload}/start", post(start))
            .route("/v1/profiles/{workload}/stop", post(stop))
            .route("/v1/engagements/{engagement}/cleanup", post(cleanup))
            .fallback(not_found)
            .method_not_allowed_fallback(method_not_allowed)
            .layer(middleware::from_fn(redirect_to_clean_path))
            .with_state(Arc::clone(self))
    }

    /// Runs compose off the request. The request has already been answered, so a
    /// disconnect cannot cancel a spawn halfway. The guard is held until the
    /// backend returns.
    fn start_in_background(
        self: Arc<Self>,
        guard: OwnedMutexGuard<()>,
        workload: String,
        engagement: String,
    ) {
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            let result = self
                .backend
                .start(&Context::background(), &workload, &engagement);
            let fields = [("workload", workload.as_str()), ("engagement", &engagement)];
            match result {
                Ok(handle) => {
                    self.registry.set(&workload, handle.state, &engagement);
                    let state = [("state", handle.state.as_str())];
                    self.logger
                        .info("opscontrol start ok", &[&fields[..], &state].concat());
                }
                Err(error) => {
                    self.fail(&workload, &engagement, "opscontrol start failed", &error);
                }
            }
        });
    }

    fn stop_in_background(
        self: Arc<Self>,
        guard: OwnedMutexGuard<()>,
        workload: String,
        engagement: String,
    ) {
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            match self.backend.stop(&Context::background(), &workload) {
                Ok(()) => {
                    self.registry
                        .set(&workload, WorkloadState::Stopped, &engagement);
                    self.logger.info(
                        "opscontrol stop ok",
                        &[("workload", &workload), ("engagement", &engagement)],
                    );
                }
                Err(error) => {
                    self.fail(&workload, &engagement, "opscontrol stop failed", &error);
                }
            }
        });
    }

    /// Records the unknown state so the agent sees a transition and stops
    /// waiting for a clean result.
    fn fail(&self, workload: &str, engagement: &str, message: &str, error: &Error) {
        self.registry
            .set(workload, WorkloadState::Unknown, engagement);
        self.logger.error(
            message,
            &[
                ("workload", workload),
                ("engagement", engagement),
                ("err", &error.to_string()),
            ],
        );
    }

    async fn begin_start(self: Arc<Self>, workload: String, engagement: String) -> Handle {
        let guard = self.registry.lock_for(&workload).lock_owned().await;
        // Checked under the lock, so a second request sees the first one's state
        // instead of starting the workload again.
        if let Some(entry) = self.registry.get(&workload)
            && matches!(
                entry.state,
                WorkloadState::Running | WorkloadState::Starting
            )
        {
            return recorded(workload, entry);
        }
        self.registry
            .set(&workload, WorkloadState::Starting, &engagement);
        let handle = Handle {
            workload: workload.clone(),
            state: WorkloadState::Starting,
            engagement_id: engagement.clone(),
        };
        self.start_in_background(guard, workload, engagement);
        handle
    }

    async fn begin_stop(self: Arc<Self>, workload: String) -> Handle {
        let guard = self.registry.lock_for(&workload).lock_owned().await;
        let mut engagement = String::new();
        if let Some(entry) = self.registry.get(&workload) {
            if matches!(
                entry.state,
                WorkloadState::Stopped | WorkloadState::Stopping
            ) {
                return recorded(workload, entry);
            }
            engagement = entry.engagement_id;
        }
        self.registry
            .set(&workload, WorkloadState::Stopping, &engagement);
        let handle = Handle {
            workload: workload.clone(),
            state: WorkloadState::Stopping,
            engagement_id: engagement.clone(),
        };
        self.stop_in_background(guard, workload, engagement);
        handle
    }

    async fn clean_up(self: Arc<Self>, ctx: Context, engagement: String) -> CleanupResponse {
        let mut response = CleanupResponse {
            stopped: Vec::new(),
            errors: BTreeMap::new(),
            engagement,
        };
        for workload in self.registry.workloads_for_engagement(&response.engagement) {
            let _guard = self.registry.lock_for(&workload).lock_owned().await;
            let (server, call_ctx, name) = (Arc::clone(&self), ctx.clone(), workload.clone());
            let stopped =
                tokio::task::spawn_blocking(move || server.backend.stop(&call_ctx, &name))
                    .await
                    .unwrap_or_else(|error| Err(Error::new(error.to_string())));
            match stopped {
                Ok(()) => {
                    self.registry.set(&workload, WorkloadState::Stopped, "");
                    response.stopped.push(workload);
                }
                Err(error) => {
                    let error = error.to_string();
                    self.logger.error(
                        "opscontrol cleanup stop failed",
                        &[
                            ("engagement", &response.engagement),
                            ("workload", &workload),
                            ("err", &error),
                        ],
                    );
                    response.errors.insert(workload, error);
                }
            }
        }
        response
    }
}

fn recorded(workload: String, entry: RegistryEntry) -> Handle {
    Handle {
        workload,
        state: entry.state,
        engagement_id: entry.engagement_id,
    }
}

async fn health(State(server): State<Arc<Server>>) -> Response {
    json(
        StatusCode::OK,
        &HealthResponse {
            ok: true,
            backend: server.backend.name().to_owned(),
            allowlist: server.allowlist.members(),
        },
    )
}

async fn list(State(server): State<Arc<Server>>) -> Response {
    json(StatusCode::OK, &server.registry.snapshot())
}

/// Answers at once with the registry state; a BHCE cold start takes minutes and
/// the agent learns of the result from `/v1/profiles`.
async fn start(State(server): State<Arc<Server>>, uri: Uri) -> Response {
    let workload = path_segment(&uri);
    if !server.allowlist.permits(&workload) {
        return json_error(StatusCode::BAD_REQUEST, NOT_ALLOWED);
    }
    let engagement = query_value(uri.query().unwrap_or(""), "engagement");
    let engagement = engagement.trim().to_owned();
    accepted(server.begin_start(workload, engagement)).await
}

async fn stop(State(server): State<Arc<Server>>, uri: Uri) -> Response {
    let workload = path_segment(&uri);
    if !server.allowlist.permits(&workload) {
        return json_error(StatusCode::BAD_REQUEST, NOT_ALLOWED);
    }
    accepted(server.begin_stop(workload)).await
}

async fn cleanup(State(server): State<Arc<Server>>, uri: Uri) -> Response {
    let engagement = path_segment(&uri);
    let valid = (1..=128).contains(&engagement.len())
        && engagement
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
    if !valid {
        return json_error(
            StatusCode::BAD_REQUEST,
            "engagement id contains illegal characters",
        );
    }
    // Unlike start and stop, this teardown belongs to its request.
    let (ctx, cancel) = Context::background().with_cancel();
    let _cancel = CancelOnDrop(cancel);
    accepted(server.clean_up(ctx, engagement)).await
}

struct CancelOnDrop(CancelFlag);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// Answers 202 with the outcome. The work is its own task: a client that
/// disconnects drops this future, and that must not abandon a state change.
async fn accepted<T: Serialize + Send + 'static>(
    work: impl Future<Output = T> + Send + 'static,
) -> Response {
    match tokio::spawn(work).await {
        Ok(outcome) => json(StatusCode::ACCEPTED, &outcome),
        Err(error) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
    }
}

fn json(status: StatusCode, body: &impl Serialize) -> Response {
    match serde_json::to_string(body) {
        Ok(text) => reply(status, "application/json", json_html_escape(&text) + "\n"),
        Err(error) => reply(
            StatusCode::INTERNAL_SERVER_ERROR,
            "text/plain; charset=utf-8",
            format!("{error}\n"),
        ),
    }
}

fn json_error(status: StatusCode, message: &str) -> Response {
    json(status, &ErrorEnvelope { error: message })
}

fn reply(status: StatusCode, content_type: &'static str, body: String) -> Response {
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    response
}

/// Go's `http.Error`.
fn plain_error(status: StatusCode, body: &str) -> Response {
    let mut response = reply(status, "text/plain; charset=utf-8", format!("{body}\n"));
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

async fn not_found() -> Response {
    plain_error(StatusCode::NOT_FOUND, "404 page not found")
}

async fn method_not_allowed(uri: Uri) -> Response {
    let allowed = match uri.path() {
        "/v1/health" | "/v1/profiles" => "GET, HEAD",
        _ => "POST",
    };
    let mut response = plain_error(StatusCode::METHOD_NOT_ALLOWED, "Method Not Allowed");
    response
        .headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static(allowed));
    response
}

/// Go's `ServeMux` answers `//` and dot segments with a redirect to the clean
/// path, so no handler ever sees them as an identifier.
async fn redirect_to_clean_path(request: Request, next: Next) -> Response {
    let path = request.uri().path();
    if percent_decode(path, false).is_none() {
        return reply(
            StatusCode::BAD_REQUEST,
            "text/plain; charset=utf-8",
            "400 Bad Request".to_owned(),
        );
    }
    let clean = clean_path(path);
    if clean == path || request.method() == Method::CONNECT {
        return next.run(request).await;
    }
    let query = request.uri().query();
    let location = query.map_or_else(|| clean.clone(), |query| format!("{clean}?{query}"));
    let body = if matches!(*request.method(), Method::GET | Method::HEAD) {
        let link = location
            .replace('&', "&amp;")
            .replace('\'', "&#39;")
            .replace('"', "&#34;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        format!("<a href=\"{link}\">Temporary Redirect</a>.\n\n")
    } else {
        String::new()
    };
    let Ok(location) = HeaderValue::from_str(&location) else {
        return plain_error(StatusCode::BAD_REQUEST, "400 Bad Request");
    };
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = StatusCode::TEMPORARY_REDIRECT;
    let headers = response.headers_mut();
    headers.insert(header::LOCATION, location);
    if matches!(*request.method(), Method::GET | Method::HEAD) {
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        );
    }
    response
}

/// Go's `path.Clean` with the trailing slash kept.
fn clean_path(path: &str) -> String {
    let mut kept: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                kept.pop();
            }
            segment => kept.push(segment),
        }
    }
    let mut clean = format!("/{}", kept.join("/"));
    if path.ends_with('/') && clean != "/" {
        clean.push('/');
    }
    clean
}

/// The decoded identifier: the third segment of every route that has one.
fn path_segment(uri: &Uri) -> String {
    let raw = uri.path().split('/').nth(3).unwrap_or("");
    // `redirect_to_clean_path` has already refused a broken escape.
    percent_decode(raw, false).unwrap_or_default()
}

/// Go's `url.Values.Get`: the first value of `name`. A pair with a semicolon or
/// a broken escape is dropped.
fn query_value(query: &str, name: &str) -> String {
    query
        .split('&')
        .filter(|pair| !pair.contains(';'))
        .find_map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            let value = percent_decode(value, true)?;
            (percent_decode(key, true)? == name).then_some(value)
        })
        .unwrap_or_default()
}

fn percent_decode(text: &str, plus_is_space: bool) -> Option<String> {
    let mut decoded = Vec::with_capacity(text.len());
    let mut bytes = text.bytes();
    while let Some(byte) = bytes.next() {
        match byte {
            b'%' => {
                let digits = [bytes.next()?, bytes.next()?];
                if !digits.iter().all(u8::is_ascii_hexdigit) {
                    return None;
                }
                let digits = std::str::from_utf8(&digits).ok()?;
                decoded.push(u8::from_str_radix(digits, 16).ok()?);
            }
            b'+' if plus_is_space => decoded.push(b' '),
            byte => decoded.push(byte),
        }
    }
    Some(String::from_utf8_lossy(&decoded).into_owned())
}
