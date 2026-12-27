use std::fs::{self, OpenOptions};
use std::io::Write;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent_llm::tool::ToolRuntime;
use serde_json::{Map, Value, json};
use tokio::task::JoinHandle;

use super::kg::{python_json, python_truthy};

const VIEWER_DOC: &str = "Start a local web viewer for the current engagement.\n\nWHEN TO USE: When the operator wants to inspect findings, coverage,\nagent status, or steer the engagement from a browser.\n\nArgs:\n    host: Bind address (default 127.0.0.1 for security)\n    port: Port (default 0 = ephemeral)";
const DEFAULT_HOST: &str = "127.0.0.1";
const DEFAULT_WORKSPACE: &str = "/workspace";
const PYDANTIC_STRING: &str = "https://errors.pydantic.dev/2.13/v/string_type";
const PYDANTIC_INT_PARSING: &str = "https://errors.pydantic.dev/2.13/v/int_parsing";
const PYDANTIC_INT_FROM_FLOAT: &str = "https://errors.pydantic.dev/2.13/v/int_from_float";
const PYDANTIC_INT_TYPE: &str = "https://errors.pydantic.dev/2.13/v/int_type";
const GET_ROUTES: [&str; 7] = [
    "/api/status",
    "/api/findings",
    "/api/coverage",
    "/api/agents",
    "/api/notes",
    "/api/report",
    "/api/threat-models",
];

#[derive(Clone)]
struct ViewerState {
    workspace: PathBuf,
    auth_token: String,
}

pub fn tool() -> ToolRef {
    tool_fn(
        "start_engagement_viewer",
        VIEWER_DOC,
        json!({
            "type": "object",
            "properties": {
                "host": {"type": "string", "default": DEFAULT_HOST},
                "port": {"type": "integer", "default": 0}
            }
        }),
        |args, _runtime: ToolRuntime| async move {
            match start_from_args(&args).await {
                Ok(payload) => Ok::<_, Fail>(Value::String(payload)),
                Err(error) => Err(error),
            }
        },
    )
    .into_ref()
}

async fn start_from_args(args: &Map<String, Value>) -> Result<String, Fail> {
    let host = parse_host(args)?;
    let port = parse_port(args)?;
    start_viewer(&host, port)
        .await
        .map(|value| python_json(&value))
}

fn checked_port(port: i64) -> Result<u16, Fail> {
    u16::try_from(port)
        .map_err(|_| Fail::Py("OverflowError", "bind(): port must be 0-65535.".into()))
}

fn parse_host(args: &Map<String, Value>) -> Result<String, Fail> {
    match args.get("host") {
        None => Ok(DEFAULT_HOST.into()),
        Some(Value::String(value)) => Ok(value.clone()),
        Some(value) => Err(validation_error(
            "host",
            &format!(
                "Input should be a valid string [type=string_type, input_value={}, input_type={}]",
                pydantic_value(value),
                pydantic_type(value)
            ),
            PYDANTIC_STRING,
        )),
    }
}

fn parse_port(args: &Map<String, Value>) -> Result<i64, Fail> {
    match args.get("port") {
        None => Ok(0),
        Some(Value::Number(number)) => {
            if let Some(value) = number.as_i64() {
                return Ok(value);
            }
            if let Some(value) = number.as_u64() {
                return i64::try_from(value)
                    .map_err(|_| port_type_error(&Value::Number(number.clone())));
            }
            if let Some(value) = number.as_f64() {
                if value.fract() == 0.0 {
                    return Ok(value as i64);
                }
                return Err(validation_error(
                    "port",
                    &format!(
                        "Input should be a valid integer, got a number with a fractional part [type=int_from_float, input_value={}, input_type=float]",
                        pydantic_value(&Value::Number(number.clone()))
                    ),
                    PYDANTIC_INT_FROM_FLOAT,
                ));
            }
            Err(port_type_error(&Value::Number(number.clone())))
        }
        Some(Value::String(text)) => parse_port_string(text),
        Some(Value::Bool(flag)) => Ok(i64::from(*flag)),
        Some(value) => Err(port_type_error(value)),
    }
}

fn parse_port_string(text: &str) -> Result<i64, Fail> {
    if let Ok(value) = text.parse::<i64>() {
        return Ok(value);
    }
    if let Ok(value) = text.parse::<f64>()
        && value.fract() == 0.0
    {
        return Ok(value as i64);
    }
    Err(validation_error(
        "port",
        &format!(
            "Input should be a valid integer, unable to parse string as an integer [type=int_parsing, input_value={}, input_type=str]",
            pydantic_value(&Value::String(text.into()))
        ),
        PYDANTIC_INT_PARSING,
    ))
}

fn port_type_error(value: &Value) -> Fail {
    validation_error(
        "port",
        &format!(
            "Input should be a valid integer [type=int_type, input_value={}, input_type={}]",
            pydantic_value(value),
            pydantic_type(value)
        ),
        PYDANTIC_INT_TYPE,
    )
}

fn validation_error(field: &str, detail: &str, url: &str) -> Fail {
    Fail::Py(
        "ValidationError",
        format!(
            "1 validation error for start_engagement_viewer\n{field}\n  {detail}\n    For further information visit {url}"
        ),
    )
}

fn pydantic_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(number)
            if number.is_f64() && number.as_i64().is_none() && number.as_u64().is_none() =>
        {
            "float"
        }
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

fn pydantic_value(value: &Value) -> String {
    match value {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::String(text) => format!("'{text}'"),
        other => other.to_string(),
    }
}

pub async fn start_viewer(host: &str, port: i64) -> Result<Value, Fail> {
    let (_, details) = launch(workspace_path(), host, port).await?;
    Ok(details)
}

/// Starts a viewer for `workspace` and gives its server task and address.
pub(crate) async fn launch(
    workspace: PathBuf,
    host: &str,
    port: i64,
) -> Result<(JoinHandle<()>, Value), Fail> {
    let port = checked_port(port)?;
    let bind_host = bind_host(host)?;
    let token = random_token()?;
    let listener = tokio::net::TcpListener::bind((bind_host.as_str(), port))
        .await
        .map_err(bind_error)?;
    let actual_port = listener.local_addr().map_err(bind_error)?.port();
    let state = ViewerState {
        workspace: workspace.clone(),
        auth_token: token.clone(),
    };
    let app = Router::new()
        .route("/api/status", any(status))
        .route("/api/findings", any(findings))
        .route("/api/coverage", any(coverage))
        .route("/api/agents", any(agents))
        .route("/api/notes", any(notes))
        .route("/api/report", any(report))
        .route("/api/threat-models", any(threat_models))
        .route("/api/steer", any(steer))
        .fallback(fallback)
        .with_state(state);
    let server = tokio::spawn(async move {
        drop(axum::serve(listener, app).await);
    });
    let details = json!({
        "url": format!("http://{host}:{actual_port}/?token={token}"),
        "host": host,
        "port": actual_port,
        "token": token,
        "workspace": workspace.to_string_lossy(),
    });
    Ok((server, details))
}

fn bind_host(host: &str) -> Result<String, Fail> {
    if host.eq_ignore_ascii_case("localhost") {
        return Ok(DEFAULT_HOST.into());
    }
    if host.is_empty() || host == "0.0.0.0" || host == "::" {
        return Err(Fail::Py(
            "ValueError",
            format!("viewer bind is limited to loopback addresses, got {host}"),
        ));
    }
    match host.parse::<IpAddr>() {
        Ok(address) if address.is_loopback() => Ok(host.into()),
        Ok(_) => Err(Fail::Py(
            "ValueError",
            format!("viewer bind is limited to loopback addresses, got {host}"),
        )),
        Err(_) => Err(Fail::Py(
            "OSError",
            "[Errno 99] Cannot assign requested address".into(),
        )),
    }
}

fn workspace_path() -> PathBuf {
    PathBuf::from(
        std::env::var("DECEPTICON_WORKSPACE_PATH").unwrap_or_else(|_| DEFAULT_WORKSPACE.into()),
    )
}

fn random_token() -> Result<String, Fail> {
    let mut bytes = [0u8; 32];
    getrandom_fill(&mut bytes).map_err(|error| Fail::Py("OSError", error))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

fn getrandom_fill(bytes: &mut [u8]) -> Result<(), String> {
    use std::io::Read;
    let mut file = fs::File::open("/dev/urandom").map_err(|error| error.to_string())?;
    file.read_exact(bytes).map_err(|error| error.to_string())
}

fn bind_error(error: std::io::Error) -> Fail {
    match error.kind() {
        std::io::ErrorKind::AddrInUse => {
            Fail::Py("OSError", "[Errno 98] Address already in use".into())
        }
        std::io::ErrorKind::PermissionDenied => {
            Fail::Py("PermissionError", "[Errno 13] Permission denied".into())
        }
        std::io::ErrorKind::AddrNotAvailable => Fail::Py(
            "OSError",
            "[Errno 99] Cannot assign requested address".into(),
        ),
        _ => Fail::Py("OSError", error.to_string()),
    }
}

async fn status(method: Method, State(state): State<ViewerState>, uri: Uri) -> Response {
    serve_get(method, &state, &uri, || {
        json!({
            "workspace": state.workspace.to_string_lossy(),
            "exists": state.workspace.exists(),
            "timestamp": unix_timestamp(),
        })
    })
}

async fn findings(method: Method, State(state): State<ViewerState>, uri: Uri) -> Response {
    serve_get(method, &state, &uri, || load_findings(&state.workspace))
}

async fn coverage(method: Method, State(state): State<ViewerState>, uri: Uri) -> Response {
    serve_get(method, &state, &uri, || {
        load_json_or(
            state.workspace.join("coverage.json"),
            json!({"entries": []}),
        )
    })
}

async fn agents(method: Method, State(state): State<ViewerState>, uri: Uri) -> Response {
    serve_get(method, &state, &uri, || {
        load_json_or(
            state.workspace.join("agents").join("graph.json"),
            json!({"agents": {}}),
        )
    })
}

async fn notes(method: Method, State(state): State<ViewerState>, uri: Uri) -> Response {
    serve_get(
        method,
        &state,
        &uri,
        || json!({"notes": load_json_or(state.workspace.join("notes.json"), json!([]))}),
    )
}

async fn report(method: Method, State(state): State<ViewerState>, uri: Uri) -> Response {
    serve_get(method, &state, &uri, || {
        load_json_or(
            state.workspace.join("final_report.json"),
            json!({"status": "in_progress"}),
        )
    })
}

async fn threat_models(method: Method, State(state): State<ViewerState>, uri: Uri) -> Response {
    serve_get(method, &state, &uri, || {
        load_threat_models(&state.workspace)
    })
}

async fn steer(
    method: Method,
    State(state): State<ViewerState>,
    uri: Uri,
    body: Bytes,
) -> Response {
    if method == Method::GET {
        if !token_ok(&state, &uri) {
            return json_response(StatusCode::UNAUTHORIZED, json!({"error": "unauthorized"}));
        }
        return json_response(
            StatusCode::NOT_FOUND,
            json!({"error": "not found", "routes": GET_ROUTES}),
        );
    }
    if method != Method::POST {
        return unsupported_method(&method);
    }
    append_steer(&state.workspace, body)
}

fn append_steer(workspace: &Path, body: Bytes) -> Response {
    let text = match String::from_utf8(body.to_vec()) {
        Ok(text) => text,
        Err(error) => {
            return json_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({"error": error.to_string()}),
            );
        }
    };
    let mut message: Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(_) => return json_response(StatusCode::BAD_REQUEST, json!({"error": "invalid JSON"})),
    };
    let Some(object) = message.as_object_mut() else {
        return json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"error": "steer payload must be a JSON object"}),
        );
    };
    object.insert("timestamp".into(), json!(unix_timestamp()));
    object.insert("source".into(), json!("viewer"));
    match write_inbox(workspace, &message) {
        Ok(()) => json_response(StatusCode::OK, json!({"steered": true})),
        Err(error) => json_response(StatusCode::INTERNAL_SERVER_ERROR, json!({"error": error})),
    }
}

fn write_inbox(workspace: &Path, message: &Value) -> Result<(), String> {
    let inbox = workspace.join("guidance").join("inbox.jsonl");
    if let Some(parent) = inbox.parent() {
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&inbox)
        .map_err(|error| error.to_string())?;
    writeln!(file, "{}", python_json_line(message)).map_err(|error| error.to_string())
}

async fn fallback(method: Method, uri: Uri, State(state): State<ViewerState>) -> Response {
    if method != Method::GET && method != Method::POST {
        return unsupported_method(&method);
    }
    if method == Method::GET {
        if !token_ok(&state, &uri) {
            return json_response(StatusCode::UNAUTHORIZED, json!({"error": "unauthorized"}));
        }
        return json_response(
            StatusCode::NOT_FOUND,
            json!({"error": "not found", "routes": GET_ROUTES}),
        );
    }
    json_response(StatusCode::NOT_FOUND, json!({"error": "not found"}))
}

fn serve_get(
    method: Method,
    state: &ViewerState,
    uri: &Uri,
    load: impl FnOnce() -> Value,
) -> Response {
    if method == Method::POST {
        return json_response(StatusCode::NOT_FOUND, json!({"error": "not found"}));
    }
    if method != Method::GET {
        return unsupported_method(&method);
    }
    if !token_ok(state, uri) {
        return json_response(StatusCode::UNAUTHORIZED, json!({"error": "unauthorized"}));
    }
    json_response(StatusCode::OK, load())
}

fn token_ok(state: &ViewerState, uri: &Uri) -> bool {
    if state.auth_token.is_empty() {
        return true;
    }
    first_query_token(uri) == state.auth_token
}

fn first_query_token(uri: &Uri) -> String {
    let Some(query) = uri.query() else {
        return String::new();
    };
    for pair in query.split('&') {
        let mut parts = pair.splitn(2, '=');
        let key = parts.next().unwrap_or("");
        let value = parts.next().unwrap_or("");
        if key == "token" {
            return urlencoding_decode(value);
        }
    }
    String::new()
}

fn urlencoding_decode(value: &str) -> String {
    url::form_urlencoded::parse(format!("token={value}").as_bytes())
        .next()
        .map(|(_, decoded)| decoded.into_owned())
        .unwrap_or_else(|| value.to_string())
}

fn load_findings(workspace: &Path) -> Value {
    let directory = workspace.join("findings");
    if !directory.exists() {
        return json!({"findings": [], "total": 0});
    }
    let mut paths: Vec<PathBuf> = fs::read_dir(&directory)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("vuln-") && name.ends_with(".json"))
        })
        .collect();
    paths.sort();
    let mut findings = Vec::new();
    for path in paths {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(finding) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        if finding.get("deleted").is_some_and(python_truthy) {
            continue;
        }
        findings.push(finding);
    }
    let mut severity_counts = Map::new();
    for finding in &findings {
        let severity = finding
            .get("severity")
            .map(severity_key)
            .unwrap_or_else(|| "unknown".into());
        let count = severity_counts
            .get(&severity)
            .and_then(Value::as_u64)
            .unwrap_or(0)
            + 1;
        severity_counts.insert(severity, json!(count));
    }
    json!({
        "findings": findings,
        "total": findings.len(),
        "severity_counts": severity_counts,
    })
}

fn severity_key(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "null".into(),
        other => other.to_string(),
    }
}

fn load_threat_models(workspace: &Path) -> Value {
    let directory = workspace.join("threat_models");
    if !directory.exists() {
        return json!({"models": []});
    }
    let mut models = Vec::new();
    if let Ok(entries) = fs::read_dir(&directory) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            if let Ok(text) = fs::read_to_string(&path)
                && let Ok(model) = serde_json::from_str::<Value>(&text)
            {
                models.push(model);
            }
        }
    }
    json!({"models": models})
}

fn load_json_or(path: PathBuf, fallback: Value) -> Value {
    fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or(fallback)
}

fn unix_timestamp() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs_f64())
        .unwrap_or(0.0)
}

fn json_response(status: StatusCode, data: Value) -> Response {
    let body = http_json(&data);
    let mut response = (status, body).into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    response
}

fn unsupported_method(method: &Method) -> Response {
    let body = format!(
        "<!DOCTYPE HTML>\n<html lang=\"en\">\n    <head>\n        <meta charset=\"utf-8\">\n        <title>Error response</title>\n    </head>\n    <body>\n        <h1>Error response</h1>\n        <p>Error code: 501</p>\n        <p>Message: Unsupported method ('{}').</p>\n        <p>Error code explanation: 501 - Server does not support this operation.</p>\n    </body>\n</html>\n",
        method.as_str()
    );
    let mut response = (StatusCode::NOT_IMPLEMENTED, body).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html;charset=utf-8"),
    );
    response
}

fn http_json(value: &Value) -> String {
    ensure_ascii(&python_json(value))
}

fn python_json_line(value: &Value) -> String {
    ensure_ascii(&python_compact(value))
}

fn python_compact(value: &Value) -> String {
    match value {
        Value::Null => "null".into(),
        Value::Bool(true) => "true".into(),
        Value::Bool(false) => "false".into(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => serde_json::to_string(text).expect("JSON string"),
        Value::Array(items) => {
            let body = items
                .iter()
                .map(python_compact)
                .collect::<Vec<_>>()
                .join(", ");
            format!("[{body}]")
        }
        Value::Object(fields) => {
            let body = fields
                .iter()
                .map(|(key, item)| {
                    format!(
                        "{}: {}",
                        serde_json::to_string(key).expect("JSON key"),
                        python_compact(item)
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            format!("{{{body}}}")
        }
    }
}

fn ensure_ascii(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if ch.is_ascii() {
            out.push(ch);
            continue;
        }
        let mut buf = [0u16; 2];
        for unit in ch.encode_utf16(&mut buf) {
            out.push_str(&format!("\\u{unit:04x}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    use crate::agent::{AgentBuild, build_agent};
    use crate::reporting::kg::tests::env_lock;
    use crate::roles;
    use quantum_agent_harness::prelude::{
        BackendRef, GenericFakeChatModel, ModelInfo, StateBackend, messages,
    };

    struct WorkspaceEnv {
        _guard: std::sync::MutexGuard<'static, ()>,
        previous: Option<String>,
        dir: tempfile::TempDir,
    }

    impl WorkspaceEnv {
        fn new() -> Self {
            let guard = env_lock();
            let previous = std::env::var("DECEPTICON_WORKSPACE_PATH").ok();
            let dir = tempfile::tempdir().unwrap();
            unsafe { std::env::set_var("DECEPTICON_WORKSPACE_PATH", dir.path()) };
            Self {
                _guard: guard,
                previous,
                dir,
            }
        }
    }

    impl Drop for WorkspaceEnv {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => unsafe { std::env::set_var("DECEPTICON_WORKSPACE_PATH", value) },
                None => unsafe { std::env::remove_var("DECEPTICON_WORKSPACE_PATH") },
            }
        }
    }

    async fn get(url: &str) -> (u16, String, String) {
        let response = reqwest::get(url).await.unwrap();
        let status = response.status().as_u16();
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_string();
        (status, content_type, response.text().await.unwrap())
    }

    async fn post(url: &str, body: &str) -> (u16, String) {
        let response = reqwest::Client::new()
            .post(url)
            .body(body.to_string())
            .send()
            .await
            .unwrap();
        (response.status().as_u16(), response.text().await.unwrap())
    }

    #[test]
    fn tool_schema_matches_python_defaults() {
        let schema = tool();
        assert_eq!(schema.name(), "start_engagement_viewer");
        assert_eq!(
            schema.args_schema()["properties"]["host"]["default"],
            "127.0.0.1"
        );
        assert_eq!(schema.args_schema()["properties"]["port"]["default"], 0);
        assert!(schema.args_schema().get("required").is_none());
    }

    #[test]
    fn tools_stay_unattached_on_live_roles() {
        let backend: BackendRef = Arc::new(StateBackend);
        for role in ["analyst", "recon", "exploit", "finding_reporter"] {
            let names: Vec<_> = roles::standard_tools(role, &[], &[], &[], &backend)
                .iter()
                .map(|tool| tool.name().to_string())
                .collect();
            assert!(
                !names
                    .iter()
                    .any(|attached| attached == "start_engagement_viewer"),
                "{role} attached start_engagement_viewer"
            );
        }
    }

    #[tokio::test]
    async fn default_bind_is_loopback_ephemeral_and_serves_workspace() {
        let env = WorkspaceEnv::new();
        fs::create_dir_all(env.dir.path().join("findings")).unwrap();
        fs::write(
            env.dir.path().join("findings").join("vuln-1.json"),
            r#"{"id":"v1","severity":"high","deleted":false}"#,
        )
        .unwrap();
        fs::write(
            env.dir.path().join("findings").join("vuln-2.json"),
            r#"{"id":"v2","deleted":true}"#,
        )
        .unwrap();
        fs::write(
            env.dir.path().join("coverage.json"),
            r#"{"entries":[{"id":"c1"}]}"#,
        )
        .unwrap();
        fs::create_dir_all(env.dir.path().join("agents")).unwrap();
        fs::write(
            env.dir.path().join("agents").join("graph.json"),
            r#"{"agents":{"recon":{}}}"#,
        )
        .unwrap();
        fs::write(env.dir.path().join("notes.json"), r#"["한글"]"#).unwrap();
        fs::write(
            env.dir.path().join("final_report.json"),
            r#"{"status":"done"}"#,
        )
        .unwrap();
        fs::create_dir_all(env.dir.path().join("threat_models")).unwrap();
        fs::write(
            env.dir.path().join("threat_models").join("a.json"),
            r#"{"name":"tm1"}"#,
        )
        .unwrap();

        let started = start_viewer("127.0.0.1", 0).await.unwrap();
        assert_eq!(started["host"], "127.0.0.1");
        assert_ne!(started["port"], 0);
        assert_eq!(started["token"].as_str().unwrap().len(), 43);
        let base = format!("http://127.0.0.1:{}", started["port"].as_u64().unwrap());
        let token = started["token"].as_str().unwrap();

        let (status, _, body) = get(&format!("{base}/api/status")).await;
        assert_eq!(status, 401);
        assert_eq!(body, "{\n  \"error\": \"unauthorized\"\n}");

        let (status, _, body) = get(started["url"].as_str().unwrap()).await;
        assert_eq!(status, 404);
        assert!(body.contains("\"/api/status\""));

        let (status, body) = post(&format!("{base}/api/status?token={token}"), "{}").await;
        assert_eq!(status, 404);
        assert_eq!(body, "{\n  \"error\": \"not found\"\n}");

        let (status, _, body) = get(&format!("{base}/api/steer?token={token}")).await;
        assert_eq!(status, 404);
        assert!(body.contains("\"/api/findings\""));

        let (status, content_type, body) = get(&format!("{base}/api/findings?token={token}")).await;
        assert_eq!(status, 200);
        assert_eq!(content_type, "application/json");
        assert!(body.contains("\"id\": \"v1\""));
        assert!(!body.contains("\"id\": \"v2\""));
        assert!(body.contains("\"high\": 1"));

        let (_, _, notes) = get(&format!("{base}/api/notes?token={token}")).await;
        assert_eq!(notes, "{\n  \"notes\": [\n    \"\\ud55c\\uae00\"\n  ]\n}");

        let (status, body) = post(&format!("{base}/api/steer"), r#"{"note":"go"}"#).await;
        assert_eq!(status, 200);
        assert_eq!(body, "{\n  \"steered\": true\n}");
        let inbox =
            fs::read_to_string(env.dir.path().join("guidance").join("inbox.jsonl")).unwrap();
        assert!(inbox.contains("\"source\": \"viewer\""));
        assert!(inbox.contains("\"note\": \"go\""));

        let (status, body) = post(&format!("{base}/api/steer"), "{").await;
        assert_eq!(status, 400);
        assert_eq!(body, "{\n  \"error\": \"invalid JSON\"\n}");
    }

    #[tokio::test]
    async fn empty_workspace_uses_python_defaults() {
        let env = WorkspaceEnv::new();
        let started = start_viewer("127.0.0.1", 0).await.unwrap();
        let token = started["token"].as_str().unwrap();
        let port = started["port"].as_u64().unwrap();
        let findings = get(&format!(
            "http://127.0.0.1:{port}/api/findings?token={token}"
        ))
        .await
        .2;
        assert_eq!(findings, "{\n  \"findings\": [],\n  \"total\": 0\n}");
        let coverage = get(&format!(
            "http://127.0.0.1:{port}/api/coverage?token={token}"
        ))
        .await
        .2;
        assert_eq!(coverage, "{\n  \"entries\": []\n}");
        let report = get(&format!("http://127.0.0.1:{port}/api/report?token={token}"))
            .await
            .2;
        assert_eq!(report, "{\n  \"status\": \"in_progress\"\n}");
        let _ = env;
    }

    #[tokio::test]
    async fn bind_failures_match_python_and_reject_public_hosts() {
        let env = WorkspaceEnv::new();
        let started = start_viewer("127.0.0.1", 0).await.unwrap();
        let port = started["port"].as_i64().unwrap();
        let reused = start_viewer("127.0.0.1", port).await.unwrap_err();
        match reused {
            Fail::Py(kind, message) => {
                assert_eq!(kind, "OSError");
                assert!(message.contains("Address already in use"));
            }
            other => panic!("unexpected {other:?}"),
        }
        let public = start_viewer("0.0.0.0", 0).await.unwrap_err();
        match public {
            Fail::Py(kind, message) => {
                assert_eq!(kind, "ValueError");
                assert!(message.contains("loopback"));
            }
            other => panic!("unexpected {other:?}"),
        }
        let bad_host = start_viewer("not-a-host", 0).await.unwrap_err();
        match bad_host {
            Fail::Py(kind, message) => {
                assert_eq!(kind, "OSError");
                assert!(message.contains("Cannot assign requested address"));
            }
            other => panic!("unexpected {other:?}"),
        }
        let overflow = start_viewer("127.0.0.1", -1).await.unwrap_err();
        match overflow {
            Fail::Py(kind, message) => {
                assert_eq!(kind, "OverflowError");
                assert_eq!(message, "bind(): port must be 0-65535.");
            }
            other => panic!("unexpected {other:?}"),
        }
        let overflow_high = start_viewer("127.0.0.1", 65536).await.unwrap_err();
        match overflow_high {
            Fail::Py(kind, message) => {
                assert_eq!(kind, "OverflowError");
                assert_eq!(message, "bind(): port must be 0-65535.");
            }
            other => panic!("unexpected {other:?}"),
        }
        let mut coerced = Map::new();
        coerced.insert("host".into(), json!("127.0.0.1"));
        coerced.insert("port".into(), json!("1.0"));
        let privileged = start_from_args(&coerced).await.unwrap_err();
        match privileged {
            Fail::Py(kind, message) => {
                assert_eq!(kind, "PermissionError");
                assert!(message.contains("Permission denied"));
            }
            other => panic!("unexpected {other:?}"),
        }
        let localhost = start_viewer("localhost", 0).await.unwrap();
        assert_eq!(localhost["host"], "localhost");
        let local_port = localhost["port"].as_u64().unwrap();
        let token = localhost["token"].as_str().unwrap();
        let (ipv4_status, _, _) = get(&format!(
            "http://127.0.0.1:{local_port}/api/status?token={token}"
        ))
        .await;
        assert_eq!(ipv4_status, 200);
        let (name_status, _, _) = get(&format!(
            "http://localhost:{local_port}/api/status?token={token}"
        ))
        .await;
        assert_eq!(name_status, 200);
        let _ = env;
    }

    #[tokio::test]
    async fn unattached_tool_returns_python_json_envelope() {
        let env = WorkspaceEnv::new();
        let backend: BackendRef = Arc::new(StateBackend);
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(
                        "start_engagement_viewer",
                        json!({}),
                        "viewer-1",
                    )],
                ),
                json!("Done."),
            ])),
            role: "analyst".into(),
            system_prompt: "Start the viewer.".into(),
            backend,
            subagents: vec![],
            tools: vec![tool()],
            model_info: ModelInfo::default(),
            step_budget: None,
            budget: None,
            sandbox_notification: None,
            model_override: None,
            run_controls: None,
        })
        .unwrap();
        let state = Arc::new(graph)
            .invoke(json!({"messages": [{"role": "user", "content": "Open the viewer"}]}))
            .await
            .unwrap()
            .value;
        let message = state["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message.get("tool_call_id").and_then(Value::as_str) == Some("viewer-1"))
            .unwrap();
        let text = messages::content_text(message);
        let payload = text
            .strip_prefix("<untrusted_tool_output>\n")
            .and_then(|value| value.strip_suffix("\n</untrusted_tool_output>"))
            .unwrap_or(&text);
        let parsed: Value = serde_json::from_str(payload).unwrap();
        assert_eq!(parsed["host"], "127.0.0.1");
        assert_eq!(
            parsed["workspace"].as_str().unwrap(),
            env.dir.path().to_string_lossy()
        );
        assert!(payload.starts_with("{\n  \"url\":"));
        assert!(!payload.ends_with('\n'));
        let (status, _, _) = get(&format!(
            "http://127.0.0.1:{}/api/status?token={}",
            parsed["port"],
            parsed["token"].as_str().unwrap()
        ))
        .await;
        assert_eq!(status, 200);
    }

    #[test]
    fn invalid_port_string_matches_pydantic() {
        let mut args = Map::new();
        args.insert("port".into(), json!("abc"));
        let error = parse_port(&args).unwrap_err();
        match error {
            Fail::Py(kind, message) => {
                assert_eq!(kind, "ValidationError");
                assert!(message.contains("type=int_parsing"));
                assert!(message.contains("input_value='abc'"));
            }
            other => panic!("unexpected {other:?}"),
        }
        args.insert("port".into(), json!("1.0"));
        assert_eq!(parse_port(&args).unwrap(), 1);
    }
}
