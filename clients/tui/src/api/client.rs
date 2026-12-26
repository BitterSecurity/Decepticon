//! Thread and run endpoints.

use std::rc::Rc;

use reqwest::Method;
use serde_json::{Map, Value, json};

use super::caller::AsyncCaller;
use super::stream::{self, StreamRequest};
use super::{ApiFuture, EventStream};
use crate::env::Env;
use crate::error::Result;
use crate::http::{Http, Request};
use crate::js;
use crate::signal::AbortSignal;

/// Body of a new run. Absent members are omitted from the request.
#[derive(Clone, Debug, Default)]
pub struct RunPayload {
    pub input: Option<Value>,
    pub command: Option<Value>,
    pub config: Option<Value>,
    pub signal: AbortSignal,
}

#[derive(Clone, Debug, Default)]
pub struct JoinOptions {
    pub last_event_id: String,
    pub signal: AbortSignal,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ThreadSearch {
    pub metadata: Value,
    pub limit: usize,
    pub offset: usize,
}

/// The server operations the client performs.
pub trait GraphApi {
    fn create_thread(&self, metadata: Value) -> ApiFuture<Value>;
    fn update_thread(&self, thread_id: &str, metadata: Value) -> ApiFuture<Value>;
    fn get_thread(&self, thread_id: &str, signal: AbortSignal) -> ApiFuture<Value>;
    /// Threads by most recent update.
    fn search_threads(&self, search: ThreadSearch) -> ApiFuture<Value>;
    fn get_state(&self, thread_id: &str, signal: AbortSignal) -> ApiFuture<Value>;
    fn cancel_run(
        &self,
        thread_id: &str,
        run_id: &str,
        wait: bool,
        action: &str,
        signal: AbortSignal,
    ) -> ApiFuture<Value>;
    /// Start a resumable run that survives a disconnect.
    fn stream_run(&self, thread_id: &str, assistant_id: &str, payload: RunPayload) -> EventStream;
    /// Attach to an existing run without cancelling it on disconnect.
    fn join_stream(&self, thread_id: &str, run_id: &str, options: JoinOptions) -> EventStream;
}

#[derive(Clone)]
pub struct LangGraphClient {
    caller: AsyncCaller,
    api_url: String,
    headers: Rc<Vec<(String, String)>>,
}

/// The first non-empty LangGraph API key variable, trimmed and unquoted.
pub fn api_key(env: &Env) -> Option<String> {
    let raw = [
        "LANGGRAPH_API_KEY",
        "LANGSMITH_API_KEY",
        "LANGCHAIN_API_KEY",
    ]
    .iter()
    .find_map(|name| env.non_empty(name))?;
    let key = js::trim(&raw);
    let key = key.strip_prefix(['"', '\'']).unwrap_or(key);
    let key = key.strip_suffix(['"', '\'']).unwrap_or(key);
    (!key.is_empty()).then(|| key.into())
}

impl LangGraphClient {
    pub fn new(http: Http, api_url: &str, api_key: Option<String>) -> Self {
        Self {
            caller: AsyncCaller::new(http),
            api_url: api_url.strip_suffix('/').unwrap_or(api_url).into(),
            headers: Rc::new(
                api_key
                    .map(|key| ("x-api-key".into(), key))
                    .into_iter()
                    .collect(),
            ),
        }
    }

    fn request(&self, method: Method, path: &str) -> Request {
        Request {
            method,
            url: format!("{}{path}", self.api_url),
            headers: self.headers.to_vec(),
            ..Request::default()
        }
    }

    fn send(&self, request: Request, signal: AbortSignal) -> ApiFuture<Value> {
        let caller = self.caller.clone();
        Box::pin(async move { read_body(caller.fetch(request, &signal).await?).await })
    }

    fn events(&self, initial: Request, query: &str, signal: AbortSignal) -> EventStream {
        let mut reconnect_headers = initial.headers.clone();
        reconnect_headers.retain(|(name, _)| name != "content-type");
        stream::open(StreamRequest {
            caller: self.caller.clone(),
            base_url: self.api_url.clone(),
            initial,
            query: query.into(),
            reconnect_headers,
            signal,
        })
    }
}

async fn read_body(response: crate::http::Response) -> Result<Value> {
    if matches!(response.status(), 202 | 204) {
        return Ok(Value::Null);
    }
    response.json().await
}

impl GraphApi for LangGraphClient {
    fn create_thread(&self, metadata: Value) -> ApiFuture<Value> {
        let request = self
            .request(Method::POST, "/threads")
            .json(&json!({ "metadata": metadata }));
        self.send(request, AbortSignal::default())
    }

    fn update_thread(&self, thread_id: &str, metadata: Value) -> ApiFuture<Value> {
        let request = self.request(Method::PATCH, &format!("/threads/{thread_id}"));
        self.send(
            request.json(&json!({ "metadata": metadata })),
            AbortSignal::default(),
        )
    }

    fn get_thread(&self, thread_id: &str, signal: AbortSignal) -> ApiFuture<Value> {
        self.send(
            self.request(Method::GET, &format!("/threads/{thread_id}")),
            signal,
        )
    }

    fn search_threads(&self, search: ThreadSearch) -> ApiFuture<Value> {
        let body = json!({
            "metadata": search.metadata,
            "limit": search.limit,
            "offset": search.offset,
            "sort_by": "updated_at",
            "sort_order": "desc",
        });
        let request = self.request(Method::POST, "/threads/search").json(&body);
        self.send(request, AbortSignal::default())
    }

    fn get_state(&self, thread_id: &str, signal: AbortSignal) -> ApiFuture<Value> {
        self.send(
            self.request(Method::GET, &format!("/threads/{thread_id}/state")),
            signal,
        )
    }

    fn cancel_run(
        &self,
        thread_id: &str,
        run_id: &str,
        wait: bool,
        action: &str,
        signal: AbortSignal,
    ) -> ApiFuture<Value> {
        let wait = u8::from(wait);
        let path = format!("/threads/{thread_id}/runs/{run_id}/cancel?wait={wait}&action={action}");
        self.send(self.request(Method::POST, &path), signal)
    }

    fn stream_run(&self, thread_id: &str, assistant_id: &str, payload: RunPayload) -> EventStream {
        let mut body = Map::new();
        let optional = [
            ("input", payload.input),
            ("command", payload.command),
            ("config", payload.config),
        ];
        for (name, value) in optional {
            if let Some(value) = value {
                body.insert(name.into(), value);
            }
        }
        body.insert("stream_mode".into(), json!(crate::streaming::STREAM_MODES));
        body.insert("stream_subgraphs".into(), true.into());
        body.insert("stream_resumable".into(), true.into());
        body.insert("assistant_id".into(), assistant_id.into());
        body.insert("on_disconnect".into(), "continue".into());
        let request = self
            .request(Method::POST, &format!("/threads/{thread_id}/runs/stream"))
            .json(&Value::Object(body));
        self.events(request, "", payload.signal)
    }

    fn join_stream(&self, thread_id: &str, run_id: &str, options: JoinOptions) -> EventStream {
        let mut request = self.request(
            Method::GET,
            &format!("/threads/{thread_id}/runs/{run_id}/stream"),
        );
        if !options.last_event_id.is_empty() {
            request = request.header("last-event-id", options.last_event_id);
        }
        self.events(request, "cancel_on_disconnect=0", options.signal)
    }
}
