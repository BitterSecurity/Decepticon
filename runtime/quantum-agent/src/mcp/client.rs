use std::time::Duration;

use futures::StreamExt;
use reqwest::Client;
use serde_json::{Value, json};

use super::McpError;
use super::config::ServerConfig;

const PAGE: usize = 100;

#[derive(Clone)]
pub(crate) struct QuantumClient {
    http: Client,
    base: String,
}

#[derive(Clone, Debug)]
pub(crate) struct GraphInfo {
    pub assistant_id: String,
    pub graph_id: String,
    pub name: String,
}

impl QuantumClient {
    pub(crate) fn new(config: &ServerConfig) -> Result<Self, McpError> {
        let http = decepticon_quantum_runtime::api_auth::with_client_token_for_url(
            Client::builder(),
            &config.langgraph_url,
        )
        .timeout(Duration::from_secs_f64(config.request_timeout_seconds))
        .build()
        .map_err(|error| McpError::startup(format!("http client: {error}")))?;
        Ok(Self {
            http,
            base: config.langgraph_url.trim_end_matches('/').to_owned(),
        })
    }

    pub(crate) fn base_url(&self) -> &str {
        &self.base
    }

    pub(crate) async fn list_graphs(&self) -> Result<Vec<GraphInfo>, String> {
        let mut assistants = Vec::new();
        let mut offset = 0;
        loop {
            let page = self
                .post_json(
                    "/assistants/search",
                    json!({ "limit": PAGE, "offset": offset }),
                )
                .await?;
            let rows = page.as_array().cloned().unwrap_or_default();
            let count = rows.len();
            assistants.extend(rows);
            if count < PAGE {
                break;
            }
            offset += PAGE;
        }
        Ok(assistants
            .into_iter()
            .map(|entry| GraphInfo {
                assistant_id: string_field(&entry, "assistant_id"),
                graph_id: string_field(&entry, "graph_id"),
                name: {
                    let name = string_field(&entry, "name");
                    if name.is_empty() {
                        string_field(&entry, "graph_id")
                    } else {
                        name
                    }
                },
            })
            .collect())
    }

    pub(crate) async fn list_threads(&self, limit: usize) -> Result<Vec<Value>, String> {
        let page = self
            .post_json(
                "/threads/search",
                json!({
                    "limit": limit,
                    "sort_by": "updated_at",
                    "sort_order": "desc"
                }),
            )
            .await?;
        Ok(page.as_array().cloned().unwrap_or_default())
    }

    pub(crate) async fn get_state(&self, thread_id: &str) -> Result<Value, String> {
        self.get_json(&format!("/threads/{thread_id}/state")).await
    }

    pub(crate) async fn latest_run(&self, thread_id: &str) -> Result<Option<Value>, String> {
        let page = self
            .get_json(&format!("/threads/{thread_id}/runs?limit=1"))
            .await?;
        Ok(page.as_array().and_then(|rows| rows.first()).cloned())
    }

    pub(crate) async fn create_thread(&self, metadata: Value) -> Result<Value, String> {
        self.post_json("/threads", json!({ "metadata": metadata }))
            .await
    }

    pub(crate) async fn create_run(&self, thread_id: &str, body: Value) -> Result<Value, String> {
        self.post_json(&format!("/threads/{thread_id}/runs"), body)
            .await
    }

    pub(crate) async fn cancel_run(&self, thread_id: &str, run_id: &str) -> Result<(), String> {
        self.post_json(
            &format!("/threads/{thread_id}/runs/{run_id}/cancel"),
            json!({}),
        )
        .await?;
        Ok(())
    }

    pub(crate) async fn watch_run(
        &self,
        thread_id: &str,
        run_id: &str,
        max_seconds: f64,
        max_events: usize,
    ) -> Result<(Vec<Value>, bool), String> {
        let url = format!(
            "{}/threads/{thread_id}/runs/{run_id}/stream?stream_mode=custom&stream_mode=updates&stream_mode=messages",
            self.base
        );
        let response = self
            .http
            .get(url)
            .send()
            .await
            .map_err(|error| format!("watch stream failed: {error}"))?;
        if !response.status().is_success() {
            return Err(format!(
                "watch stream failed: HTTP {}",
                response.status().as_u16()
            ));
        }
        let mut stream = response.bytes_stream();
        let deadline = tokio::time::Instant::now() + Duration::from_secs_f64(max_seconds);
        let mut buffer = String::new();
        let mut events = Vec::new();
        let mut event_name = String::new();
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            match tokio::time::timeout(remaining, stream.next()).await {
                Ok(Some(Ok(chunk))) => {
                    buffer.push_str(&String::from_utf8_lossy(&chunk));
                    while let Some(pos) = buffer.find('\n') {
                        let line = buffer[..pos].trim_end_matches('\r').to_owned();
                        buffer.drain(..=pos);
                        if let Some(name) = line.strip_prefix("event:") {
                            event_name = name.trim().to_owned();
                        } else if let Some(data) = line.strip_prefix("data:") {
                            let compact = compact_data(data.trim());
                            if !event_name.is_empty() {
                                events.push(json!({ "event": event_name, "data": compact }));
                                event_name.clear();
                                if events.len() >= max_events {
                                    return Ok((events, true));
                                }
                            }
                        } else if line.is_empty() {
                            event_name.clear();
                        }
                    }
                }
                Ok(Some(Err(error))) => return Err(format!("watch stream failed: {error}")),
                Ok(None) | Err(_) => break,
            }
        }
        Ok((events, false))
    }

    pub(crate) async fn get_json(&self, path: &str) -> Result<Value, String> {
        let response = self
            .http
            .get(format!("{}{path}", self.base))
            .send()
            .await
            .map_err(|error| format!("GET {path} failed: {error}"))?;
        decode_response("GET", path, response).await
    }

    pub(crate) async fn post_json(&self, path: &str, body: Value) -> Result<Value, String> {
        let response = self
            .http
            .post(format!("{}{path}", self.base))
            .json(&body)
            .send()
            .await
            .map_err(|error| format!("POST {path} failed: {error}"))?;
        decode_response("POST", path, response).await
    }

    pub(crate) async fn request_json(
        &self,
        method: reqwest::Method,
        url: &str,
    ) -> Result<Value, String> {
        let response = self
            .http
            .request(method.clone(), url)
            .send()
            .await
            .map_err(|error| format!("{method} {url} failed: {error}"))?;
        decode_response(method.as_str(), url, response).await
    }
}

async fn decode_response(
    method: &str,
    path: &str,
    response: reqwest::Response,
) -> Result<Value, String> {
    let status = response.status();
    let text = response
        .text()
        .await
        .map_err(|error| format!("{method} {path} failed: {error}"))?;
    if !status.is_success() {
        return Err(format!(
            "{method} {path} failed: HTTP {} {text}",
            status.as_u16()
        ));
    }
    if text.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(&text)
        .map_err(|error| format!("{method} {path} returned invalid JSON: {error}"))
}

fn string_field(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

fn compact_data(data: &str) -> String {
    if data.len() <= 600 {
        data.to_owned()
    } else {
        format!("{}…", &data[..600])
    }
}
