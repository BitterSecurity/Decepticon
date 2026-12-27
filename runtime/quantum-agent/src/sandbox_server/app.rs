//! HTTP routes of the sandbox daemon.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::{Engine, engine::general_purpose::STANDARD};
use quantum_agent_harness::quantum_agent_llm::schema::{FieldError, validate};
use serde_json::{Map, Value, json};
use subtle::ConstantTimeEq;
use tokio::net::TcpListener;

use super::kernel::{Kernel, Target};
use super::managed::process_identity;
use super::process::KernelError;
use super::{decode_base64_lenient, decode_base64_strict, log_line, safe_log};
use crate::python_json::loads_bytes;
use crate::python_tool::text_arg;

const MAX_STDIN_BYTES: usize = 256 * 1024;

type Args = Map<String, Value>;

/// Where and how the daemon listens.
pub struct Config {
    pub host: String,
    pub port: u16,
    pub workspace: String,
    pub default_timeout: i64,
    /// Bearer token, required on every operation when set.
    pub token: Option<Vec<u8>>,
    /// Whether `/healthz` shows the process identity.
    pub managed: bool,
}

fn integer(name: &str, default: &str) -> Result<i64, String> {
    let text = std::env::var_os(name).unwrap_or_else(|| default.into());
    text.to_str()
        .and_then(|text| text.trim().parse().ok())
        .ok_or_else(|| format!("{name} is not an integer"))
}

fn text(name: &str, default: &str) -> Result<String, String> {
    let text = std::env::var_os(name).unwrap_or_else(|| default.into());
    text.into_string()
        .map_err(|_| format!("{name} is not valid UTF-8"))
}

impl Config {
    pub fn from_env() -> Result<Self, String> {
        let port = integer("SANDBOX_DAEMON_PORT", "9999")?;
        let mut config = Self {
            host: text("SANDBOX_DAEMON_HOST", "0.0.0.0")?,
            port: u16::try_from(port).map_err(|_| "SANDBOX_DAEMON_PORT is out of range")?,
            workspace: text("SANDBOX_ROOT_DIR", "/workspace")?,
            default_timeout: 0,
            token: None,
            managed: std::env::var_os("DECEPTICON_MANAGED_SESSION").is_some_and(|on| on == "1"),
        };
        config.read_shared_settings()?;
        Ok(config)
    }

    /// Reads the settings that a managed daemon takes from its environment too.
    pub(super) fn read_shared_settings(&mut self) -> Result<(), String> {
        use std::os::unix::ffi::OsStringExt;
        self.default_timeout = integer("SANDBOX_DEFAULT_TIMEOUT", "120")?;
        // Kept as bytes: a token that is not UTF-8 must not read as unset.
        self.token = std::env::var_os("SANDBOX_TOKEN")
            .map(OsStringExt::into_vec)
            .filter(|token| !token.is_empty());
        Ok(())
    }
}

pub(super) struct App {
    pub(super) kernel: Kernel,
    pub(super) token: Option<Vec<u8>>,
    pub(super) managed: bool,
}

type Shared = State<Arc<App>>;

/// A refused or failed request.
#[derive(Debug)]
enum Failure {
    Refused(StatusCode, &'static str),
    Invalid(Vec<Value>),
    Internal(String),
}

impl From<KernelError> for Failure {
    fn from(error: KernelError) -> Self {
        Self::Internal(error.to_string())
    }
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        match self {
            Self::Refused(status, detail) => {
                (status, Json(json!({"detail": detail}))).into_response()
            }
            Self::Invalid(detail) => (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({"detail": detail})),
            )
                .into_response(),
            Self::Internal(error) => {
                log_line(&format!("request failed: {}", safe_log(&error)));
                (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response()
            }
        }
    }
}

/// Compares in constant time. A token outside ASCII never matches, because
/// Python cannot compare one either.
fn token_matches(supplied: &[u8], token: &[u8]) -> bool {
    supplied.is_ascii() && bool::from(supplied.ct_eq(token))
}

/// Checks the bearer token before the body is read.
async fn authorize(State(app): Shared, request: Request, next: Next) -> Response {
    if let Some(token) = &app.token {
        let supplied = request
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|value| value.as_bytes().strip_prefix(b"Bearer "));
        let refused = |detail| Failure::Refused(StatusCode::UNAUTHORIZED, detail).into_response();
        match supplied {
            None => return refused("missing bearer token"),
            Some(supplied) if !token_matches(supplied, token) => return refused("invalid token"),
            Some(_) => {}
        }
    }
    next.run(request).await
}

fn is_json(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .map(|value| value.trim().to_ascii_lowercase())
        .and_then(|value| value.strip_prefix("application/").map(str::to_owned))
        .is_some_and(|subtype| subtype == "json" || subtype.ends_with("+json"))
}

fn invalid(kind: &str, message: &str, input: Value) -> Failure {
    Failure::Invalid(vec![json!({
        "type": kind, "loc": ["body"], "msg": message, "input": input,
    })])
}

fn parse_body(headers: &HeaderMap, body: &[u8]) -> Result<Value, Failure> {
    if body.is_empty() {
        return Err(invalid("missing", "Field required", Value::Null));
    }
    if !is_json(headers) {
        return Err(not_an_object(json!(String::from_utf8_lossy(body))));
    }
    if let Ok(value) = serde_json::from_slice(body) {
        return Ok(value);
    }
    match loads_bytes(body) {
        Err(error) if error.is_decode_error() => {
            let text = error.to_string();
            let (message, position) = decode_error_parts(&text);
            Err(Failure::Invalid(vec![json!({
                "type": "json_invalid", "loc": ["body", position], "msg": "JSON decode error",
                "input": {}, "ctx": {"error": message},
            })]))
        }
        // Text that only a lenient reader accepts could change a command.
        _ => Err(Failure::Refused(
            StatusCode::BAD_REQUEST,
            "There was an error parsing the body",
        )),
    }
}

/// Splits `message: line 1 column 2 (char 1)`.
fn decode_error_parts(text: &str) -> (&str, u64) {
    let message = text
        .rsplit_once(": line ")
        .map_or(text, |(before, _)| before);
    let position = text
        .rsplit_once("(char ")
        .and_then(|(_, after)| after.trim_end_matches(')').parse().ok());
    (message, position.unwrap_or(0))
}

fn not_an_object(input: Value) -> Failure {
    invalid(
        "model_attributes_type",
        "Input should be a valid dictionary or object to extract fields from",
        input,
    )
}

fn field_error(error: FieldError) -> Value {
    let mut loc = vec![json!("body")];
    loc.extend(error.loc);
    let (kind, message) = match error.kind {
        "dict_type" => (
            "model_attributes_type",
            "Input should be a valid dictionary or object to extract fields from",
        ),
        kind => (kind, error.msg.as_str()),
    };
    let mut shown = json!({"type": kind, "loc": loc, "msg": message, "input": error.input});
    if kind == "greater_than" {
        shown["ctx"] = json!({"gt": 0});
    }
    shown
}

/// Reads and checks the body, then runs `operation` in a task of its own, so
/// that it ends properly even if the caller goes away.
async fn handle<F, Fut>(
    app: Arc<App>,
    headers: &HeaderMap,
    body: &[u8],
    schema: Value,
    operation: F,
) -> Result<Json<Value>, Failure>
where
    F: FnOnce(Arc<App>, Args) -> Fut + Send + 'static,
    Fut: Future<Output = Result<Value, Failure>> + Send + 'static,
{
    let input = match parse_body(headers, body)? {
        // Python does not tell a null body from none.
        Value::Null => return Err(invalid("missing", "Field required", Value::Null)),
        input if !input.is_object() => return Err(not_an_object(input)),
        input => input,
    };
    let args = validate(&schema, &input)
        .map_err(|errors| Failure::Invalid(errors.into_iter().map(field_error).collect()))?;
    tokio::spawn(operation(app, args))
        .await
        .map_err(|error| Failure::Internal(error.to_string()))?
        .map(Json)
}

/// Runs file work off the async threads.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, Failure> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| Failure::Internal(error.to_string()))
}

fn object(properties: Value, required: &[&str]) -> Value {
    json!({"type": "object", "properties": properties, "required": required})
}

fn optional(kind: &str) -> Value {
    json!({"type": [kind, "null"], "default": null})
}

/// Fields in the order Python reports errors for them.
fn session_schema() -> Value {
    object(
        json!({
            "session": {"type": "string", "default": "main"},
            "workspace_path": optional("string"),
        }),
        &[],
    )
}

fn target(args: &Args) -> Target<'_> {
    Target {
        session: text_arg(args, "session", "main"),
        workspace: args.get("workspace_path").and_then(Value::as_str),
    }
}

async fn healthz(State(app): Shared) -> Json<Value> {
    let mut health = json!({"status": "ok"});
    if app.managed {
        let pid = std::process::id();
        health["pid"] = json!(pid);
        health["start"] = json!(process_identity(pid).unwrap_or_default());
    }
    Json(health)
}

type Reply = Result<Json<Value>, Failure>;

fn decode_stdin(encoded: &str) -> Result<String, Failure> {
    const UNREADABLE: Failure =
        Failure::Refused(StatusCode::UNPROCESSABLE_ENTITY, "invalid UTF-8 stdin_b64");
    let bytes = decode_base64_strict(encoded).ok_or(UNREADABLE)?;
    if bytes.len() > MAX_STDIN_BYTES {
        return Err(Failure::Refused(
            StatusCode::PAYLOAD_TOO_LARGE,
            "stdin_b64 is too large",
        ));
    }
    String::from_utf8(bytes).map_err(|_| UNREADABLE)
}

async fn execute(State(app): Shared, headers: HeaderMap, body: Bytes) -> Reply {
    let schema = object(
        json!({
            "command": {"type": "string"},
            "timeout": optional("integer"),
            "stdin_b64": optional("string"),
        }),
        &["command"],
    );
    handle(app, &headers, &body, schema, |app, args| async move {
        let stdin = args
            .get("stdin_b64")
            .and_then(Value::as_str)
            .map(decode_stdin)
            .transpose()?;
        let timeout = args.get("timeout").and_then(Value::as_i64);
        let command = text_arg(&args, "command", "");
        let (output, exit_code) = app
            .kernel
            .execute(command, timeout, stdin.as_deref())
            .await?;
        Ok(json!({"output": output, "exit_code": exit_code, "truncated": false}))
    })
    .await
}

fn upload_all(app: &App, files: &[(String, Vec<u8>)]) -> Value {
    let results: Vec<_> = files
        .iter()
        .map(|(path, content)| {
            json!({"path": path, "error": app.kernel.upload(path, content).err()})
        })
        .collect();
    json!({"files": results})
}

async fn upload_files(State(app): Shared, headers: HeaderMap, body: Bytes) -> Reply {
    let file = object(
        json!({"path": {"type": "string"}, "data_b64": {"type": "string"}}),
        &["path", "data_b64"],
    );
    let schema = object(
        json!({"files": {"type": "array", "items": file}}),
        &["files"],
    );
    handle(app, &headers, &body, schema, |app, args| async move {
        // Every file is decoded before the first one is written.
        let files = args["files"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|file| {
                let path = file["path"].as_str()?.to_owned();
                Some((path, decode_base64_lenient(file["data_b64"].as_str()?)?))
            })
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| Failure::Internal("data_b64 is not base64".into()))?;
        blocking(move || upload_all(&app, &files)).await
    })
    .await
}

fn download_all(app: &App, args: &Args) -> Value {
    let max_bytes = args.get("max_bytes").and_then(Value::as_u64);
    let paths = args["paths"].as_array().into_iter().flatten();
    let results: Vec<_> = paths
        .filter_map(Value::as_str)
        .map(|path| match app.kernel.download(path, max_bytes) {
            Ok(content) => {
                json!({"path": path, "data_b64": STANDARD.encode(content), "error": null})
            }
            Err(error) => json!({"path": path, "data_b64": null, "error": error}),
        })
        .collect();
    json!({"files": results})
}

async fn download_files(State(app): Shared, headers: HeaderMap, body: Bytes) -> Reply {
    let mut max_bytes = optional("integer");
    max_bytes["exclusiveMinimum"] = json!(0);
    let schema = object(
        json!({
            "paths": {"type": "array", "items": {"type": "string"}},
            "max_bytes": max_bytes,
        }),
        &["paths"],
    );
    handle(app, &headers, &body, schema, |app, args| async move {
        blocking(move || download_all(&app, &args)).await
    })
    .await
}

fn tmux_schema() -> Value {
    object(
        json!({
            "command": {"type": "string", "default": ""},
            "session": {"type": "string", "default": "main"},
            "timeout": optional("integer"),
            "is_input": {"type": "boolean", "default": false},
            "workspace_path": optional("string"),
        }),
        &[],
    )
}

async fn run_tmux(app: &App, args: &Args, background: bool) -> Result<String, Failure> {
    let is_input = args.get("is_input").and_then(Value::as_bool);
    let timeout = args.get("timeout").and_then(Value::as_i64);
    let output = app.kernel.execute_tmux(
        target(args),
        text_arg(args, "command", ""),
        is_input.unwrap_or(false),
        timeout,
        background,
    );
    Ok(output.await?)
}

async fn execute_tmux(State(app): Shared, headers: HeaderMap, body: Bytes) -> Reply {
    handle(
        app,
        &headers,
        &body,
        tmux_schema(),
        |app, args| async move { Ok(json!({"output": run_tmux(&app, &args, false).await?})) },
    )
    .await
}

async fn execute_tmux_async(State(app): Shared, headers: HeaderMap, body: Bytes) -> Reply {
    handle(
        app,
        &headers,
        &body,
        tmux_schema(),
        |app, args| async move {
            let output = run_tmux(&app, &args, true).await?;
            let background = output.starts_with("[AUTO-BACKGROUND]")
                && app.kernel.has_running_job(target(&args));
            Ok(json!({"output": output, "background": background}))
        },
    )
    .await
}

async fn start_background(State(app): Shared, headers: HeaderMap, body: Bytes) -> Reply {
    let schema = object(
        json!({
            "command": {"type": "string"},
            "session": {"type": "string", "default": "main"},
            "workspace_path": optional("string"),
        }),
        &["command"],
    );
    handle(app, &headers, &body, schema, |app, args| async move {
        let command = text_arg(&args, "command", "");
        app.kernel.start_background(target(&args), command).await?;
        Ok(json!({"status": "ok"}))
    })
    .await
}

async fn poll_completion(State(app): Shared, headers: HeaderMap, body: Bytes) -> Reply {
    let schema = session_schema();
    handle(app, &headers, &body, schema, |app, args| async move {
        Ok(json!({"job": app.kernel.poll_completion(target(&args)).await}))
    })
    .await
}

async fn kill_session(State(app): Shared, headers: HeaderMap, body: Bytes) -> Reply {
    let schema = session_schema();
    handle(app, &headers, &body, schema, |app, args| async move {
        app.kernel.kill_session(target(&args)).await?;
        Ok(json!({"status": "ok"}))
    })
    .await
}

async fn read_session_log_diff(State(app): Shared, headers: HeaderMap, body: Bytes) -> Reply {
    let schema = session_schema();
    handle(app, &headers, &body, schema, |app, args| async move {
        blocking(move || json!({"diff": app.kernel.read_log_diff(target(&args))})).await
    })
    .await
}

async fn reset_session_log_offset(State(app): Shared, headers: HeaderMap, body: Bytes) -> Reply {
    let schema = session_schema();
    handle(app, &headers, &body, schema, |app, args| async move {
        app.kernel.reset_log_offset(target(&args));
        Ok(json!({"status": "ok"}))
    })
    .await
}

async fn session_log_path(State(app): Shared, headers: HeaderMap, body: Bytes) -> Reply {
    let schema = session_schema();
    handle(app, &headers, &body, schema, |app, args| async move {
        Ok(json!({"path": app.kernel.session_log_path(target(&args))}))
    })
    .await
}

async fn not_found() -> Failure {
    Failure::Refused(StatusCode::NOT_FOUND, "Not Found")
}

async fn method_not_allowed() -> Failure {
    Failure::Refused(StatusCode::METHOD_NOT_ALLOWED, "Method Not Allowed")
}

pub(super) fn router(app: Arc<App>) -> Router {
    Router::new()
        .route("/execute", post(execute))
        .route("/upload_files", post(upload_files))
        .route("/download_files", post(download_files))
        .route("/execute_tmux", post(execute_tmux))
        .route("/execute_tmux_async", post(execute_tmux_async))
        .route("/start_background", post(start_background))
        .route("/poll_completion", post(poll_completion))
        .route("/kill_session", post(kill_session))
        .route("/read_session_log_diff", post(read_session_log_diff))
        .route("/reset_session_log_offset", post(reset_session_log_offset))
        .route("/session_log_path", post(session_log_path))
        .route_layer(from_fn_with_state(app.clone(), authorize))
        .route("/healthz", get(healthz).head(method_not_allowed))
        .method_not_allowed_fallback(method_not_allowed)
        .fallback(not_found)
        // The daemon has never limited uploads; its caller does.
        .layer(DefaultBodyLimit::disable())
        .with_state(app)
}

async fn shutdown_requested() -> std::io::Result<()> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    tokio::select! {
        _ = terminate.recv() => {}
        _ = interrupt.recv() => {}
    }
    Ok(())
}

/// Serves until SIGTERM or SIGINT, then ends the tmux servers it started.
pub async fn serve(config: Config) -> Result<(), String> {
    let environment: BTreeMap<_, _> = std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .collect();
    let app = Arc::new(App {
        kernel: Kernel::new(&config.workspace, config.default_timeout, &environment),
        token: config.token,
        managed: config.managed,
    });
    let uid = rustix::process::getuid().as_raw();
    let sockets = PathBuf::from(format!("/tmp/tmux-{uid}"));
    let reaped = app.kernel.reap_orphans(&sockets).await;
    if reaped > 0 {
        log_line(&format!("stopped {reaped} orphan tmux session(s)"));
    }
    let address = (config.host.as_str(), config.port);
    let listener = TcpListener::bind(address)
        .await
        .map_err(|error| format!("cannot listen on {}:{}: {error}", config.host, config.port))?;
    let bound = listener.local_addr().map_err(|error| error.to_string())?;
    log_line(&format!("listening on {bound}"));
    let served = axum::serve(listener, router(app.clone()))
        .with_graceful_shutdown(async {
            if let Err(error) = shutdown_requested().await {
                log_line(&format!("cannot watch for signals: {error}"));
                std::future::pending::<()>().await;
            }
        })
        .await;
    app.kernel.kill_all_sessions().await;
    served.map_err(|error| error.to_string())
}
