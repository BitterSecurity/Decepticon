//! Operator LLM timeouts for the Rust OpenAI-compatible client.
//!
//! Python reads `DECEPTICON_LLM_TIMEOUT_SECONDS` for the whole-request guard
//! and `DECEPTICON_LLM__TIMEOUT` for the HTTP transport. The same names set
//! the Rust request deadline and read timeout. Only expiry of the request
//! deadline is reported as `LLM request timed out after N seconds`.

use std::time::{Duration, Instant};

use quantum_agent_harness::prelude::{ChatModel, ChatOpenAi};
use quantum_agent_harness::quantum_agent::checkpoint::value::BoxFut;
use quantum_agent_harness::quantum_agent::errors::{Fail, fail};
use quantum_agent_harness::quantum_agent_llm::chat_model::{
    ModelRequest, StructuredOptions, ToolSpec,
};
use serde_json::{Map, Value};

const REQUEST_TIMEOUT_ENV: &str = "DECEPTICON_LLM_TIMEOUT_SECONDS";
const TRANSPORT_TIMEOUT_ENV: &str = "DECEPTICON_LLM__TIMEOUT";
const DEFAULT_REQUEST_TIMEOUT_SECONDS: f64 = 600.0;
const DEFAULT_TRANSPORT_TIMEOUT_SECONDS: f64 = 120.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct LlmTimeouts {
    pub request: Duration,
    pub transport: Duration,
    request_seconds: f64,
}

pub(crate) fn resolve_llm_timeouts() -> Result<LlmTimeouts, Fail> {
    resolve_llm_timeouts_from(|key| std::env::var(key).ok())
}

fn resolve_llm_timeouts_from(env: impl Fn(&str) -> Option<String>) -> Result<LlmTimeouts, Fail> {
    let transport_raw = trimmed(env(TRANSPORT_TIMEOUT_ENV));
    let transport_seconds = match transport_raw.as_deref() {
        Some(raw) => parse_positive_seconds(TRANSPORT_TIMEOUT_ENV, raw)?,
        None => DEFAULT_TRANSPORT_TIMEOUT_SECONDS,
    };
    let request_seconds = if let Some(raw) = trimmed(env(REQUEST_TIMEOUT_ENV)) {
        parse_positive_seconds(REQUEST_TIMEOUT_ENV, &raw)?
    } else if let Some(raw) = transport_raw.as_deref() {
        parse_positive_seconds(TRANSPORT_TIMEOUT_ENV, raw)?
    } else {
        DEFAULT_REQUEST_TIMEOUT_SECONDS
    };
    Ok(LlmTimeouts {
        request: duration_from_seconds(REQUEST_TIMEOUT_ENV, request_seconds)?,
        transport: duration_from_seconds(TRANSPORT_TIMEOUT_ENV, transport_seconds)?,
        request_seconds,
    })
}

fn trimmed(value: Option<String>) -> Option<String> {
    value
        .map(|raw| raw.trim().to_owned())
        .filter(|raw| !raw.is_empty())
}

fn parse_positive_seconds(source: &str, raw: &str) -> Result<f64, Fail> {
    let value = raw.parse::<f64>().map_err(|_| {
        fail(
            "ValueError",
            format!("{source} must be a number (got {raw:?})"),
        )
    })?;
    if !value.is_finite() || value <= 0.0 {
        return Err(fail(
            "ValueError",
            format!("{source} must be greater than 0"),
        ));
    }
    Ok(value)
}

fn duration_from_seconds(source: &str, seconds: f64) -> Result<Duration, Fail> {
    Duration::try_from_secs_f64(seconds)
        .map_err(|_| fail("ValueError", format!("{source} must be greater than 0")))
}

pub(crate) fn apply_llm_timeouts(
    config: &mut quantum_agent_harness::prelude::OpenAiConfig,
) -> Result<LlmTimeouts, Fail> {
    let timeouts = resolve_llm_timeouts()?;
    config.timeout = Some(timeouts.request);
    config.read_timeout = timeouts.transport;
    Ok(timeouts)
}

pub(crate) fn share_openai_model(model: ChatOpenAi) -> std::sync::Arc<dyn ChatModel> {
    let request_seconds = model
        .config()
        .timeout
        .map(|timeout| timeout.as_secs_f64())
        .unwrap_or(DEFAULT_REQUEST_TIMEOUT_SECONDS);
    std::sync::Arc::new(TimeoutReportingModel {
        inner: model,
        request_seconds,
    })
}

struct TimeoutReportingModel {
    inner: ChatOpenAi,
    request_seconds: f64,
}

impl TimeoutReportingModel {
    fn report(&self, started: Instant, error: Fail) -> Fail {
        match error {
            Fail::Py(kind, message)
                if kind == "OpenAITimeoutError"
                    && message == "Request timed out."
                    && started.elapsed().as_secs_f64() + 0.001 >= self.request_seconds =>
            {
                fail(
                    "OpenAITimeoutError",
                    format!(
                        "LLM request timed out after {} seconds",
                        format_seconds(self.request_seconds)
                    ),
                )
            }
            other => other,
        }
    }
}

fn format_seconds(seconds: f64) -> String {
    if seconds.fract() == 0.0 {
        format!("{}", seconds as u64)
    } else {
        let text = format!("{seconds}");
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}

impl ChatModel for TimeoutReportingModel {
    fn invoke(&self, req: ModelRequest) -> BoxFut<Result<Value, Fail>> {
        let inner = self.inner.clone();
        let request_seconds = self.request_seconds;
        Box::pin(async move {
            let started = Instant::now();
            let reporter = TimeoutReportingModel {
                inner: inner.clone(),
                request_seconds,
            };
            inner
                .invoke(req)
                .await
                .map_err(|error| reporter.report(started, error))
        })
    }

    fn invoke_structured(
        &self,
        messages: Vec<Value>,
        schema: Value,
    ) -> BoxFut<Result<Value, Fail>> {
        let inner = self.inner.clone();
        let request_seconds = self.request_seconds;
        Box::pin(async move {
            let started = Instant::now();
            let reporter = TimeoutReportingModel {
                inner: inner.clone(),
                request_seconds,
            };
            inner
                .invoke_structured(messages, schema)
                .await
                .map_err(|error| reporter.report(started, error))
        })
    }

    fn invoke_structured_with(
        &self,
        req: ModelRequest,
        schema: Value,
        opts: StructuredOptions,
    ) -> BoxFut<Result<Value, Fail>> {
        let inner = self.inner.clone();
        let request_seconds = self.request_seconds;
        Box::pin(async move {
            let started = Instant::now();
            let reporter = TimeoutReportingModel {
                inner: inner.clone(),
                request_seconds,
            };
            inner
                .invoke_structured_with(req, schema, opts)
                .await
                .map_err(|error| reporter.report(started, error))
        })
    }

    fn bind_tools(&self, tools: &[ToolSpec]) -> Result<(), Fail> {
        self.inner.bind_tools(tools)
    }

    fn bind_tools_with_builtin(&self, tools: &[ToolSpec], builtin: &[Value]) -> Result<(), Fail> {
        self.inner.bind_tools_with_builtin(tools, builtin)
    }

    fn tags(&self) -> Vec<String> {
        self.inner.tags()
    }

    fn profile(&self) -> Option<Map<String, Value>> {
        self.inner.profile()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quantum_agent_harness::prelude::{OpenAiConfig, messages};
    use std::collections::HashMap;
    use tokio::io::AsyncReadExt;
    use tokio::net::TcpListener;

    fn env_map(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect();
        move |key| map.get(key).cloned()
    }

    #[test]
    fn unset_timeouts_keep_python_defaults() {
        let timeouts = resolve_llm_timeouts_from(env_map(&[])).expect("defaults");
        assert_eq!(timeouts.request, Duration::from_secs(600));
        assert_eq!(timeouts.transport, Duration::from_secs(120));
    }

    #[test]
    fn published_transport_knob_sets_request_and_transport() {
        let timeouts = resolve_llm_timeouts_from(env_map(&[(TRANSPORT_TIMEOUT_ENV, "600")]))
            .expect("published knob");
        assert_eq!(timeouts.request, Duration::from_secs(600));
        assert_eq!(timeouts.transport, Duration::from_secs(600));
    }

    #[test]
    fn request_override_does_not_change_transport() {
        let timeouts = resolve_llm_timeouts_from(env_map(&[
            (REQUEST_TIMEOUT_ENV, "30"),
            (TRANSPORT_TIMEOUT_ENV, "120"),
        ]))
        .expect("split knobs");
        assert_eq!(timeouts.request, Duration::from_secs(30));
        assert_eq!(timeouts.transport, Duration::from_secs(120));
    }

    #[test]
    fn invalid_timeout_fails_loudly() {
        let error = resolve_llm_timeouts_from(env_map(&[(TRANSPORT_TIMEOUT_ENV, "nope")]))
            .expect_err("non-numeric");
        assert_eq!(
            error.to_string(),
            "ValueError: DECEPTICON_LLM__TIMEOUT must be a number (got \"nope\")"
        );
        let error = resolve_llm_timeouts_from(env_map(&[(REQUEST_TIMEOUT_ENV, "0")]))
            .expect_err("non-positive");
        assert_eq!(
            error.to_string(),
            "ValueError: DECEPTICON_LLM_TIMEOUT_SECONDS must be greater than 0"
        );
    }

    async fn hold_open_server() -> String {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("loopback listener");
        let address = listener.local_addr().expect("loopback address");
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buffer = [0_u8; 1024];
                    let _ = socket.read(&mut buffer).await;
                    tokio::time::sleep(Duration::from_secs(30)).await;
                });
            }
        });
        format!("http://{address}/v1")
    }

    fn client(endpoint: &str, request: Duration, transport: Duration) -> TimeoutReportingModel {
        let directory = tempfile::tempdir().expect("key directory");
        let key_file = directory.path().join("key");
        std::fs::write(&key_file, "local-test-key").expect("key file");
        let mut config = OpenAiConfig::new(endpoint, "local-test")
            .api_key_file(key_file)
            .timeout(request);
        config.read_timeout = transport;
        config.max_retries = 0;
        // Keep the key file until the client has read it.
        let model = ChatOpenAi::new(config).expect("client");
        drop(directory);
        TimeoutReportingModel {
            inner: model,
            request_seconds: request.as_secs_f64(),
        }
    }

    #[tokio::test]
    async fn request_guard_expiry_names_the_configured_seconds() {
        let endpoint = hold_open_server().await;
        let model = client(
            &endpoint,
            Duration::from_millis(200),
            Duration::from_secs(5),
        );
        let error = model
            .invoke(ModelRequest::new(
                vec![messages::human("hello", None)],
                vec![],
            ))
            .await
            .expect_err("guard expiry");
        assert_eq!(
            error.to_string(),
            "OpenAITimeoutError: LLM request timed out after 0.2 seconds"
        );
    }

    #[tokio::test]
    async fn transport_timeout_keeps_the_client_timeout_text() {
        let endpoint = hold_open_server().await;
        let model = client(
            &endpoint,
            Duration::from_secs(5),
            Duration::from_millis(200),
        );
        let error = model
            .invoke(ModelRequest::new(
                vec![messages::human("hello", None)],
                vec![],
            ))
            .await
            .expect_err("transport timeout");
        assert_eq!(error.to_string(), "OpenAITimeoutError: Request timed out.");
    }

    #[test]
    fn share_keeps_the_applied_request_timeout() {
        let directory = tempfile::tempdir().expect("key directory");
        let key_file = directory.path().join("key");
        std::fs::write(&key_file, "local-test-key").expect("key file");
        let mut config =
            OpenAiConfig::new("http://127.0.0.1:9/v1", "local-test").api_key_file(key_file);
        let timeouts = apply_llm_timeouts(&mut config).expect("timeouts");
        assert_eq!(config.timeout, Some(timeouts.request));
        assert_eq!(config.read_timeout, timeouts.transport);
        let _shared = share_openai_model(ChatOpenAi::new(config).expect("client"));
    }
}
