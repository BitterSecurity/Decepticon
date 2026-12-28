//! Replays what Python's `LLMFactory` sent and answered for the same input.

use std::sync::Arc;

use quantum_agent_harness::prelude::{ChatModel, Fail, OpenAiConfig};
use quantum_agent_harness::quantum_agent_llm::chat_model::{
    ModelRequest, StructuredOptions, ToolSpec,
};
use quantum_agent_harness::quantum_agent_llm::openai::Streaming;
use serde_json::{Value, json};

use super::errors::{ProviderError, redact_secrets, redact_url_credentials};
use super::loopback::Loopback;
use super::*;
use crate::model_override::instantiate_openai_with_env;
use crate::recorded::read_fixture;

const REQUESTS: &str = include_str!("../../fixtures/parity-units/llm_requests.json");
const RULES: &str = include_str!("../../fixtures/parity-units/llm_rules.json");
const KEY: &str = "local-parity-key";

/// Runs `check` on every case of a group and reports all differences at once.
fn each_rule(group: &str, check: impl Fn(&Value) -> Value) {
    let rules = read_fixture(RULES);
    let cases = rules[group].as_array().unwrap();
    assert!(cases.len() > 4);
    let wrong: Vec<_> = cases
        .iter()
        .filter_map(|case| {
            let actual = check(case);
            (actual != case["expected"]).then(|| format!("{case}\n  gave {actual}"))
        })
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

fn text<'a>(case: &'a Value, name: &str) -> &'a str {
    case[name].as_str().unwrap()
}

fn outcome(result: Result<Value, Fail>) -> Value {
    match result {
        Ok(value) => json!({"value": value}),
        Err(Fail::Py(kind, message)) => json!({"error": kind, "message": message}),
        Err(error) => panic!("{error:?}"),
    }
}

fn tool() -> ToolSpec {
    ToolSpec {
        name: "scan".into(),
        description: "Scan a host".into(),
        parameters: json!({
            "type": "object",
            "properties": {"host": {"type": "string"}},
            "required": ["host"],
        }),
    }
}

/// A model as the runtime makes it. The key file is gone before the first call.
fn model(server: &Loopback, name: &str, temperature: f64, env: &Value) -> Arc<dyn ChatModel> {
    let dir = tempfile::tempdir().unwrap();
    let key = dir.path().join("key");
    std::fs::write(&key, KEY).unwrap();
    let base = format!("http://127.0.0.1:{}", server.port);
    let mut template = OpenAiConfig::new(&base, "openai/template").api_key_file(&key);
    template.temperature = Some(temperature);
    template.max_retries = 0;
    // Python's clients stream unless told not to.
    template.streaming = Streaming::Always;
    let env = |name: &str| env[name].as_str().map(str::to_owned);
    let (model, _) = instantiate_openai_with_env(&template, name, &env).unwrap();
    crate::llm_timeout::share_openai_model(model)
}

fn answer(message: &Value) -> Value {
    let calls: Vec<_> = message["tool_calls"]
        .as_array()
        .into_iter()
        .flatten()
        .collect();
    let calls: Vec<_> = calls
        .iter()
        .map(|call| json!([call["name"], call["args"], call["id"]]))
        .collect();
    let mut kept = json!({});
    for name in ["reasoning_content", "thinking_blocks"] {
        if let Some(value) = message["additional_kwargs"].get(name) {
            kept[name] = value.clone();
        }
    }
    json!({
        "content": message["content"],
        "tool_calls": calls,
        "kept": kept,
        "usage": message["usage_metadata"]["total_tokens"],
    })
}

async fn send(case: &Value) -> Value {
    let server = Loopback::start(&case["replies"]).await;
    let temperature = case["temperature"].as_f64().unwrap_or(0.4);
    let model = model(&server, text(case, "model"), temperature, &case["env"]);
    let tools = if case["tools"] == true {
        vec![tool()]
    } else {
        vec![]
    };
    let messages = case["messages"].as_array().unwrap().clone();
    let kwargs = case["kwargs"].as_object().cloned().unwrap_or_default();
    let request = ModelRequest::new(messages, tools).with_bind_kwargs(kwargs);
    let message = model.invoke(request).await.unwrap();
    json!({"requests": server.seen(), "answer": answer(&message)})
}

#[tokio::test]
async fn requests_and_answers_match_python() {
    let recorded = read_fixture(REQUESTS);
    let cases = recorded["requests"].as_array().unwrap();
    assert!(cases.len() > 30);
    let mut wrong = Vec::new();
    for case in cases {
        let actual = send(case).await;
        if actual != case["expected"] {
            let expected = &case["expected"];
            wrong.push(format!("{}: {actual}\n  not {expected}", case["name"]));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn families_match_python() {
    each_rule("families", |case| {
        let name = text(case, "model");
        let class = match Family::of(name) {
            Family::Plain => "_ProxiedChatOpenAI",
            Family::DeepSeekThinking => "_DeepSeekThinkingChatOpenAI",
            Family::ClaudeAdaptive => "_ClaudeThinkingChatOpenAI",
            Family::NvidiaNim => "_NvidiaNIMChatOpenAI",
        };
        json!({
            "drops_temperature": drops_temperature(name),
            "responses_api": uses_responses_api(name),
            "disabled": disabled_params(name),
            "buffers_tools": buffers_tool_calls(name),
            "class": class,
        })
    });
}

#[test]
fn settings_match_python() {
    each_rule("settings", |case| {
        let raw = Some(text(case, "raw"));
        outcome(match text(case, "name") {
            settings::DISABLE_STREAMING_ENV => settings::disable_streaming(raw).map(Value::from),
            _ => settings::extra_headers(raw).map(|headers| {
                let unset = headers.is_empty() && !text(case, "raw").contains('{');
                let headers = headers
                    .into_iter()
                    .map(|(name, value)| (name, value.into()));
                if unset {
                    Value::Null
                } else {
                    Value::Object(headers.collect())
                }
            }),
        })
    });
}

#[test]
fn model_ids_are_checked_as_in_python() {
    each_rule("callable", |case| {
        let checked = crate::model_preflight::require_callable_model(text(case, "model"));
        outcome(checked.map(|()| Value::Null))
    });
}

#[test]
fn redaction_matches_python() {
    each_rule("secrets", |case| redact_secrets(text(case, "text")).into());
    each_rule("urls", |case| {
        outcome(redact_url_credentials(text(case, "url")).map(Value::from))
    });
}

#[test]
fn error_advice_matches_python() {
    each_rule("errors", |case| {
        let status = case["status"].as_u64();
        let error = ProviderError {
            class: text(case, "class"),
            message: text(case, "message"),
            status: status.map(|status| u16::try_from(status).unwrap()),
        };
        json!({
            "class": if error.is_fatal() { "fatal" } else { "retryable" },
            "advice": error.advice(text(case, "model")),
        })
    });
}

#[test]
fn served_model_lines_match_python() {
    each_rule("served", |case| {
        let message = json!({"response_metadata": case["metadata"]});
        let line = client::attribution(text(case, "requested"), &message);
        Value::from(line.into_iter().collect::<Vec<_>>())
    });
}

#[test]
fn served_model_cannot_add_log_lines() {
    let message = json!({"response_metadata": {"model_name": "a\nfake\u{1b}[31m"}});
    let line = client::attribution("b", &message).unwrap();
    assert_eq!(line, "llm.attribution requested=b served=afake[31m");
}

#[test]
fn extra_headers_cannot_replace_the_credential() {
    for name in [
        "X-LiteLLM-API-Key",
        "authorization",
        "HOST",
        "Content-Length",
    ] {
        let raw = json!({name: "other-secret"}).to_string();
        let error = settings::extra_headers(Some(&raw)).unwrap_err().to_string();
        assert!(
            error.contains(&format!("cannot override {name}")),
            "{error}"
        );
        assert!(!error.contains("other-secret"), "{error}");
    }
}

fn hello() -> Vec<Value> {
    vec![json!({"type": "human", "content": "hello"})]
}

/// The error for a refused request, with its kind.
async fn refused(name: &str, status: u16, body: Value) -> (&'static str, String) {
    let replies = json!([{"status": status, "json": body}]);
    let server = Loopback::start(&replies).await;
    let model = model(&server, name, 0.4, &json!({}));
    let request = ModelRequest::new(hello(), vec![]);
    let Err(Fail::Py(kind, message)) = model.invoke(request).await else {
        panic!("the request must fail");
    };
    (kind, message)
}

/// Both senders: the crate's client and the one for families with own fields.
#[tokio::test]
async fn refused_requests_keep_their_kind_and_hide_secrets() {
    for name in ["openai/gpt-5.5", "deepseek/deepseek-v4-pro"] {
        let echoed = format!("bad key, sent Authorization: Bearer {KEY}");
        let body = json!({"error": {"message": echoed}});
        let (kind, message) = refused(name, 401, body).await;
        assert_eq!(kind, "OpenAIAuthenticationError", "{name}");
        let advice = format!(
            "non-retryable provider error: Model '{name}' rejected your credentials (401)."
        );
        assert!(message.starts_with(&advice), "{message}");
        assert!(!message.contains(KEY), "{message}");

        for (status, detail, expected) in [
            (400, "context_length_exceeded", "OpenAIContextOverflowError"),
            (400, "bad", "OpenAIInvalidRequestError"),
            (403, "no", "OpenAIPermissionDeniedError"),
            (404, "no", "OpenAIModelNotFoundError"),
            (409, "no", "ConflictError"),
            (422, "no", "UnprocessableEntityError"),
            (429, "no", "OpenAIRateLimitError"),
            (500, "no", "OpenAIAPIError"),
            (
                413,
                "exceeds the context window",
                "OpenAIAPIContextOverflowError",
            ),
        ] {
            let (kind, _) = refused(name, status, json!({"error": {"message": detail}})).await;
            assert_eq!(kind, expected, "{name} {status}");
        }
    }
}

#[tokio::test]
async fn malformed_provider_json_does_not_echo_response_bytes() {
    let marker = "private-user-text-short";
    let server = Loopback::start(&json!([{"text": format!("not-json {marker}")}])).await;
    let model = model(
        &server,
        "deepseek/deepseek-v4-pro",
        0.4,
        &json!({"DECEPTICON_LLM_DISABLE_STREAMING": "true"}),
    );
    let error = model
        .invoke(ModelRequest::new(hello(), vec![]))
        .await
        .unwrap_err();
    let Fail::Py(kind, message) = error else {
        panic!("expected a provider validation error");
    };
    assert_eq!(kind, "APIResponseValidationError");
    assert!(message.contains("invalid JSON response"), "{message}");
    assert!(!message.contains(marker), "{message}");
}

#[tokio::test]
async fn failed_requests_are_sent_again_as_configured() {
    let done =
        json!({"choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"}}]});
    let retry = |status: u16, headers: Value| {
        json!([
            {"status": status, "json": {}, "headers": headers},
            {"json": done},
        ])
    };
    let soon = json!({"retry-after-ms": "1"});
    let cases = [
        (retry(500, soon.clone()), 2),
        (retry(429, soon.clone()), 2),
        (retry(400, soon), 1),
        (
            retry(
                400,
                json!({"x-should-retry": "true", "retry-after-ms": "1"}),
            ),
            2,
        ),
        (retry(500, json!({"x-should-retry": "false"})), 1),
        (retry(503, json!({"retry-after": "9999"})), 1),
    ];
    for (replies, expected) in cases {
        let server = Loopback::start(&replies).await;
        let base = format!("http://127.0.0.1:{}", server.port);
        let mut config = OpenAiConfig::new(&base, "deepseek/deepseek-v4-pro");
        config.max_retries = 1;
        let client = quantum_agent_harness::prelude::ChatOpenAi::new(config).unwrap();
        let model = ProviderModel::new(client, Ok(None));
        let result = model.invoke(ModelRequest::new(hello(), vec![])).await;
        assert_eq!(server.seen().len(), expected, "{replies}");
        assert_eq!(result.is_ok(), expected == 2, "{replies}");
    }
}

#[tokio::test]
async fn a_key_that_cannot_be_read_sends_nothing() {
    let server = Loopback::start(&json!([{"json": {}}])).await;
    let base = format!("http://127.0.0.1:{}", server.port);
    let config = OpenAiConfig::new(&base, "deepseek/deepseek-v4-pro");
    let client = quantum_agent_harness::prelude::ChatOpenAi::new(config).unwrap();
    let gone = read_key(
        &quantum_agent_harness::quantum_agent_llm::openai::ApiKey::File("/nonexistent/key".into()),
    );
    let model = ProviderModel::new(client, gone);
    let error = model.invoke(ModelRequest::new(hello(), vec![])).await;
    let error = error.unwrap_err().to_string();
    assert!(error.contains("cannot read the API key file"), "{error}");
    assert!(server.seen().is_empty());
}

#[tokio::test]
async fn structured_requests_carry_the_family_fields() {
    let content = json!({"port": 80}).to_string();
    let reply = json!([{"json": {"choices": [
        {"index": 0, "message": {"role": "assistant", "content": content}, "finish_reason": "stop"},
    ]}}]);
    let server = Loopback::start(&reply).await;
    let off = json!({"DECEPTICON_LLM_DISABLE_STREAMING": "1"});
    let model = model(&server, "deepseek/deepseek-v4-pro", 0.4, &off);
    let schema = json!({
        "title": "Port",
        "type": "object",
        "properties": {"port": {"type": "integer"}},
        "required": ["port"],
    });
    let request = ModelRequest::new(hello(), vec![]);
    let answer = model
        .invoke_structured_with(request, schema, StructuredOptions::default())
        .await
        .unwrap();
    assert_eq!(answer, json!({"port": 80}));
    let body = &server.seen()[0]["body"];
    assert_eq!(body["thinking"], json!({"type": "enabled"}));
    assert_eq!(body["reasoning_effort"], "high");
    assert!(body.get("temperature").is_none());
}
