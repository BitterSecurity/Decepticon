//! Per-run proxy credential binding for a selected OpenAI-compatible model.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use quantum_agent_harness::agents::{Fut, Middleware, ModelCall, ModelResult, Next};
use quantum_agent_harness::prelude::{
    CVal, Channel, ChatModel, ChatOpenAi, Fail, OpenAiConfig, StateKey,
};
use quantum_agent_harness::quantum_agent_llm::openai::ApiKey;
use regex::Regex;
use serde_json::Value;

const DESTINATION_ENV: &str = "DECEPTICON_QUANTUM_MODEL_BASE_URL";
const BIND_REFUSED: &str = "Failed to bind per-run proxy credential; model dispatch refused";
const ROUTE_SAMPLING_EXCLUSIONS: &[&str] = &["kilo/openai/gpt-5.4", "vercel/moonshotai/kimi-k3"];

static KEY_FILE_SEQ: AtomicU64 = AtomicU64::new(0);

pub struct ProxyKeyOverrideMiddleware;

impl Middleware for ProxyKeyOverrideMiddleware {
    fn name(&self) -> String {
        "ProxyKeyOverrideMiddleware".into()
    }

    fn channels(&self) -> Vec<(String, StateKey)> {
        vec![(
            "proxy_api_key".into(),
            Channel::BinOp {
                reducer: Arc::new(|current: &CVal, update: &CVal| {
                    Ok(if update.to_value().is_null() {
                        current.clone()
                    } else {
                        update.clone()
                    })
                }),
                init: None,
            }
            .into(),
        )]
    }

    fn has_wrap_model_call(&self) -> bool {
        true
    }

    fn wrap_model_call<'a>(
        &'a self,
        mut request: ModelCall,
        next: Next<'a>,
    ) -> Fut<'a, Result<ModelResult, Fail>> {
        Box::pin(async move {
            let Some(key) = read_proxy_key(&request) else {
                return next.run(request).await;
            };
            request.model = rebind_selected_model(&request.model, &key)?;
            next.run(request).await
        })
    }
}

fn refuse() -> Fail {
    Fail::Py("RuntimeError", BIND_REFUSED.into())
}

fn read_proxy_key(request: &ModelCall) -> Option<String> {
    request
        .ctx
        .context()
        .and_then(Value::as_object)
        .and_then(|context| present_key(context.get("proxy_api_key")))
        .or_else(|| present_key(request.state.get("proxy_api_key")))
}

fn present_key(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .map(str::to_owned)
}

fn configured_proxy_destination() -> Option<String> {
    std::env::var(DESTINATION_ENV)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn rebind_selected_model(
    model: &Arc<dyn ChatModel>,
    key: &str,
) -> Result<Arc<dyn ChatModel>, Fail> {
    let mut config = crate::llm_timeout::recover_openai_config(model).ok_or_else(refuse)?;
    let destination = configured_proxy_destination().ok_or_else(refuse)?;
    config.base_url = destination;
    rewrite_auth_headers(&mut config, key);
    if model_drops_temperature(&config.model) {
        config.temperature = None;
    }
    let rebound = bind_client(config, key).map_err(|_| refuse())?;
    Ok(crate::llm_timeout::share_openai_model(rebound))
}

fn rewrite_auth_headers(config: &mut OpenAiConfig, key: &str) {
    config
        .default_headers
        .retain(|(name, _)| !name.eq_ignore_ascii_case("authorization"));
    for (name, value) in &mut config.default_headers {
        if name.eq_ignore_ascii_case("x-litellm-api-key") {
            *value = key.to_owned();
        }
    }
}

fn bind_client(mut config: OpenAiConfig, key: &str) -> Result<ChatOpenAi, Fail> {
    let path = unique_key_path();
    write_private_key(&path, key)?;
    config.api_key = ApiKey::File(path.clone());
    let built = ChatOpenAi::new(config);
    let _ = fs::remove_file(&path);
    built
}

fn unique_key_path() -> PathBuf {
    let seq = KEY_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "decepticon-proxy-key-{}-{}-{}",
        std::process::id(),
        seq,
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0)
    ))
}

fn write_private_key(path: &Path, key: &str) -> Result<(), Fail> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|_| refuse())?;
    file.write_all(key.as_bytes()).map_err(|_| refuse())?;
    file.flush().map_err(|_| refuse())?;
    Ok(())
}

fn model_drops_temperature(model: &str) -> bool {
    let slug = claude_model_base(model).unwrap_or_else(|| {
        model
            .rsplit('/')
            .next()
            .unwrap_or(model)
            .to_ascii_lowercase()
    });
    ROUTE_SAMPLING_EXCLUSIONS
        .iter()
        .any(|route| model.eq_ignore_ascii_case(route))
        || slug.starts_with("claude-opus-4")
        || slug.starts_with("claude-opus-5")
        || slug.starts_with("claude-sonnet-5")
        || slug.starts_with("claude-fable-5")
        || slug.starts_with("claude-haiku-5-5")
        || model_is_kimi_coding(model)
        || model.ends_with("/gemini-3.8-flash")
        || model.starts_with("openai/gpt-5.6-")
        || model_uses_responses_api(model)
}

fn model_uses_responses_api(model: &str) -> bool {
    model.starts_with("openai/gpt-6-") || model.starts_with("openai/gpt-6.1-")
}

fn model_is_kimi_coding(model: &str) -> bool {
    let slug = model
        .rsplit('/')
        .next()
        .unwrap_or(model)
        .to_ascii_lowercase();
    slug.starts_with("kimi-for-coding") || slug == "k3" || slug == "k3-256k"
}

fn claude_model_base(model: &str) -> Option<String> {
    let slug = model.rsplit('/').next()?.to_ascii_lowercase();
    let slug = Regex::new(r"^(?:(?:us|eu|apac|global)\.)?anthropic\.")
        .expect("Claude namespace regex")
        .replace(&slug, "");
    let captures = Regex::new(
        r"^(claude-(?:opus|sonnet|haiku|fable)-\d+(?:[-.]\d{1,2})?)(?:[-@]\d{8})?(?:-v\d+(?::\d+)?)?$",
    )
    .expect("Claude identity regex")
    .captures(&slug)?;
    Some(captures[1].replace('.', "-"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    use axum::Router;
    use axum::body::Bytes;
    use axum::extract::State;
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::IntoResponse;
    use axum::routing::post;
    use quantum_agent_harness::prelude::*;
    use serde_json::json;

    use crate::agent::{AgentBuild, build_agent};
    use crate::model_override::ModelOverrideMiddleware;
    use crate::run_controls::RunControlsMiddleware;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    const CONSTRUCTION_KEY: &str = "fixture-construction-key";
    const CONSTRUCTION_HEADER: &str = "Bearer fixture-original-header";
    const PER_RUN_KEY: &str = "fixture-current-key";
    const CONTEXT_KEY: &str = "fixture-context-key";
    const STATE_KEY: &str = "fixture-state-key";

    #[derive(Clone, Debug)]
    struct CapturedCall {
        host: String,
        path: String,
        headers: Vec<(String, String)>,
        body: Value,
    }

    impl CapturedCall {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(header, _)| header.eq_ignore_ascii_case(name))
                .map(|(_, value)| value.as_str())
        }

        fn header_blob(&self) -> String {
            self.headers
                .iter()
                .map(|(name, value)| format!("{name}:{value}"))
                .collect::<Vec<_>>()
                .join("\n")
        }
    }

    #[derive(Clone)]
    struct Loopback {
        host: String,
        calls: Arc<Mutex<Vec<CapturedCall>>>,
        fail_models: Arc<Mutex<Vec<String>>>,
    }

    struct DestinationGuard {
        previous: Option<String>,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl DestinationGuard {
        fn set(url: &str) -> Self {
            let lock = ENV_LOCK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let previous = std::env::var(DESTINATION_ENV).ok();
            unsafe { std::env::set_var(DESTINATION_ENV, url) };
            Self {
                previous,
                _lock: lock,
            }
        }

        fn unset() -> Self {
            let lock = ENV_LOCK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let previous = std::env::var(DESTINATION_ENV).ok();
            unsafe { std::env::remove_var(DESTINATION_ENV) };
            Self {
                previous,
                _lock: lock,
            }
        }
    }

    impl Drop for DestinationGuard {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => unsafe { std::env::set_var(DESTINATION_ENV, value) },
                None => unsafe { std::env::remove_var(DESTINATION_ENV) },
            }
        }
    }

    async fn capture(
        State(loopback): State<Loopback>,
        headers: HeaderMap,
        body: Bytes,
    ) -> impl IntoResponse {
        let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        let path = if parsed.get("input").is_some() {
            "/v1/responses"
        } else {
            "/v1/chat/completions"
        };
        let host = headers
            .get("host")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_owned();
        loopback.calls.lock().expect("calls").push(CapturedCall {
            host: if host.is_empty() {
                loopback.host.clone()
            } else {
                host
            },
            path: path.into(),
            headers: headers
                .iter()
                .map(|(name, value)| {
                    (
                        name.as_str().to_owned(),
                        value.to_str().unwrap_or("").to_owned(),
                    )
                })
                .collect(),
            body: parsed.clone(),
        });
        let model = parsed
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        if loopback
            .fail_models
            .lock()
            .expect("fail models")
            .iter()
            .any(|failed| failed == &model)
        {
            return (StatusCode::INTERNAL_SERVER_ERROR, "provider failed").into_response();
        }
        if parsed.get("stream") == Some(&Value::Bool(true)) {
            let payload = format!(
                "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                json!({
                    "id": "chatcmpl-local",
                    "object": "chat.completion.chunk",
                    "created": 0,
                    "model": model,
                    "choices": [{
                        "index": 0,
                        "delta": {"role": "assistant", "content": "fixture accepted"},
                        "finish_reason": null
                    }]
                }),
                json!({
                    "id": "chatcmpl-local",
                    "object": "chat.completion.chunk",
                    "created": 0,
                    "model": model,
                    "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]
                })
            );
            return (
                StatusCode::OK,
                [("content-type", "text/event-stream")],
                payload,
            )
                .into_response();
        }
        if path == "/v1/responses" {
            return axum::Json(json!({
                "id": "resp-local",
                "object": "response",
                "created_at": 0,
                "model": model,
                "status": "completed",
                "output": [{
                    "type": "message",
                    "id": "msg-local",
                    "role": "assistant",
                    "status": "completed",
                    "content": [{"type": "output_text", "text": "fixture accepted", "annotations": []}]
                }],
                "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}
            }))
            .into_response();
        }
        axum::Json(json!({
            "id": "chatcmpl-local",
            "object": "chat.completion",
            "created": 0,
            "model": model,
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "fixture accepted"},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
        }))
        .into_response()
    }

    async fn start_loopback() -> (Loopback, tokio::task::JoinHandle<()>) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let fail_models = Arc::new(Mutex::new(Vec::new()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("loopback listener");
        let address = listener.local_addr().expect("loopback address");
        let loopback = Loopback {
            host: address.to_string(),
            calls: calls.clone(),
            fail_models,
        };
        let app = Router::new()
            .route("/v1/chat/completions", post(capture))
            .route("/v1/responses", post(capture))
            .with_state(loopback.clone());
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("loopback serve");
        });
        (loopback, server)
    }

    fn leftover_headers() -> Vec<(String, String)> {
        vec![
            ("Authorization".into(), CONSTRUCTION_HEADER.into()),
            ("x-litellm-api-key".into(), CONSTRUCTION_KEY.into()),
            ("x-api-key".into(), "fixture-customer-provider".into()),
            ("x-trace-fixture".into(), "retained".into()),
        ]
    }

    fn openai_model(
        endpoint: &str,
        model_id: &str,
        key_file: &Path,
        temperature: Option<f64>,
        leftover: bool,
    ) -> (Arc<dyn ChatModel>, OpenAiConfig) {
        let mut config = OpenAiConfig::new(endpoint, model_id).api_key_file(key_file);
        config.temperature = temperature;
        config.max_retries = 0;
        if leftover {
            config.default_headers = leftover_headers();
        }
        if model_id.starts_with("openai/gpt-6-") || model_id.starts_with("openai/gpt-6.1-") {
            config.use_responses_api = Some(true);
            config.temperature = None;
        }
        crate::llm_timeout::apply_llm_timeouts(&mut config).expect("timeouts");
        let client = ChatOpenAi::new(config.clone()).expect("client");
        (crate::llm_timeout::share_openai_model(client), config)
    }

    fn specialist_graph(
        model: Arc<dyn ChatModel>,
        template: Option<OpenAiConfig>,
        fallbacks: Vec<String>,
    ) -> Graph {
        build_agent(AgentBuild {
            model,
            role: "blue_cell".into(),
            system_prompt: "Test specialist".into(),
            backend: Arc::new(StateBackend),
            subagents: vec![],
            tools: vec![],
            model_info: ModelInfo::default(),
            step_budget: None,
            budget: None,
            sandbox_notification: None,
            model_override: template.as_ref().map(|config| {
                Arc::new(ModelOverrideMiddleware::openai(
                    "blue_cell".into(),
                    config.clone(),
                )) as _
            }),
            run_controls: template.map(|config| {
                Arc::new(RunControlsMiddleware::openai_with_defaults(
                    "blue_cell".into(),
                    config,
                    fallbacks,
                )) as _
            }),
        })
        .expect("graph")
    }

    fn coordinator_graph(model: Arc<dyn ChatModel>) -> Graph {
        build_agent(AgentBuild {
            model,
            role: "decepticon".into(),
            system_prompt: "Test coordinator".into(),
            backend: Arc::new(StateBackend),
            subagents: vec![],
            tools: vec![],
            model_info: ModelInfo::default(),
            step_budget: None,
            budget: None,
            sandbox_notification: None,
            model_override: None,
            run_controls: None,
        })
        .expect("coordinator")
    }

    fn reply_text(result: &Value) -> String {
        messages::content_text(
            result["messages"]
                .as_array()
                .and_then(|messages| messages.last())
                .expect("reply"),
        )
    }

    fn assert_per_run_auth(call: &CapturedCall, key: &str) {
        assert_eq!(
            call.header("authorization"),
            Some(format!("Bearer {key}").as_str())
        );
        assert_ne!(call.header("authorization"), Some(CONSTRUCTION_HEADER));
        assert_eq!(call.header("x-litellm-api-key"), Some(key));
        assert_eq!(call.header("x-api-key"), Some("fixture-customer-provider"));
        assert_eq!(call.header("x-trace-fixture"), Some("retained"));
        let blob = call.header_blob();
        assert!(!blob.contains(CONSTRUCTION_KEY), "{blob}");
        assert!(!blob.contains("fixture-original-header"), "{blob}");
    }

    fn key_file() -> (tempfile::TempDir, PathBuf) {
        let directory = tempfile::tempdir().expect("key directory");
        let path = directory.path().join("key");
        std::fs::write(&path, CONSTRUCTION_KEY).expect("key file");
        (directory, path)
    }

    #[test]
    fn coordinator_graph_declares_proxy_api_key_input() {
        let graph = coordinator_graph(Arc::new(GenericFakeChatModel::new([json!("ready")])));
        assert!(
            graph.input_keys.iter().any(|key| key == "proxy_api_key"),
            "{:?}",
            graph.input_keys
        );
    }

    #[tokio::test]
    async fn absent_key_keeps_the_construction_credential() {
        let (loopback, server) = start_loopback().await;
        let endpoint = format!("http://{}/v1", loopback.host);
        let _destination = DestinationGuard::set(&endpoint);
        let (_directory, path) = key_file();
        let (model, _) = openai_model(&endpoint, "openai/gpt-5.5", &path, Some(0.4), false);
        let graph = Arc::new(specialist_graph(model, None, vec![]));
        let result = graph
            .invoke(json!({"messages": [{"role": "user", "content": "hello"}]}))
            .await
            .expect("graph");
        assert_eq!(reply_text(&result.value), "fixture accepted");
        let calls = loopback.calls.lock().expect("calls");
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0].header("authorization"),
            Some(format!("Bearer {CONSTRUCTION_KEY}").as_str())
        );
        server.abort();
    }

    async fn invoke_or_stream(
        graph: Arc<Graph>,
        input: Value,
        stream: bool,
        context: Option<Value>,
    ) -> Result<(), Fail> {
        if stream || context.is_some() {
            invoke(
                &graph,
                &Saver::memory(),
                "proxy-key-run",
                Input::Value(input),
                &RunOpts {
                    stream: if stream {
                        StreamCfg::new(&[StreamMode::Messages, StreamMode::Values])
                    } else {
                        StreamCfg::default()
                    },
                    context,
                    ..Default::default()
                },
                &mut |_| {},
            )
            .await
        } else {
            graph.invoke(input).await.map(|_| ())
        }
    }

    #[tokio::test]
    async fn present_key_rebinds_invoke_and_stream() {
        for stream in [false, true] {
            let (loopback, server) = start_loopback().await;
            let endpoint = format!("http://{}/v1", loopback.host);
            let _destination = DestinationGuard::set(&endpoint);
            let (_directory, path) = key_file();
            let (model, _) = openai_model(&endpoint, "openai/gpt-5.5", &path, Some(0.4), true);
            let graph = Arc::new(specialist_graph(model, None, vec![]));
            invoke_or_stream(
                graph,
                json!({
                    "messages": [{"role": "user", "content": "hello"}],
                    "proxy_api_key": PER_RUN_KEY
                }),
                stream,
                None,
            )
            .await
            .expect("rebound graph");
            let calls = loopback.calls.lock().expect("calls");
            assert_eq!(calls.len(), 1, "stream={stream}");
            assert_eq!(calls[0].host, loopback.host);
            assert_eq!(calls[0].path, "/v1/chat/completions");
            assert_eq!(calls[0].body["model"], "openai/gpt-5.5");
            assert_eq!(calls[0].body["stream"], stream);
            assert_per_run_auth(&calls[0], PER_RUN_KEY);
            server.abort();
        }
    }

    #[tokio::test]
    async fn rebound_request_uses_the_configured_destination() {
        let (configured, configured_server) = start_loopback().await;
        let (arbitrary, arbitrary_server) = start_loopback().await;
        let configured_url = format!("http://{}/v1", configured.host);
        let arbitrary_url = format!("http://{}/v1", arbitrary.host);
        let _destination = DestinationGuard::set(&configured_url);
        let (_directory, path) = key_file();
        let (model, _) = openai_model(&arbitrary_url, "openai/gpt-5.5", &path, Some(0.4), true);
        let graph = Arc::new(specialist_graph(model, None, vec![]));
        graph
            .invoke(json!({
                "messages": [{"role": "user", "content": "hello"}],
                "proxy_api_key": PER_RUN_KEY
            }))
            .await
            .expect("configured destination");
        assert_eq!(configured.calls.lock().expect("configured").len(), 1);
        assert!(arbitrary.calls.lock().expect("arbitrary").is_empty());
        assert_per_run_auth(
            &configured.calls.lock().expect("configured")[0],
            PER_RUN_KEY,
        );
        configured_server.abort();
        arbitrary_server.abort();
    }

    #[tokio::test]
    async fn runtime_context_key_wins_over_state() {
        let (loopback, server) = start_loopback().await;
        let endpoint = format!("http://{}/v1", loopback.host);
        let _destination = DestinationGuard::set(&endpoint);
        let (_directory, path) = key_file();
        let (model, _) = openai_model(&endpoint, "openai/gpt-5.5", &path, Some(0.4), true);
        let graph = Arc::new(specialist_graph(model, None, vec![]));
        invoke_or_stream(
            graph,
            json!({
                "messages": [{"role": "user", "content": "hello"}],
                "proxy_api_key": STATE_KEY
            }),
            false,
            Some(json!({"proxy_api_key": CONTEXT_KEY})),
        )
        .await
        .expect("context key");
        let calls = loopback.calls.lock().expect("calls");
        assert_eq!(calls.len(), 1);
        assert_per_run_auth(&calls[0], CONTEXT_KEY);
        server.abort();
    }

    #[tokio::test]
    async fn whitespace_key_is_absent() {
        let (loopback, server) = start_loopback().await;
        let endpoint = format!("http://{}/v1", loopback.host);
        let _destination = DestinationGuard::set(&endpoint);
        let (_directory, path) = key_file();
        let (model, _) = openai_model(&endpoint, "openai/gpt-5.5", &path, Some(0.4), false);
        let graph = Arc::new(specialist_graph(model, None, vec![]));
        graph
            .invoke(json!({
                "messages": [{"role": "user", "content": "hello"}],
                "proxy_api_key": "   "
            }))
            .await
            .expect("whitespace");
        let calls = loopback.calls.lock().expect("calls");
        assert_eq!(
            calls[0].header("authorization"),
            Some(format!("Bearer {CONSTRUCTION_KEY}").as_str())
        );
        server.abort();
    }

    #[tokio::test]
    async fn gpt6_rebind_keeps_responses_without_temperature() {
        let (loopback, server) = start_loopback().await;
        let endpoint = format!("http://{}/v1", loopback.host);
        let _destination = DestinationGuard::set(&endpoint);
        let (_directory, path) = key_file();
        let (model, _) = openai_model(&endpoint, "openai/gpt-6-luna", &path, Some(0.4), true);
        let graph = Arc::new(specialist_graph(model, None, vec![]));
        graph
            .invoke(json!({
                "messages": [{"role": "user", "content": "hello"}],
                "proxy_api_key": PER_RUN_KEY
            }))
            .await
            .expect("gpt-6");
        let calls = loopback.calls.lock().expect("calls");
        assert_eq!(calls[0].path, "/v1/responses");
        assert_eq!(calls[0].body["model"], "openai/gpt-6-luna");
        assert!(calls[0].body.get("temperature").is_none());
        assert_per_run_auth(&calls[0], PER_RUN_KEY);
        server.abort();
    }

    #[tokio::test]
    async fn opus_rebind_omits_temperature() {
        let (loopback, server) = start_loopback().await;
        let endpoint = format!("http://{}/v1", loopback.host);
        let _destination = DestinationGuard::set(&endpoint);
        let (_directory, path) = key_file();
        let (model, _) = openai_model(&endpoint, "auth/claude-opus-4-8", &path, Some(0.4), true);
        let graph = Arc::new(specialist_graph(model, None, vec![]));
        graph
            .invoke(json!({
                "messages": [{"role": "user", "content": "hello"}],
                "proxy_api_key": PER_RUN_KEY
            }))
            .await
            .expect("opus");
        let calls = loopback.calls.lock().expect("calls");
        assert!(calls[0].body.get("temperature").is_none());
        assert_eq!(calls[0].body["model"], "auth/claude-opus-4-8");
        assert_per_run_auth(&calls[0], PER_RUN_KEY);
        server.abort();
    }

    #[tokio::test]
    async fn gpt55_rebind_keeps_temperature() {
        let (loopback, server) = start_loopback().await;
        let endpoint = format!("http://{}/v1", loopback.host);
        let _destination = DestinationGuard::set(&endpoint);
        let (_directory, path) = key_file();
        let (model, _) = openai_model(&endpoint, "openai/gpt-5.5", &path, Some(0.4), true);
        let graph = Arc::new(specialist_graph(model, None, vec![]));
        graph
            .invoke(json!({
                "messages": [{"role": "user", "content": "hello"}],
                "proxy_api_key": PER_RUN_KEY
            }))
            .await
            .expect("gpt-5.5");
        let calls = loopback.calls.lock().expect("calls");
        assert_eq!(calls[0].body["temperature"], 0.4);
        assert_per_run_auth(&calls[0], PER_RUN_KEY);
        server.abort();
    }

    #[tokio::test]
    async fn fallback_sends_the_fallback_model_and_per_run_key() {
        let (loopback, server) = start_loopback().await;
        let endpoint = format!("http://{}/v1", loopback.host);
        let _destination = DestinationGuard::set(&endpoint);
        let (_directory, path) = key_file();
        let (model, template) = openai_model(&endpoint, "openai/gpt-5.5", &path, Some(0.4), true);
        loopback
            .fail_models
            .lock()
            .expect("fail models")
            .push("openai/gpt-5.5".into());
        let graph = Arc::new(specialist_graph(
            model,
            Some(template),
            vec!["anthropic/claude-sonnet-4-6".into()],
        ));
        graph
            .invoke(json!({
                "messages": [{"role": "user", "content": "hello"}],
                "proxy_api_key": PER_RUN_KEY,
                "run_controls": {"fallback_models": ["anthropic/claude-sonnet-4-6"]}
            }))
            .await
            .expect("fallback");
        let calls = loopback.calls.lock().expect("calls");
        assert!(calls.len() >= 2, "{}", calls.len());
        let last = calls.last().expect("fallback call");
        assert_eq!(last.body["model"], "anthropic/claude-sonnet-4-6");
        assert_eq!(last.host, loopback.host);
        assert_per_run_auth(last, PER_RUN_KEY);
        for call in calls.iter() {
            assert_eq!(call.host, loopback.host);
            assert_per_run_auth(call, PER_RUN_KEY);
        }
        server.abort();
    }

    #[tokio::test]
    async fn binding_failure_refuses_without_using_the_construction_key() {
        let (loopback, server) = start_loopback().await;
        let endpoint = format!("http://{}/v1", loopback.host);
        let (_directory, path) = key_file();
        {
            let _destination = DestinationGuard::set(&endpoint);
            let graph = Arc::new(specialist_graph(
                Arc::new(GenericFakeChatModel::new([json!("should not run")])),
                None,
                vec![],
            ));
            let error = graph
                .invoke(json!({
                    "messages": [{"role": "user", "content": "hello"}],
                    "proxy_api_key": PER_RUN_KEY
                }))
                .await
                .expect_err("fake model");
            assert_eq!(error.to_string(), format!("RuntimeError: {BIND_REFUSED}"));
            assert!(!error.to_string().contains(PER_RUN_KEY));
            assert!(!error.to_string().contains(CONSTRUCTION_KEY));
        }
        {
            let _destination = DestinationGuard::unset();
            let (model, _) = openai_model(&endpoint, "openai/gpt-5.5", &path, Some(0.4), true);
            let graph = Arc::new(specialist_graph(model, None, vec![]));
            let error = graph
                .invoke(json!({
                    "messages": [{"role": "user", "content": "hello"}],
                    "proxy_api_key": PER_RUN_KEY
                }))
                .await
                .expect_err("missing destination");
            assert_eq!(error.to_string(), format!("RuntimeError: {BIND_REFUSED}"));
            assert!(!error.to_string().contains(PER_RUN_KEY));
            assert!(!error.to_string().contains(CONSTRUCTION_KEY));
        }
        assert!(loopback.calls.lock().expect("calls").is_empty());
        server.abort();
    }

    #[tokio::test]
    async fn refusal_and_event_log_omit_both_keys() {
        let event_root = PathBuf::from("/workspace");
        let captured = event_root.join(format!("proxy-key-events-{}", std::process::id()));
        let workspace_ready = event_root.is_dir() && std::fs::create_dir_all(&captured).is_ok();
        let (loopback, server) = start_loopback().await;
        let endpoint = format!("http://{}/v1", loopback.host);
        let _destination = DestinationGuard::unset();
        let (_directory, path) = key_file();
        let (model, _) = openai_model(&endpoint, "openai/gpt-5.5", &path, Some(0.4), true);
        let graph = Arc::new(
            build_agent(AgentBuild {
                model,
                role: "recon".into(),
                system_prompt: "Test specialist".into(),
                backend: Arc::new(StateBackend),
                subagents: vec![],
                tools: vec![],
                model_info: ModelInfo::default(),
                step_budget: None,
                budget: None,
                sandbox_notification: None,
                model_override: None,
                run_controls: None,
            })
            .expect("recon"),
        );
        let mut input = json!({
            "messages": [{"role": "user", "content": "hello"}],
            "proxy_api_key": PER_RUN_KEY
        });
        if workspace_ready {
            input["workspace_path"] = json!(captured.to_str().expect("workspace path"));
        }
        let error = graph.invoke(input).await.expect_err("binding refused");
        let text = error.to_string();
        assert_eq!(text, format!("RuntimeError: {BIND_REFUSED}"));
        assert!(!text.contains(PER_RUN_KEY));
        assert!(!text.contains(CONSTRUCTION_KEY));
        assert!(
            loopback.calls.lock().expect("calls").is_empty(),
            "binding refusal must not dispatch"
        );
        if workspace_ready {
            let log = std::fs::read_to_string(captured.join("events.jsonl")).expect("event log");
            assert!(log.contains("llm.call"), "{log}");
            assert!(!log.contains(PER_RUN_KEY), "{log}");
            assert!(!log.contains(CONSTRUCTION_KEY), "{log}");
            let _ = std::fs::remove_dir_all(&captured);
        }
        server.abort();
    }
}
