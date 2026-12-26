//! Loopback HTTP service that answers with recorded responses.

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use tokio::net::TcpListener;

struct Recorded {
    routes: Value,
    requests: Mutex<Vec<Value>>,
}

/// A running service; `requests` returns what it received.
pub(super) struct Service {
    pub(super) url: String,
    recorded: Arc<Recorded>,
    task: tokio::task::JoinHandle<()>,
}

async fn answer(
    State(recorded): State<Arc<Recorded>>,
    method: Method,
    uri: Uri,
    body: Bytes,
) -> Response {
    let sent: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    recorded
        .requests
        .lock()
        .expect("requests")
        .push(json!({"method": method.as_str(), "path": uri.path(), "body": sent}));
    let Some(route) = recorded.routes.get(uri.path()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let status = route["status"].as_u64().expect("status") as u16;
    let status = StatusCode::from_u16(status).expect("status");
    let body = route["body"].as_str().expect("body").to_owned();
    (status, [(header::LOCATION, "/elsewhere")], body).into_response()
}

impl Service {
    pub(super) async fn start(routes: Value) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
        let url = format!("http://{}", listener.local_addr().expect("address"));
        let recorded = Arc::new(Recorded {
            routes,
            requests: Mutex::default(),
        });
        let app = Router::new().fallback(answer).with_state(recorded.clone());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });
        Self {
            url,
            recorded,
            task,
        }
    }

    pub(super) fn requests(&self) -> Value {
        json!(*self.recorded.requests.lock().expect("requests"))
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.task.abort();
    }
}
