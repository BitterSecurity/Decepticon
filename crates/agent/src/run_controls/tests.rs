use super::*;
use std::sync::Mutex;

use quantum_agent_harness::prelude::*;
use quantum_agent_harness::quantum_agent::checkpoint::value::BoxFut;
use quantum_agent_harness::quantum_agent_llm::chat_model::ModelRequest;
use serde::Deserialize;

use crate::agent::{AgentBuild, build_agent};

type Calls = Arc<Mutex<Vec<(String, Option<Value>)>>>;

#[derive(Deserialize)]
struct Case {
    current: Value,
    update: Value,
    ok: bool,
    result: Option<Value>,
}

#[test]
fn python_merge_contract() {
    let cases: Vec<Case> =
        serde_json::from_str(include_str!("../../fixtures/run_controls_cases.json"))
            .expect("Python fixtures");
    for case in cases {
        let actual = merge(&case.current, &case.update);
        assert_eq!(actual.is_ok(), case.ok, "case update: {}", case.update);
        if let Some(expected) = case.result {
            assert_eq!(actual.expect("valid case"), expected);
        }
    }
}

struct ScriptedModel {
    name: String,
    error: Option<&'static str>,
    seen: Calls,
}

impl ChatModel for ScriptedModel {
    fn invoke(&self, request: ModelRequest) -> BoxFut<Result<Value, Fail>> {
        let name = self.name.clone();
        let error = self.error;
        let seen = self.seen.clone();
        Box::pin(async move {
            seen.lock()
                .expect("calls")
                .push((name, request.bind_kwargs.get("reasoning_effort").cloned()));
            if let Some(kind) = error {
                Err(Fail::Py(kind, "model call failed".into()))
            } else {
                Ok(quantum_agent_harness::quantum_agent_llm::messages::ai(
                    "done",
                    None,
                    &[],
                ))
            }
        })
    }
}

fn graph(error: &'static str, seen: Calls) -> Graph {
    let fallback_seen = seen.clone();
    let factory: ModelFactory = Arc::new(move |id| {
        Ok((
            Arc::new(ScriptedModel {
                name: id.into(),
                error: None,
                seen: fallback_seen.clone(),
            }),
            ModelInfo {
                name: Some(id.into()),
                ..Default::default()
            },
        ))
    });
    graph_with_factory(error, seen, factory, Vec::new())
}

fn graph_with_factory(
    error: &'static str,
    seen: Calls,
    factory: ModelFactory,
    defaults: Vec<String>,
) -> Graph {
    let mut middleware = RunControlsMiddleware::with_factory("decepticon".into(), factory);
    middleware.default_fallbacks = defaults;
    build_agent(AgentBuild {
        model: Arc::new(ScriptedModel {
            name: "primary".into(),
            error: Some(error),
            seen,
        }),
        role: "decepticon".into(),
        system_prompt: "Test coordinator".into(),
        backend: Arc::new(StateBackend),
        subagents: vec![],
        tools: vec![],
        model_info: ModelInfo {
            name: Some("primary".into()),
            profile: Some(serde_json::from_value(json!({"max_input_tokens": 200_000})).unwrap()),
            ..Default::default()
        },
        step_budget: None,
        budget: None,
        sandbox_notification: None,
        model_override: None,
        run_controls: Some(Arc::new(middleware)),
    })
    .expect("graph")
}

#[tokio::test]
async fn provider_failure_uses_session_fallback_and_effort() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let graph = Arc::new(graph("OpenAIConnectionError", seen.clone()));
    graph
        .invoke(json!({
            "messages": [{"role": "user", "content": "continue"}],
            "run_controls": {"fallback_models": ["backup/model"], "effort": "high"}
        }))
        .await
        .expect("fallback response");
    assert_eq!(
        *seen.lock().expect("calls"),
        [
            ("primary".into(), Some(json!("high"))),
            ("backup/model".into(), Some(json!("high"))),
        ]
    );
}

#[tokio::test]
async fn runtime_status_precedes_each_model_attempt_and_preserves_fallback_count() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let graph = Arc::new(graph("OpenAIConnectionError", seen));
    let mut events = Vec::new();
    invoke(
        &graph,
        &Saver::memory(),
        "runtime-status",
        Input::Value(json!({
            "messages": [{"role": "user", "content": "continue"}],
            "run_controls": {
                "fallback_models": ["backup/model"],
                "effort": "high",
                "autocompact": 100_000
            }
        })),
        &RunOpts {
            stream: StreamCfg::new(&[StreamMode::Custom]),
            ..Default::default()
        },
        &mut |event| {
            if let Event::Custom(value) = event {
                events.push(value.clone());
            }
        },
    )
    .await
    .expect("fallback response");

    let relevant: Vec<_> = events
        .iter()
        .filter(|event| {
            matches!(
                event["type"].as_str(),
                Some("runtime_status" | "model_fallback_engaged")
            )
        })
        .collect();
    assert_eq!(
        relevant
            .iter()
            .map(|event| event["type"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["runtime_status", "runtime_status", "model_fallback_engaged"]
    );
    assert_eq!(relevant[0]["agent"], "decepticon");
    assert_eq!(relevant[0]["model"], "primary");
    assert_eq!(relevant[0]["effort"], "high");
    assert_eq!(relevant[0]["autocompact"], 100_000);
    assert_eq!(relevant[0]["context_window"], 200_000);
    assert!(
        relevant[0]["context_tokens"]
            .as_i64()
            .is_some_and(|count| count > 0)
    );
    assert_eq!(relevant[1]["model"], "backup/model");
    assert_eq!(relevant[1]["context_window"], Value::Null);
    assert_eq!(relevant[2]["attempt"], 1);
}

#[tokio::test]
async fn request_guard_timeout_uses_session_fallback() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let graph = Arc::new(graph("LLMTimeoutError", seen.clone()));
    graph
        .invoke(json!({
            "messages": [{"role": "user", "content": "continue"}],
            "run_controls": {"fallback_models": ["backup/model"]}
        }))
        .await
        .expect("fallback response");
    assert_eq!(
        *seen.lock().expect("calls"),
        [("primary".into(), None), ("backup/model".into(), None)]
    );
}

#[tokio::test]
async fn policy_failure_propagates_without_retry() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let graph = Arc::new(graph("HostPolicyError", seen.clone()));
    let result = graph
        .invoke(json!({
            "messages": [{"role": "user", "content": "continue"}],
            "run_controls": {"fallback_models": ["backup/model"]}
        }))
        .await;
    assert!(result.is_err());
    assert_eq!(*seen.lock().expect("calls"), [("primary".into(), None)]);
}

#[tokio::test]
async fn context_controls_override_only_supplied_state_settings() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let graph = Arc::new(graph("OpenAITimeoutError", seen.clone()));
    invoke(
        &graph,
        &Saver::memory(),
        "context-controls",
        Input::Value(json!({
            "messages": [{"role": "user", "content": "continue"}],
            "run_controls": {"fallback_models": ["state/model"], "effort": "low"}
        })),
        &RunOpts {
            context: Some(json!({"run_controls": {"fallback_models": ["context/model"]}})),
            ..Default::default()
        },
        &mut |_| {},
    )
    .await
    .expect("context fallback response");
    assert_eq!(
        *seen.lock().expect("calls"),
        [
            ("primary".into(), Some(json!("low"))),
            ("context/model".into(), Some(json!("low"))),
        ]
    );
}

#[tokio::test]
async fn failed_fallback_binding_advances_to_next_candidate() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let fallback_seen = seen.clone();
    let factory: ModelFactory = Arc::new(move |id| {
        if id == "unavailable" {
            return Err(Fail::Py("OpenAIError", "model binding unavailable".into()));
        }
        Ok((
            Arc::new(ScriptedModel {
                name: id.into(),
                error: None,
                seen: fallback_seen.clone(),
            }),
            ModelInfo {
                name: Some(id.into()),
                ..Default::default()
            },
        ))
    });
    let graph = Arc::new(graph_with_factory(
        "OpenAITimeoutError",
        seen.clone(),
        factory,
        Vec::new(),
    ));
    graph
        .invoke(json!({
            "messages": [{"role": "user", "content": "continue"}],
            "run_controls": {"fallback_models": ["unavailable", "working"]}
        }))
        .await
        .expect("second fallback response");
    assert_eq!(
        *seen.lock().expect("calls"),
        [("primary".into(), None), ("working".into(), None)]
    );
}

#[tokio::test]
async fn default_chain_is_used_only_without_an_explicit_model() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let fallback_seen = seen.clone();
    let factory: ModelFactory = Arc::new(move |id| {
        Ok((
            Arc::new(ScriptedModel {
                name: id.into(),
                error: None,
                seen: fallback_seen.clone(),
            }),
            ModelInfo {
                name: Some(id.into()),
                ..Default::default()
            },
        ))
    });
    let graph = Arc::new(graph_with_factory(
        "OpenAITimeoutError",
        seen.clone(),
        factory,
        vec!["profile/backup".into()],
    ));
    graph
        .invoke(json!({"messages": [{"role": "user", "content": "continue"}]}))
        .await
        .expect("profile fallback response");
    assert_eq!(
        *seen.lock().expect("calls"),
        [("primary".into(), None), ("profile/backup".into(), None)]
    );
    seen.lock().expect("calls").clear();
    let result = invoke(
        &graph,
        &Saver::memory(),
        "explicit-model",
        Input::Value(json!({
            "messages": [{"role": "user", "content": "continue"}]
        })),
        &RunOpts {
            context: Some(json!({"model_override": "explicit/selected"})),
            ..Default::default()
        },
        &mut |_| {},
    )
    .await;
    assert!(result.is_err());
    assert_eq!(*seen.lock().expect("calls"), [("primary".into(), None)]);
}
