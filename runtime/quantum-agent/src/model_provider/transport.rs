//! Chat Completions requests whose answers keep the fields that
//! `ChatOpenAi` drops. It builds the request, with the same address, headers
//! and credential; only sending and reading happen here, with the same retries
//! and error kinds.

use std::time::Duration;

use futures::StreamExt;
use quantum_agent_harness::prelude::{ChatModel, ChatOpenAi, Fail, OpenAiConfig};
use quantum_agent_harness::quantum_agent_llm::chat_model::ModelRequest;
use quantum_agent_harness::quantum_agent_llm::http::build_client;
use quantum_agent_harness::quantum_agent_llm::openai::{
    PreparedRequest, add_chunks, chat_result, chunk_from_stream, chunk_to_message,
};
use reqwest::Response;
use reqwest::header::HeaderMap;
use serde_json::{Map, Value, json};

use super::Family;
use crate::python_tool::{python_error, truthy};

const CONTEXT_OVERFLOW: [&str; 4] = [
    "context_length_exceeded",
    "Input tokens exceed the configured limit",
    "prompt is too long",
    "ContextWindowExceededError",
];
/// openai-python follows a `Retry-After` up to two minutes.
const MAX_RETRY_AFTER: f64 = 120.0;

/// The credential of the bound client. A key that cannot be read stops the
/// request, which would otherwise go out without one.
pub(crate) type Key = Result<Option<String>, Fail>;

pub(super) struct Transport {
    key: Key,
    http: Result<reqwest::Client, String>,
}

impl Transport {
    pub(super) fn new(config: &OpenAiConfig, key: Key) -> Self {
        // The framework's client, which keeps loopback requests off a system proxy.
        let http = build_client(
            &config.base_url,
            config.connect_timeout,
            config.read_timeout,
        )
        .map_err(|error| error.to_string());
        Self { key, http }
    }

    /// `ChatOpenAi::invoke` that also keeps the family's message field.
    pub(super) async fn invoke(
        &self,
        family: Family,
        model: &ChatOpenAi,
        mut request: ModelRequest,
        stream: bool,
    ) -> Result<Value, Fail> {
        let stream = stream && !request.bind_kwargs.contains_key("response_format");
        let prepared = prepare(model, &request, stream)?;
        if prepared.path != "/chat/completions" {
            return model.invoke(request).await;
        }
        request.extend_metadata(&model.ls_params());
        let run = format!("lc_run--{}", request.run_id());
        let response = self.send(model, &prepared).await?;
        let mut message = if stream {
            read_stream(family, response, &run, &request).await?
        } else {
            let parsed = prepared.body.get("response_format").is_some();
            read_message(family, response, &run, parsed).await?
        };
        let kept = message["additional_kwargs"].clone();
        request.emit_final(&mut message);
        // The final event may be rebuilt from text and tool calls alone.
        family.keep(&kept, &mut message);
        Ok(message)
    }

    async fn send(&self, model: &ChatOpenAi, request: &PreparedRequest) -> Result<Response, Fail> {
        let config = model.config();
        let key = self.key.clone()?;
        let http = self.http.as_ref();
        let http = http.map_err(|error| python_error("OpenAIError", error.as_str()))?;
        let url = format!("{}{}", config.base_url.trim_end_matches('/'), request.path);
        let body = serde_json::to_vec(&request.body)
            .map_err(|error| python_error("TypeError", error.to_string()))?;
        let headers = headers(model, request, key.as_deref());
        for attempt in 0.. {
            let mut outgoing = http.post(&url).body(body.clone());
            for (name, value) in &headers {
                outgoing = outgoing.header(name, value);
            }
            let outgoing = outgoing.header("x-stainless-retry-count", attempt.to_string());
            let last = attempt >= config.max_retries;
            let delay = match outgoing.send().await {
                Ok(response) if response.status().is_success() => return Ok(response),
                Ok(response) if last || !should_retry(&response) => {
                    return Err(status_error(response).await);
                }
                Ok(response) => retry_delay(attempt, Some(response.headers())),
                Err(error) if last => return Err(connection_error(&error)),
                Err(_) => retry_delay(attempt, None),
            };
            tokio::time::sleep(delay).await;
        }
        unreachable!("the last attempt returns")
    }
}

fn prepare(
    model: &ChatOpenAi,
    request: &ModelRequest,
    stream: bool,
) -> Result<PreparedRequest, Fail> {
    let extra = request.builtin_tools();
    let bound = if extra.is_empty() {
        model.clone()
    } else {
        let mut tools = model.config().builtin_tools.clone();
        tools.extend(extra.iter().cloned());
        model.bind(&Map::from_iter([("builtin_tools".into(), tools.into())]))?
    };
    let (messages, tools) = (&request.messages, &request.tools);
    let mut prepared = bound.prepare_with(messages, tools, &request.bind_kwargs, stream)?;
    if let Some(body) = prepared.body.as_object_mut() {
        body.insert("stream".into(), stream.into());
        if !stream {
            body.shift_remove("stream_options");
        }
    }
    Ok(prepared)
}

/// A configured `Authorization` header replaces the key, as in `ChatOpenAi`.
fn headers(
    model: &ChatOpenAi,
    request: &PreparedRequest,
    key: Option<&str>,
) -> Vec<(String, String)> {
    let mut headers = model.request_headers(request);
    headers.retain(|(name, _)| !name.eq_ignore_ascii_case("x-stainless-retry-count"));
    let configured = model.config().default_headers.iter().rev();
    let authorization = configured
        .filter(|(name, _)| name.eq_ignore_ascii_case("authorization"))
        .map(|(_, value)| value.clone())
        .next()
        .or_else(|| key.map(|key| format!("Bearer {key}")));
    headers.extend(authorization.map(|value| ("authorization".into(), value)));
    headers
}

fn connection_error(error: &reqwest::Error) -> Fail {
    if error.is_timeout() {
        python_error("OpenAITimeoutError", "Request timed out.")
    } else {
        python_error("OpenAIConnectionError", "Connection error.")
    }
}

fn retry_after(headers: &HeaderMap) -> Option<f64> {
    let number = |name| -> Option<f64> { headers.get(name)?.to_str().ok()?.trim().parse().ok() };
    number("retry-after-ms")
        .map(|milliseconds| milliseconds / 1000.0)
        .or_else(|| number("retry-after"))
        .filter(|seconds| seconds.is_finite())
}

fn should_retry(response: &Response) -> bool {
    let headers = response.headers();
    if retry_after(headers).is_some_and(|seconds| seconds > MAX_RETRY_AFTER) {
        return false;
    }
    let asked = headers.get("x-should-retry");
    match asked.and_then(|value| value.to_str().ok()) {
        Some("true") => true,
        Some("false") => false,
        _ => {
            let status = response.status().as_u16();
            matches!(status, 408 | 409 | 429) || status >= 500
        }
    }
}

/// Half a second, doubled up to eight, less up to a quarter of it at random.
fn retry_delay(attempt: usize, headers: Option<&HeaderMap>) -> Duration {
    let asked = headers.and_then(retry_after);
    if let Some(seconds) = asked.filter(|seconds| (0.0..=MAX_RETRY_AFTER).contains(seconds))
        && seconds > 0.0
    {
        return Duration::from_secs_f64(seconds);
    }
    let seconds = [0.5, 1.0, 2.0, 4.0].get(attempt).copied().unwrap_or(8.0);
    let random = f64::from(uuid::Uuid::new_v4().as_fields().0) / f64::from(u32::MAX);
    Duration::from_secs_f64(seconds * (1.0 - 0.25 * random))
}

async fn status_error(response: Response) -> Fail {
    let status = response.status().as_u16();
    // A body that cannot be read leaves the status to report.
    let body: Value = response.json().await.unwrap_or_default();
    let error = body.get("error").unwrap_or(&body);
    let detail = error.get("message").and_then(Value::as_str);
    let message = match detail.filter(|detail| !detail.is_empty()) {
        Some(detail) => format!("Error code: {status} - {detail}"),
        None => format!("Error code: {status}"),
    };
    let overflow = CONTEXT_OVERFLOW.iter().any(|sign| message.contains(sign));
    let kind = match status {
        400 if overflow => "OpenAIContextOverflowError",
        400 => "OpenAIInvalidRequestError",
        _ if message.contains("exceeds the context window") => "OpenAIAPIContextOverflowError",
        401 => "OpenAIAuthenticationError",
        403 => "OpenAIPermissionDeniedError",
        404 => "OpenAIModelNotFoundError",
        409 => "ConflictError",
        422 => "UnprocessableEntityError",
        429 => "OpenAIRateLimitError",
        500.. => "OpenAIAPIError",
        _ => "APIStatusError",
    };
    python_error(kind, message)
}

async fn read_message(
    family: Family,
    response: Response,
    run: &str,
    parsed: bool,
) -> Result<Value, Fail> {
    let text = response.text().await;
    let text = text.map_err(|error| connection_error(&error))?;
    // A malformed provider response may contain user text or credentials.
    // The parse location is useful without reflecting any response bytes.
    let raw: Value = serde_json::from_str(&text).map_err(|error| {
        python_error(
            "APIResponseValidationError",
            format!("invalid JSON response: {error}"),
        )
    })?;
    let messages = chat_result(&raw, run, Map::new(), parsed)?;
    let mut message = messages.into_iter().next().unwrap_or_else(|| json!({}));
    if let Some(sent) = raw.pointer("/choices/0/message") {
        family.keep(sent, &mut message);
    }
    Ok(message)
}

async fn read_stream(
    family: Family,
    response: Response,
    run: &str,
    request: &ModelRequest,
) -> Result<Value, Fail> {
    let events = request.stream_handle();
    let mut lines = Lines::default();
    let mut merged: Option<Value> = None;
    let mut bytes = response.bytes_stream();
    'reading: while let Some(part) = bytes.next().await {
        lines.push(&part.map_err(|error| connection_error(&error))?);
        while let Some(event) = lines.next_event() {
            if event.data.starts_with("[DONE]") {
                break 'reading;
            }
            let Some(chunk) = chunk(family, &event, run)? else {
                continue;
            };
            events.emit_chunk(chunk.clone());
            merged = Some(match merged {
                Some(merged) => add_chunks(merged, &chunk)?,
                None => chunk,
            });
        }
    }
    // An empty stream is an empty answer.
    let empty = json!({"choices": [{"index": 0, "delta": {}}]});
    let merged = merged.or_else(|| chunk_from_stream(&empty, run, None));
    Ok(chunk_to_message(merged.unwrap_or_default()))
}

/// The message chunk of one event, or the error that it reports.
fn chunk(family: Family, event: &Event, run: &str) -> Result<Option<Value>, Fail> {
    let raw: Value = serde_json::from_str(&event.data)
        .map_err(|error| python_error("APIError", format!("invalid stream event: {error}")))?;
    let error = raw.get("error").filter(|error| truthy(error));
    if error.is_some() || event.name == "error" {
        let error = error.unwrap_or(&raw);
        let field = |name: &str| error.get(name).and_then(Value::as_str);
        let server = [field("code"), field("type")].contains(&Some("server_error"));
        let kind = if server {
            "OpenAIStreamServerError"
        } else {
            "APIError"
        };
        let message = field("message").unwrap_or("An error occurred during streaming");
        return Err(python_error(kind, message));
    }
    let mut chunk = chunk_from_stream(&raw, run, None);
    if let (Some(chunk), Some(delta)) = (&mut chunk, raw.pointer("/choices/0/delta")) {
        family.keep(delta, chunk);
    }
    Ok(chunk)
}

#[derive(Default)]
struct Event {
    name: String,
    data: String,
}

/// Decodes server-sent events from parts that may end anywhere.
#[derive(Default)]
struct Lines {
    waiting: Vec<u8>,
    event: Event,
}

impl Lines {
    fn push(&mut self, part: &[u8]) {
        self.waiting.extend_from_slice(part);
    }

    /// The next complete event that carries data.
    fn next_event(&mut self) -> Option<Event> {
        while let Some(end) = self.waiting.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = self.waiting.drain(..=end).collect();
            let line = String::from_utf8_lossy(&line);
            let line = line.trim_end_matches(['\r', '\n']);
            if line.is_empty() {
                let event = std::mem::take(&mut self.event);
                if !event.data.is_empty() {
                    return Some(event);
                }
                continue;
            }
            let (field, value) = line.split_once(':').unwrap_or((line, ""));
            let value = value.strip_prefix(' ').unwrap_or(value);
            match field {
                "event" => self.event.name = value.into(),
                "data" if self.event.data.is_empty() => self.event.data = value.into(),
                "data" => self.event.data = format!("{}\n{value}", self.event.data),
                _ => {}
            }
        }
        None
    }
}
