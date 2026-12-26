//! Generative UI components (`quantum-agent.json` `ui`, `langgraph_api.api.ui`).
//!
//! The components are bundled by upstream's bundler (`npx @langchain/langgraph-ui`, run by the
//! CLI) into a directory with `schemas.json` (`{graph_id: {name, assets: [file, …]}}`) and
//! `public/<graph_id>/<asset>`. `POST /ui/{graph_id}` with `{"name": …}` answers the HTML that
//! loads the graph's assets (`<link rel="stylesheet">` for CSS, `<script … onload=…render(…)>`
//! for JS), 404 `UI not found for graph '…'` for an unknown graph; `GET /ui/{graph_id}/{file}`
//! serves the assets (without authentication).

use std::path::PathBuf;

use axum::extract::{Path, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use bytes::Bytes;
use serde_json::Value;

use crate::state::App;

/// Where the bundled UI is (`<dir>/schemas.json`, `<dir>/public`).
#[derive(Clone, Debug, Default)]
pub struct UiConfig {
    pub root: Option<PathBuf>,
}

impl UiConfig {
    /// `QUANTUM_AGENT_UI_ROOT_DIR`, else `.quantum-agent/ui` when `QUANTUM_AGENT_UI` is set.
    pub fn from_env() -> Self {
        let root = std::env::var("QUANTUM_AGENT_UI_ROOT_DIR")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var("QUANTUM_AGENT_UI").ok().filter(|s| !s.is_empty()).map(|_| PathBuf::from(".quantum-agent/ui")));
        UiConfig { root }
    }

    fn schemas(&self) -> serde_json::Map<String, Value> {
        let Some(root) = &self.root else { return Default::default() };
        std::fs::read(root.join("schemas.json")).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).and_then(|v| v.as_object().cloned()).unwrap_or_default()
    }
}

pub fn routes() -> axum::Router<App> {
    axum::Router::new().route("/ui/{*path}", get(asset).post(render))
}

/// `quote(value, safe="")`.
fn quote(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect::<String>().replace('+', "%20")
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#x27;")
}

/// `json.dumps` of a string (non-ASCII escaped, as Python's default).
fn py_json_str(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || (c as u32) > 0x7e => {
                let mut buf = [0u16; 2];
                for u in c.encode_utf16(&mut buf) {
                    out.push_str(&format!("\\u{u:04x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

async fn render(State(app): State<App>, Path(path): Path<String>, body: Bytes) -> Response {
    if path.contains('/') {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let graph_id = path;
    let name = serde_json::from_slice::<Value>(&body).ok().and_then(|v| v.get("name").cloned()).unwrap_or(Value::Null);
    let schemas = app.ui.schemas();
    let Some(schema) = schemas.get(&graph_id) else {
        // a `Response` without a media type: no content-type (as the reference's)
        let mut r = Response::new(axum::body::Body::from(format!("UI not found for graph '{graph_id}'")));
        *r.status_mut() = StatusCode::NOT_FOUND;
        return r;
    };
    let js_name: String = graph_id.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    let mut out = Vec::new();
    for f in schema.get("assets").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
        let base = std::path::Path::new(f).file_name().and_then(|n| n.to_str()).unwrap_or(f);
        let url = html_escape(&format!("/ui/{}/{}", quote(&graph_id), quote(base)));
        if base.ends_with(".css") {
            out.push(format!("<link rel=\"stylesheet\" href=\"{url}\" />"));
        } else if base.ends_with(".js") {
            let safe_name = html_escape(&match &name {
                Value::String(s) => py_json_str(s),
                other => other.to_string(),
            });
            out.push(format!("<script src=\"{url}\" onload='__LGUI_{js_name}.render({safe_name}, \"{{{{shadowRootId}}}}\")'></script>"));
        }
    }
    let mut r = out.join("\n").into_response();
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html"));
    r
}

/// `GET /ui/<graph>/<file>`: a bundled asset (`StaticFiles`).
async fn asset(State(app): State<App>, Path(path): Path<String>) -> Response {
    // no bundle directory: the reference's `StaticFiles(check_dir=False)` fails (500)
    let Some(root) = app.ui.root.as_ref().filter(|r| r.join("public").is_dir()) else {
        return (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response();
    };
    let rel = std::path::Path::new(&path);
    if rel.components().any(|c| !matches!(c, std::path::Component::Normal(_))) {
        return (StatusCode::NOT_FOUND, "Not Found").into_response();
    }
    let file = root.join("public").join(rel);
    match tokio::fs::read(&file).await {
        Ok(bytes) => {
            let ct = match file.extension().and_then(|e| e.to_str()) {
                Some("js" | "mjs") => "text/javascript; charset=utf-8",
                Some("css") => "text/css; charset=utf-8",
                Some("json") => "application/json",
                Some("html") => "text/html; charset=utf-8",
                Some("svg") => "image/svg+xml",
                Some("png") => "image/png",
                Some("map") => "application/json",
                _ => "application/octet-stream",
            };
            ([(header::CONTENT_TYPE, ct)], bytes).into_response()
        }
        Err(_) => (StatusCode::NOT_FOUND, "Not Found").into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers() {
        assert_eq!(quote("a b/c"), "a%20b%2Fc");
        assert_eq!(py_json_str("héllo\"x"), "\"h\\u00e9llo\\\"x\"");
        assert_eq!(html_escape("\"<a>'"), "&quot;&lt;a&gt;&#x27;");
    }
}
