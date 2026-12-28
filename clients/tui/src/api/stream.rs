//! Run streams with the SDK's transparent reconnection (`streamWithRetry`).

use std::collections::VecDeque;
use std::time::Duration;

use futures::StreamExt;
use reqwest::Method;

use super::EventStream;
use super::auth::same_origin;
use super::caller::{AsyncCaller, random};
use super::sse::{LineDecoder, SseDecoder, StreamPart};
use crate::error::{Error, Result};
use crate::http::{Request, Response};
use crate::signal::AbortSignal;

const MAX_RECONNECTS: u32 = 5;

/// How to open, and reopen, one event stream.
pub struct StreamRequest {
    pub caller: AsyncCaller,
    pub base_url: String,
    pub initial: Request,
    /// Query appended to both the initial and the reconnect URL.
    pub query: String,
    /// Headers without a body's content type, reused for reconnects.
    pub reconnect_headers: Vec<(String, String)>,
    pub signal: AbortSignal,
}

struct Reader {
    response: Response,
    lines: LineDecoder,
    events: SseDecoder,
    ready: VecDeque<Result<StreamPart>>,
    ended: bool,
}

struct State {
    request: StreamRequest,
    reader: Option<Reader>,
    reconnect_path: Option<String>,
    last_event_id: Option<String>,
    attempt: u32,
    finished: bool,
}

pub fn open(request: StreamRequest) -> EventStream {
    let state = State {
        request,
        reader: None,
        reconnect_path: None,
        last_event_id: None,
        attempt: 0,
        finished: false,
    };
    futures::stream::unfold(state, |mut state| async move {
        let item = state.next().await?;
        Some((item, state))
    })
    .boxed_local()
}

impl State {
    async fn next(&mut self) -> Option<Result<StreamPart>> {
        while !self.finished {
            if self.request.signal.is_aborted() {
                self.finished = true;
                return None;
            }
            match self.step().await {
                Ok(Some(part)) => return Some(Ok(part)),
                Ok(None) => self.finished = self.reader.as_ref().is_some_and(|reader| reader.ended),
                Err(error) => {
                    if let Err(error) = self.recover(error).await {
                        self.finished = true;
                        return Some(Err(error));
                    }
                }
            }
        }
        None
    }

    async fn step(&mut self) -> Result<Option<StreamPart>> {
        let Some(reader) = &mut self.reader else {
            self.connect().await?;
            return Ok(None);
        };
        let part = reader.read().await?;
        if let Some(id) = part.as_ref().and_then(|part| part.id.clone()) {
            self.last_event_id = Some(id);
        }
        Ok(part)
    }

    async fn connect(&mut self) -> Result<()> {
        let request = match &self.reconnect_path {
            None => self.request.initial.clone(),
            Some(path) => self.reconnect_request(path),
        };
        let mut request = request;
        if !self.request.query.is_empty() {
            let joiner = if request.url.contains('?') { '&' } else { '?' };
            request.url = format!("{}{joiner}{}", request.url, self.request.query);
        }
        if !same_origin(&request.url, &self.request.base_url) {
            return Err(Error::new("Quantum API request changed origin"));
        }
        let response = self
            .request
            .caller
            .fetch(request, &self.request.signal)
            .await?;
        if matches!(response.status(), 204 | 205) {
            return Err(Error::new("Expected response body from stream endpoint"));
        }
        if let Some(path) = response.header("location").filter(|path| !path.is_empty()) {
            self.reconnect_path = Some(path);
        }
        check_content_type(&response)?;
        self.reader = Some(Reader {
            response,
            lines: LineDecoder::default(),
            events: SseDecoder::default(),
            ready: VecDeque::new(),
            ended: false,
        });
        Ok(())
    }

    fn reconnect_request(&self, path: &str) -> Request {
        let mut headers = self.request.reconnect_headers.clone();
        if let Some(id) = &self.last_event_id {
            headers.retain(|(name, _)| !name.eq_ignore_ascii_case("last-event-id"));
            headers.push(("last-event-id".into(), id.clone()));
        }
        Request {
            method: Method::GET,
            url: format!("{}{path}", self.request.base_url),
            headers,
            redirect: self.request.initial.redirect,
            ..Request::default()
        }
    }

    /// Wait before reconnecting, or hand back the error that ends the stream.
    async fn recover(&mut self, error: Error) -> Result<()> {
        let reading = self.reader.take().is_some();
        let resumable = self.reconnect_path.is_some() && !self.request.signal.is_aborted();
        if !resumable || !(reading || is_network_error(&error)) {
            return Err(error);
        }
        self.attempt += 1;
        if self.attempt > MAX_RECONNECTS {
            return Err(Error::named(
                "MaxReconnectAttemptsError",
                format!("Exceeded maximum SSE reconnection attempts ({MAX_RECONNECTS})"),
            ));
        }
        let backoff = (1000 * 2_u64.pow(self.attempt - 1)).min(5000) as f64 + random() * 1000.0;
        tokio::time::sleep(Duration::from_millis(backoff as u64)).await;
        Ok(())
    }
}

impl Reader {
    /// `None` means either "no complete event yet" or, once `ended`, the end.
    async fn read(&mut self) -> Result<Option<StreamPart>> {
        if let Some(part) = self.ready.pop_front() {
            return part.map(Some);
        }
        if let Some(chunk) = self.response.chunk().await? {
            for line in self.lines.push(&chunk) {
                self.ready.extend(self.events.line(&line).transpose());
            }
            return Ok(None);
        }
        if let Some(line) = self.lines.finish()
            && let Some(part) = self.events.line(&line)?
        {
            return Ok(Some(part));
        }
        let last = self.events.finish()?;
        self.ended = last.is_none();
        Ok(last)
    }
}

fn check_content_type(response: &Response) -> Result<()> {
    let Some(header) = response.header("content-type") else {
        return Ok(());
    };
    let kind = header.split(';').next().unwrap_or_default();
    if kind.is_empty() || kind.contains("text/event-stream") {
        return Ok(());
    }
    Err(Error::new(format!(
        "Expected response header Content-Type to contain 'text/event-stream', got '{kind}'"
    )))
}

fn is_network_error(error: &Error) -> bool {
    let message = error.message.to_lowercase();
    error.name == "TypeError"
        && [
            "fetch",
            "network",
            "connection",
            "error sending request",
            "load failed",
            "terminated",
        ]
        .iter()
        .any(|text| message.contains(text))
}
