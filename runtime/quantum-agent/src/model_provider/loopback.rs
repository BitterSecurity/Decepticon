//! A local server that gives recorded replies and notes the requests.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

#[derive(Default)]
struct Shared {
    replies: Vec<Value>,
    seen: Mutex<Vec<Value>>,
}

pub(crate) struct Loopback {
    pub(crate) port: u16,
    shared: Arc<Shared>,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Loopback {
    fn drop(&mut self) {
        self.server.abort();
    }
}

fn is_client_header(name: &str) -> bool {
    let names = [
        "host",
        "connection",
        "content-length",
        "accept-encoding",
        "user-agent",
    ];
    names.contains(&name) || name.starts_with("x-stainless-")
}

/// Repeated headers are joined, so that a second credential shows.
fn headers(map: &HeaderMap) -> BTreeMap<String, String> {
    let mut headers: BTreeMap<String, String> = BTreeMap::new();
    for (name, value) in map {
        if !is_client_header(name.as_str()) {
            let value = value.to_str().unwrap();
            let joined = headers.entry(name.to_string());
            joined
                .and_modify(|all| all.push_str(&format!(" AND {value}")))
                .or_insert_with(|| value.into());
        }
    }
    headers
}

async fn answer(
    State(shared): State<Arc<Shared>>,
    uri: Uri,
    map: HeaderMap,
    body: Bytes,
) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or_default();
    let count = {
        let mut seen = shared.seen.lock().unwrap();
        seen.push(json!({"path": uri.path(), "headers": headers(&map), "body": body}));
        seen.len()
    };
    let reply = &shared.replies[count.min(shared.replies.len()) - 1];
    let status = reply["status"].as_u64().unwrap_or(200);
    let status = StatusCode::from_u16(u16::try_from(status).unwrap()).unwrap();
    let (kind, text) = match (&reply["events"], reply["text"].as_str()) {
        (Value::Array(events), _) => {
            let events: String = events
                .iter()
                .map(|event| format!("data: {event}\n\n"))
                .collect();
            ("text/event-stream", events + "data: [DONE]\n\n")
        }
        (_, Some(text)) => ("application/json", text.into()),
        _ => ("application/json", reply["json"].to_string()),
    };
    let mut response = (status, [(header::CONTENT_TYPE, kind)], text).into_response();
    for (name, value) in reply["headers"].as_object().into_iter().flatten() {
        let name = header::HeaderName::from_bytes(name.as_bytes()).unwrap();
        let value = value.as_str().unwrap().parse().unwrap();
        response.headers_mut().insert(name, value);
    }
    response
}

impl Loopback {
    pub(crate) async fn start(replies: &Value) -> Self {
        let shared = Arc::new(Shared {
            replies: replies.as_array().cloned().unwrap_or_default(),
            seen: Mutex::default(),
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let router = Router::new().fallback(answer).with_state(shared.clone());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self {
            port,
            shared,
            server,
        }
    }

    pub(crate) fn seen(&self) -> Vec<Value> {
        self.shared.seen.lock().unwrap().clone()
    }
}
