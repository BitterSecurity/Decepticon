//! Loopback servers shared by integration tests.
#![allow(dead_code, reason = "each test binary uses a subset")]

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::Request;
use axum::response::Response;
use serde_json::{Value, json};

/// Headers whose value depends on the connection rather than the client.
const SKIPPED: [&str; 4] = ["host", "connection", "content-length", "accept-encoding"];

#[derive(Clone, Debug)]
pub struct Seen {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl Seen {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    pub fn json(&self) -> Value {
        serde_json::from_str(&self.body).expect("JSON request body")
    }

    pub fn to_golden(&self) -> Value {
        let headers: serde_json::Map<String, Value> = self
            .headers
            .iter()
            .map(|(key, value)| (key.clone(), value.clone().into()))
            .collect();
        json!({ "method": self.method, "url": self.url, "headers": headers, "body": self.body })
    }
}

/// A server that records requests and answers them with a function.
pub struct Server {
    pub url: String,
    seen: Arc<Mutex<Vec<Seen>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Server {
    pub async fn start(reply: impl Fn(&Seen) -> Response + Send + Sync + 'static) -> Self {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        let reply = Arc::new(reply);
        let app = Router::new().fallback(move |request: Request| {
            let (log, reply) = (log.clone(), reply.clone());
            async move {
                let request = record(request).await;
                log.lock().expect("log").push(request.clone());
                reply(&request)
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("loopback listener");
        let url = format!("http://{}", listener.local_addr().expect("address"));
        let task = tokio::spawn(async move { axum::serve(listener, app).await.expect("server") });
        Self { url, seen, task }
    }

    pub fn requests(&self) -> Vec<Seen> {
        self.seen.lock().expect("log").clone()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn record(request: Request) -> Seen {
    let (parts, body) = request.into_parts();
    let bytes = axum::body::to_bytes(body, usize::MAX)
        .await
        .expect("request body");
    let mut headers: Vec<_> = parts
        .headers
        .iter()
        .filter(|(name, _)| !SKIPPED.contains(&name.as_str()))
        .map(|(name, value)| {
            (
                name.to_string(),
                String::from_utf8_lossy(value.as_bytes()).into_owned(),
            )
        })
        .collect();
    headers.sort();
    Seen {
        method: parts.method.to_string(),
        url: parts.uri.to_string(),
        headers,
        body: String::from_utf8_lossy(&bytes).into_owned(),
    }
}

pub fn reply_json(status: u16, value: &Value) -> Response {
    reply(status, "application/json", Body::from(value.to_string()))
}

pub fn reply(status: u16, content_type: &str, body: Body) -> Response {
    Response::builder()
        .status(status)
        .header("content-type", content_type)
        .body(body)
        .expect("response")
}

/// An event stream whose connection breaks after the last chunk.
pub fn broken_stream(chunk: &'static str) -> Body {
    let chunks = [
        Ok(Bytes::from(chunk)),
        Err(std::io::Error::other("synthetic stream interruption")),
    ];
    let delayed = futures::StreamExt::then(futures::stream::iter(chunks), |chunk| async move {
        if chunk.is_err() {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        chunk
    });
    Body::from_stream(delayed)
}
