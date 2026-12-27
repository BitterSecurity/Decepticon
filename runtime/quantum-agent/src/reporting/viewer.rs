//! Loopback HTTP viewer for one engagement workspace.
//!
//! The Python viewer binds any host it is given. This one refuses hosts that
//! are not loopback addresses, because `POST /api/steer` needs no token.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent_llm::tool::ToolRuntime;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use uuid::Uuid;

use super::export::{Json, decode_utf8, dump, mkdir_p, parse_json, write_string};
use crate::python_call::Args;
use crate::python_tool::{UNBOUND, error_json, now_seconds, pretty, python_error};

const ROUTES: [&str; 7] = [
    "/api/status",
    "/api/findings",
    "/api/coverage",
    "/api/agents",
    "/api/notes",
    "/api/report",
    "/api/threat-models",
];
const VIEWER_DOC: &str = "Start a local web viewer for the current engagement.\n\nWHEN TO USE: When the operator wants to inspect findings, coverage,\nagent status, or steer the engagement from a browser.\n\nArgs:\n    host: Bind address (default 127.0.0.1 for security)\n    port: Port (default 0 = ephemeral)";

struct Viewer {
    workspace: PathBuf,
    token: String,
}

fn fields(items: impl IntoIterator<Item = (&'static str, Json)>) -> Json {
    Json::Object(
        items
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value))
            .collect(),
    )
}

fn text(value: impl Into<String>) -> Json {
    Json::String(value.into())
}

fn error(message: impl Into<String>) -> Json {
    fields([("error", text(message))])
}

/// The JSON in `path`, or nothing when it cannot be read.
fn read(path: &Path) -> Option<Json> {
    let text = decode_utf8(&fs::read(path).ok()?).ok()?;
    parse_json(&text).ok()
}

fn json_files(dir: &Path, prefix: &str) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with(prefix) && name.ends_with(".json")
        })
        .map(|entry| entry.path())
        .collect()
}

fn is_true(value: Option<&Json>) -> bool {
    match value {
        None | Some(Json::Null | Json::Bool(false)) => false,
        Some(Json::Int(digits)) => digits != "0" && digits != "-0",
        Some(Json::Float(number)) => *number != 0.0,
        Some(Json::String(text)) => !text.is_empty(),
        Some(Json::Array(items)) => !items.is_empty(),
        Some(Json::Object(items)) => !items.is_empty(),
        Some(_) => true,
    }
}

fn severity_counts(findings: &[Json]) -> Result<Json, String> {
    let mut counts: Vec<(String, u64)> = Vec::new();
    for finding in findings {
        let severity = match finding.get("severity") {
            None => "unknown".into(),
            Some(Json::String(severity)) => severity.clone(),
            Some(value @ (Json::Array(_) | Json::Object(_))) => {
                return Err(format!("unhashable type: '{}'", value.type_name()));
            }
            Some(value) => dump(value, true),
        };
        match counts.iter_mut().find(|(name, _)| *name == severity) {
            Some((_, count)) => *count += 1,
            None => counts.push((severity, 1)),
        }
    }
    Ok(Json::Object(
        counts
            .into_iter()
            .map(|(name, count)| (name, Json::Int(count.to_string())))
            .collect(),
    ))
}

impl Viewer {
    fn findings(&self) -> Result<Json, String> {
        let directory = self.workspace.join("findings");
        if !directory.exists() {
            return Ok(fields([
                ("findings", Json::Array(vec![])),
                ("total", Json::Int("0".into())),
            ]));
        }
        let mut files = json_files(&directory, "vuln-");
        files.sort();
        let findings: Vec<Json> = files
            .iter()
            .filter_map(|path| read(path))
            .filter(|finding| matches!(finding, Json::Object(_)))
            .filter(|finding| !is_true(finding.get("deleted")))
            .collect();
        let counts = severity_counts(&findings)?;
        let total = findings.len().to_string();
        Ok(fields([
            ("findings", Json::Array(findings)),
            ("total", Json::Int(total)),
            ("severity_counts", counts),
        ]))
    }

    fn file(&self, path: &str) -> Option<Json> {
        read(&self.workspace.join(path))
    }

    fn data(&self, route: &str) -> Option<Result<Json, String>> {
        let reply = match route {
            "/api/status" => fields([
                ("workspace", text(self.workspace.to_string_lossy())),
                ("exists", Json::Bool(self.workspace.exists())),
                ("timestamp", Json::Float(now_seconds())),
            ]),
            "/api/findings" => return Some(self.findings()),
            "/api/coverage" => self
                .file("coverage.json")
                .unwrap_or_else(|| fields([("entries", Json::Array(vec![]))])),
            "/api/agents" => self
                .file("agents/graph.json")
                .unwrap_or_else(|| fields([("agents", Json::Object(vec![]))])),
            "/api/notes" => fields([(
                "notes",
                self.file("notes.json").unwrap_or(Json::Array(vec![])),
            )]),
            "/api/report" => self
                .file("final_report.json")
                .unwrap_or_else(|| fields([("status", text("in_progress"))])),
            "/api/threat-models" => {
                let files = json_files(&self.workspace.join("threat_models"), "");
                let models = files.iter().filter_map(|path| read(path)).collect();
                fields([("models", Json::Array(models))])
            }
            _ => return None,
        };
        Some(Ok(reply))
    }

    fn get(&self, route: &str, query: &str) -> (StatusCode, Json) {
        // Python's `parse_qs` drops blank values.
        let token = url::form_urlencoded::parse(query.as_bytes())
            .find(|(name, value)| name == "token" && !value.is_empty())
            .map(|(_, value)| value)
            .unwrap_or_default();
        if !bool::from(token.as_bytes().ct_eq(self.token.as_bytes())) {
            return (StatusCode::UNAUTHORIZED, error("unauthorized"));
        }
        match self.data(route) {
            Some(Ok(data)) => (StatusCode::OK, data),
            Some(Err(message)) => (StatusCode::INTERNAL_SERVER_ERROR, error(message)),
            None => {
                let routes = Json::Array(ROUTES.into_iter().map(text).collect());
                let reply = fields([("error", text("not found")), ("routes", routes)]);
                (StatusCode::NOT_FOUND, reply)
            }
        }
    }

    /// Queues one operator message. Python drops the connection where this
    /// gives a 500.
    fn steer(&self, body: &[u8]) -> (StatusCode, Json) {
        let parsed = decode_utf8(body).map(|text| parse_json(&text));
        let message = match parsed {
            Ok(Ok(message)) => message,
            Ok(Err(_)) => return (StatusCode::BAD_REQUEST, error("invalid JSON")),
            Err(failed) => return (StatusCode::INTERNAL_SERVER_ERROR, error(failed.message)),
        };
        match self.queue(message) {
            Ok(()) => (StatusCode::OK, fields([("steered", Json::Bool(true))])),
            Err(message) => (StatusCode::INTERNAL_SERVER_ERROR, error(message)),
        }
    }

    fn queue(&self, message: Json) -> Result<(), String> {
        let directory = self.workspace.join("guidance");
        mkdir_p(&directory).map_err(|failed| failed.message)?;
        let mut inbox = OpenOptions::new()
            .create(true)
            .append(true)
            .open(directory.join("inbox.jsonl"))
            .map_err(|failed| failed.to_string())?;
        let kind = message.type_name();
        let Json::Object(mut items) = message else {
            return Err(format!("'{kind}' object does not support item assignment"));
        };
        for (name, value) in [
            ("timestamp", Json::Float(now_seconds())),
            ("source", text("viewer")),
        ] {
            match items.iter_mut().find(|(key, _)| key == name) {
                Some((_, current)) => *current = value,
                None => items.push((name.into(), value)),
            }
        }
        let mut line = String::new();
        write_line(&mut line, &Json::Object(items));
        line.push('\n');
        inbox
            .write_all(line.as_bytes())
            .map_err(|failed| failed.to_string())
    }
}

/// Python `json.dumps(value)`: one ASCII-only line.
fn write_line(out: &mut String, value: &Json) {
    match value {
        Json::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                out.push_str(if index == 0 { "" } else { ", " });
                write_line(out, item);
            }
            out.push(']');
        }
        Json::Object(items) => {
            out.push('{');
            for (index, (name, item)) in items.iter().enumerate() {
                out.push_str(if index == 0 { "" } else { ", " });
                write_string(out, name, true);
                out.push_str(": ");
                write_line(out, item);
            }
            out.push('}');
        }
        scalar => out.push_str(&dump(scalar, true)),
    }
}

async fn handle(State(viewer): State<Arc<Viewer>>, request: Request<Body>) -> Response {
    let (parts, body) = request.into_parts();
    let route = parts.uri.path().to_owned();
    let query = parts.uri.query().unwrap_or("").to_owned();
    let answer = match (parts.method, route.as_str()) {
        (Method::GET, _) => tokio::task::spawn_blocking(move || viewer.get(&route, &query)).await,
        (Method::POST, "/api/steer") => {
            let Ok(body) = axum::body::to_bytes(body, usize::MAX).await else {
                return StatusCode::BAD_REQUEST.into_response();
            };
            tokio::task::spawn_blocking(move || viewer.steer(&body)).await
        }
        (Method::POST, _) => Ok((StatusCode::NOT_FOUND, error("not found"))),
        _ => return StatusCode::NOT_IMPLEMENTED.into_response(),
    };
    let (status, data) = answer
        .unwrap_or_else(|failed| (StatusCode::INTERNAL_SERVER_ERROR, error(failed.to_string())));
    let headers = [
        (header::CONTENT_TYPE, "application/json"),
        (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
    ];
    (status, headers, dump(&data, true)).into_response()
}

/// 32 bytes of URL-safe text from the system random source.
fn new_token() -> String {
    let mut digest = Sha256::new();
    for _ in 0..3 {
        digest.update(Uuid::new_v4().as_bytes());
    }
    URL_SAFE_NO_PAD.encode(digest.finalize())
}

/// Binds the first IPv4 address of `host`, as Python's `HTTPServer` does.
async fn bind(host: &str, port: i64) -> Result<Option<TcpListener>, Fail> {
    let port = u16::try_from(port)
        .map_err(|_| python_error("OverflowError", "bind(): port must be 0-65535."))?;
    let addresses: Vec<_> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|failed| python_error("gaierror", failed.to_string()))?
        .collect();
    if addresses.iter().any(|address| !address.ip().is_loopback()) {
        return Ok(None);
    }
    let address = addresses
        .into_iter()
        .find(|address| address.is_ipv4())
        .ok_or_else(|| {
            python_error(
                "gaierror",
                "[Errno -9] Address family for hostname not supported",
            )
        })?;
    TcpListener::bind(address)
        .await
        .map(Some)
        .map_err(|failed| python_error("OSError", failed.to_string()))
}

/// Why a viewer for `host` is refused.
pub(crate) fn refusal(host: &str) -> String {
    format!("the viewer only binds loopback addresses, not '{host}'")
}

/// Starts a viewer and gives its task and connection details, or nothing when
/// `host` is refused.
pub(crate) async fn launch(
    workspace: &str,
    host: &str,
    port: i64,
) -> Result<Option<(JoinHandle<()>, Value)>, Fail> {
    if host.is_empty() {
        return Ok(None);
    }
    let Some(listener) = bind(host, port).await? else {
        return Ok(None);
    };
    let port = listener
        .local_addr()
        .map_err(|failed| python_error("OSError", failed.to_string()))?
        .port();
    let token = new_token();
    let viewer = Arc::new(Viewer {
        workspace: workspace.into(),
        token: token.clone(),
    });
    let app = Router::new().fallback(handle).with_state(viewer);
    let server = tokio::spawn(async move {
        if let Err(failed) = axum::serve(listener, app).await {
            eprintln!("engagement viewer stopped: {failed}");
        }
    });
    let details = json!({
        "url": format!("http://{host}:{port}/?token={token}"),
        "host": host,
        "port": port,
        "token": token,
        "workspace": workspace,
    });
    Ok(Some((server, details)))
}

/// The tool: its viewer serves until the process ends, like Python's daemon
/// thread.
async fn start(workspace: &str, host: &str, port: i64) -> Result<String, Fail> {
    Ok(match launch(workspace, host, port).await? {
        Some((_, details)) => pretty(&details),
        None => error_json(refusal(host)),
    })
}

pub fn tools() -> Vec<ToolRef> {
    let schema = json!({
        "type": "object",
        "properties": {
            "host": {"type": "string", "default": "127.0.0.1"},
            "port": {"type": "integer", "default": 0},
        },
    });
    let viewer = tool_fn(
        "start_engagement_viewer",
        VIEWER_DOC,
        schema,
        |args, runtime: ToolRuntime| async move {
            let args = Args::new("start_engagement_viewer", &args);
            let host = args.text("host", "127.0.0.1")?;
            let port = args.integer("port", 0)?;
            let workspace = runtime
                .state
                .get("workspace_path")
                .and_then(Value::as_str)
                .filter(|path| !path.is_empty());
            let reply = match workspace {
                Some(workspace) => start(workspace, host, port).await?,
                None => error_json(UNBOUND),
            };
            Ok::<_, Fail>(Value::String(reply))
        },
    );
    vec![viewer.into_ref()]
}

#[cfg(test)]
mod tests;
