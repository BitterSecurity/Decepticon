use std::{
    fs,
    net::TcpListener,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{Json, Router, extract::State, http::StatusCode, response::IntoResponse, routing::post};
use serde_json::{Value, json};

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[derive(Clone)]
struct Mock {
    streams: Arc<Mutex<Vec<bool>>>,
}

async fn refuse(State(mock): State<Mock>, Json(body): Json<Value>) -> impl IntoResponse {
    let streamed = body.get("stream") == Some(&Value::Bool(true));
    mock.streams.lock().expect("stream flags").push(streamed);
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("test-only-model");
    if streamed {
        let payload = format!(
            "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
            json!({
                "id": "chatcmpl-refusal",
                "object": "chat.completion.chunk",
                "created": 0,
                "model": model,
                "choices": [{
                    "index": 0,
                    "delta": {"role": "assistant", "content": ""},
                    "finish_reason": null
                }]
            }),
            json!({
                "id": "chatcmpl-refusal",
                "object": "chat.completion.chunk",
                "created": 0,
                "model": model,
                "choices": [{"index": 0, "delta": {}, "finish_reason": "content_filter"}]
            })
        );
        return (
            StatusCode::OK,
            [("content-type", "text/event-stream")],
            payload,
        )
            .into_response();
    }
    Json(json!({
        "id": "chatcmpl-refusal",
        "object": "chat.completion",
        "created": 0,
        "model": model,
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": ""},
            "finish_reason": "content_filter"
        }],
        "usage": {"prompt_tokens": 1, "completion_tokens": 0, "total_tokens": 1}
    }))
    .into_response()
}

fn strip_runtime_env(command: &mut Command) {
    for (name, _) in std::env::vars_os() {
        let Some(name_text) = name.to_str() else {
            continue;
        };
        if name_text.starts_with("DECEPTICON_")
            || name_text.starts_with("QUANTUM_AGENT_")
            || matches!(name_text, "DATABASE_URI" | "POSTGRES_URI" | "PORT")
        {
            command.env_remove(name);
        }
    }
}

fn last_ai(state: &Value) -> &Value {
    let messages = state
        .get("messages")
        .and_then(Value::as_array)
        .unwrap_or_else(|| panic!("run state has no messages: {state}"));
    messages
        .iter()
        .rev()
        .find(|message| message.get("type").and_then(Value::as_str) == Some("ai"))
        .unwrap_or_else(|| panic!("run state has no assistant turn: {messages:?}"))
}

fn sse_events(body: &str) -> Vec<(String, Value)> {
    let mut events = Vec::new();
    let mut event = String::new();
    let mut data = String::new();
    let flush = |event: &mut String, data: &mut String, events: &mut Vec<(String, Value)>| {
        if event.is_empty() && data.is_empty() {
            return;
        }
        let parsed = serde_json::from_str(data).unwrap_or_else(|_| Value::String(data.clone()));
        events.push((std::mem::take(event), parsed));
        data.clear();
    };
    for line in body.lines() {
        if line.is_empty() {
            flush(&mut event, &mut data, &mut events);
            continue;
        }
        if let Some(rest) = line.strip_prefix("event:") {
            event = rest.trim().to_owned();
        } else if let Some(rest) = line.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(rest.trim_start());
        }
    }
    flush(&mut event, &mut data, &mut events);
    events
}

fn assert_empty_content_filter(message: &Value, body: &str) {
    assert_eq!(message["content"], "", "{body}");
    assert_eq!(
        message["response_metadata"]["finish_reason"], "content_filter",
        "{body}"
    );
    assert!(!body.contains("ContentFilterFinishReasonError"), "{body}");
}

#[tokio::test(flavor = "multi_thread")]
async fn ordinary_invoke_and_stream_keep_content_filter_refusal() {
    served_content_filter_refusal(None).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires an isolated healthy OpenShell gateway"]
async fn admitted_generic_server_without_roe_keeps_model_flow() {
    let endpoint = std::env::var("DECEPTICON_OPENSHELL_ENDPOINT").expect("OpenShell endpoint");
    served_content_filter_refusal(Some(&endpoint)).await;
}

async fn served_content_filter_refusal(openshell_endpoint: Option<&str>) {
    let streams = Arc::new(Mutex::new(Vec::new()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("mock listener");
    let mock_addr = listener.local_addr().expect("mock address");
    let app = Router::new()
        .route("/v1/chat/completions", post(refuse))
        .with_state(Mock {
            streams: streams.clone(),
        });
    let mock_server = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("mock serve");
    });

    let temp = tempfile::tempdir().expect("temp home");
    let key_file = temp.path().join("model-key");
    let stderr_file = temp.path().join("server-stderr");
    fs::write(&key_file, "test-only-key\n").expect("model key");

    let api_listener = TcpListener::bind("127.0.0.1:0").expect("api listener");
    let port = api_listener.local_addr().expect("api address").port();
    drop(api_listener);

    let mut command = Command::new(env!("CARGO_BIN_EXE_server"));
    command.args(["--host", "127.0.0.1", "--port", &port.to_string()]);
    strip_runtime_env(&mut command);
    if let Some(endpoint) = openshell_endpoint {
        command.env("DECEPTICON_OPENSHELL_ENDPOINT", endpoint);
    }
    let child = command
        .env(
            "DECEPTICON_QUANTUM_MODEL_BASE_URL",
            format!("http://{mock_addr}/v1"),
        )
        .env("DECEPTICON_QUANTUM_MODEL_KEY_FILE", &key_file)
        .env("DECEPTICON_QUANTUM_PLANNING_ROOT", temp.path())
        .env("DECEPTICON_FORCED_MODEL", "test-only-model")
        .env("DECEPTICON_PLUGINS", "standard")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(
            fs::File::create(&stderr_file).expect("stderr file"),
        ))
        .spawn()
        .expect("start server");
    let mut server = Server(child);
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(60))
        .build()
        .expect("http client");
    let base = format!("http://127.0.0.1:{port}");
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(status) = server.0.try_wait().expect("server status") {
            panic!(
                "server exited before /ok with {status}: {}",
                fs::read_to_string(&stderr_file).unwrap_or_default()
            );
        }
        if let Ok(response) = client.get(format!("{base}/ok")).send().await
            && response.status() == reqwest::StatusCode::OK
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "server did not serve /ok: {}",
            fs::read_to_string(&stderr_file).unwrap_or_default()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let wait = client
        .post(format!("{base}/runs/wait"))
        .json(&json!({
            "assistant_id": "decepticon",
            "input": {"messages": [{"role": "user", "content": "hello"}]}
        }))
        .send()
        .await
        .expect("wait request");
    let wait_status = wait.status();
    let wait_text = wait.text().await.expect("wait body");
    assert_eq!(
        wait_status,
        reqwest::StatusCode::OK,
        "POST /runs/wait: {wait_text}"
    );
    let wait_json: Value = serde_json::from_str(&wait_text).expect("wait json");
    assert_empty_content_filter(last_ai(&wait_json), &wait_text);
    let after_wait = streams.lock().expect("stream flags").clone();
    assert!(
        !after_wait.is_empty() && after_wait.iter().all(|streamed| !streamed),
        "POST /runs/wait mock stream flags: {after_wait:?}"
    );

    let stream = client
        .post(format!("{base}/runs/stream"))
        .json(&json!({
            "assistant_id": "decepticon",
            "input": {"messages": [{"role": "user", "content": "hello"}]},
            "stream_mode": ["values", "messages"]
        }))
        .send()
        .await
        .expect("stream request");
    let stream_status = stream.status();
    let stream_text = stream.text().await.expect("stream body");
    assert_eq!(
        stream_status,
        reqwest::StatusCode::OK,
        "POST /runs/stream: {stream_text}"
    );
    let events = sse_events(&stream_text);
    assert!(
        events.iter().all(|(event, _)| event != "error"),
        "POST /runs/stream error event: {stream_text}"
    );
    assert!(
        events.iter().any(|(event, _)| event == "messages"),
        "POST /runs/stream missing messages events: {stream_text}"
    );
    let last_values = events
        .iter()
        .rev()
        .find(|(event, _)| event == "values")
        .map(|(_, data)| data)
        .unwrap_or_else(|| panic!("POST /runs/stream missing values: {stream_text}"));
    assert_empty_content_filter(last_ai(last_values), &stream_text);
    let flags = streams.lock().expect("stream flags").clone();
    assert!(
        flags[after_wait.len()..].iter().any(|streamed| *streamed),
        "POST /runs/stream mock stream flags: {flags:?}"
    );

    mock_server.abort();
}
