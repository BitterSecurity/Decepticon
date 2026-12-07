use super::*;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use quantum_agent_harness::prelude::*;
use quantum_agent_harness::quantum_agent::checkpoint::value::BoxFut;
use quantum_agent_harness::quantum_agent_llm::chat_model::ModelRequest;
use serde_json::{Value, json};

use crate::{
    agent::{AgentBuild, build_agent},
    run_controls::RunControlsMiddleware,
};

struct CountingModel(Arc<AtomicUsize>);

fn long_history() -> Vec<serde_json::Value> {
    let mut messages = Vec::new();
    for index in 0..12 {
        messages.push(json!({
            "role": if index % 2 == 0 { "user" } else { "assistant" },
            "content": format!("{index}: {}", "history ".repeat(100)),
        }));
    }
    messages.push(json!({"role": "user", "content": "continue"}));
    messages
}

impl ChatModel for CountingModel {
    fn invoke(&self, _request: ModelRequest) -> BoxFut<Result<serde_json::Value, Fail>> {
        let calls = self.0.clone();
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(messages::ai("done", None, &[]))
        })
    }
}

struct ScriptedModel {
    calls: Arc<AtomicUsize>,
    fail_call: Option<usize>,
    error_kind: &'static str,
    expected_messages: Option<usize>,
}

struct BarrierModel(Arc<tokio::sync::Barrier>);

impl ChatModel for BarrierModel {
    fn invoke(&self, _request: ModelRequest) -> BoxFut<Result<Value, Fail>> {
        let barrier = self.0.clone();
        Box::pin(async move {
            barrier.wait().await;
            Ok(messages::ai("done", None, &[]))
        })
    }
}

impl ChatModel for ScriptedModel {
    fn invoke(&self, request: ModelRequest) -> BoxFut<Result<Value, Fail>> {
        if let Some(expected) = self.expected_messages {
            assert_eq!(request.messages.len(), expected, "original request changed");
        }
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        let fail = self.fail_call == Some(call);
        let kind = self.error_kind;
        Box::pin(async move {
            if fail {
                Err(Fail::Py(kind, "model failed".into()))
            } else {
                Ok(messages::ai("done", None, &[]))
            }
        })
    }
}

fn summary_graph(trigger: Size, model: Arc<dyn ChatModel>, fail_summary: bool) -> Arc<Graph> {
    summary_graph_with_log(trigger, model, fail_summary, None)
}

fn summary_graph_with_log(
    trigger: Size,
    model: Arc<dyn ChatModel>,
    fail_summary: bool,
    event_log: Option<EventLogMiddleware>,
) -> Arc<Graph> {
    let mut summarizer =
        SummarizationMiddleware::new(Arc::new(StateBackend), trigger, Size::Messages(1));
    if fail_summary {
        summarizer.summarizer = Some(Arc::new(|_| {
            Box::pin(async { Err(Fail::Py("TestSummaryError", "summary failed".into())) })
        }));
    }
    let with_log = event_log.is_some();
    let mut middleware = RunSummarizationMiddleware::new(summarizer);
    if let Some(log) = event_log {
        middleware = middleware.with_event_log(log);
    }
    let mut stack: Vec<Arc<dyn Middleware>> = Vec::new();
    if with_log {
        stack.push(Arc::new(crate::engagement::EngagementContextMiddleware));
    }
    stack.push(Arc::new(middleware));
    Arc::new(
        create_quantum_agent(
            model,
            AgentOpts {
                middleware: stack,
                ..Default::default()
            },
        )
        .expect("summary graph"),
    )
}

fn logged_compact_types(workspace: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(workspace.join("events.jsonl"))
        .unwrap()
        .lines()
        .map(|line| {
            let event: Value = serde_json::from_str(line).unwrap();
            assert_eq!(event["agent"], "recon");
            assert!(event["ts"].as_f64().unwrap() > 0.0);
            assert!(event["payload"]["detail"].as_str().is_some());
            event["type"].as_str().unwrap().to_owned()
        })
        .collect()
}

async fn custom_events(graph: &Arc<Graph>, input: Value) -> (bool, Vec<Value>) {
    let mut events = Vec::new();
    let result = invoke(
        graph,
        &Saver::memory(),
        "summary-observer",
        Input::Value(input),
        &RunOpts {
            stream: StreamCfg::new(&[StreamMode::Custom]),
            ..Default::default()
        },
        &mut |event| {
            if let Event::Custom(value) = event {
                events.push((*value).clone());
            }
        },
    )
    .await;
    (result.is_ok(), events)
}

fn compact_types(events: &[Value]) -> Vec<&str> {
    events
        .iter()
        .filter_map(|event| event["type"].as_str())
        .filter(|kind| kind.starts_with("compact.") || *kind == "summarization_skipped")
        .collect()
}

#[tokio::test]
async fn explicit_token_threshold_compacts_only_the_selected_run() {
    let calls = Arc::new(AtomicUsize::new(0));
    let graph = Arc::new(
        build_agent(AgentBuild {
            model: Arc::new(CountingModel(calls.clone())),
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
            run_controls: Some(Arc::new(RunControlsMiddleware::openai(
                "decepticon".into(),
                OpenAiConfig::new("http://127.0.0.1:1/v1", "unused"),
            ))),
        })
        .expect("graph"),
    );
    graph
        .invoke(json!({"messages": long_history()}))
        .await
        .expect("default turn");
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    graph
        .invoke(json!({"messages": long_history(), "run_controls": {"autocompact": 1024}}))
        .await
        .expect("compacted turn");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        3,
        "summary and response model calls"
    );
}

#[tokio::test]
async fn compaction_events_end_before_main_generation() {
    for (trigger, expected_calls) in [(Size::Messages(100), 1), (Size::Messages(2), 2)] {
        let calls = Arc::new(AtomicUsize::new(0));
        let graph = summary_graph(
            trigger,
            Arc::new(ScriptedModel {
                calls: calls.clone(),
                fail_call: None,
                error_kind: "TestModelError",
                expected_messages: None,
            }),
            false,
        );
        let (success, events) = custom_events(&graph, json!({"messages": long_history()})).await;
        assert!(success);
        assert_eq!(calls.load(Ordering::SeqCst), expected_calls);
        assert_eq!(compact_types(&events), ["compact.start", "compact.end"]);
    }
}

#[tokio::test]
async fn only_summary_failure_retries_the_original_request() {
    let calls = Arc::new(AtomicUsize::new(0));
    let summary = summary_graph(
        Size::Messages(2),
        Arc::new(ScriptedModel {
            calls: calls.clone(),
            fail_call: None,
            error_kind: "OpenAITimeoutError",
            expected_messages: Some(long_history().len()),
        }),
        true,
    );
    let (success, events) = custom_events(&summary, json!({"messages": long_history()})).await;
    assert!(success);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        compact_types(&events),
        ["compact.start", "summarization_skipped"]
    );

    for kind in [
        "OpenAIConnectionError",
        "OpenAIAuthenticationError",
        "HostPolicyError",
    ] {
        let calls = Arc::new(AtomicUsize::new(0));
        let main = summary_graph(
            Size::Messages(100),
            Arc::new(ScriptedModel {
                calls: calls.clone(),
                fail_call: Some(0),
                error_kind: kind,
                expected_messages: Some(long_history().len()),
            }),
            false,
        );
        let (success, events) = custom_events(&main, json!({"messages": long_history()})).await;
        assert!(!success, "{kind} must propagate");
        assert_eq!(calls.load(Ordering::SeqCst), 1, "{kind} was retried");
        assert_eq!(compact_types(&events), ["compact.start", "compact.end"]);
    }
}

#[tokio::test]
async fn concurrent_runs_keep_separate_compaction_streams() {
    let graph = summary_graph(
        Size::Messages(100),
        Arc::new(BarrierModel(Arc::new(tokio::sync::Barrier::new(2)))),
        false,
    );
    let first = json!({"messages": [{"role": "user", "content": "first"}]});
    let second = json!({"messages": [{"role": "user", "content": "second"}]});
    let ((first_ok, first_events), (second_ok, second_events)) =
        tokio::join!(custom_events(&graph, first), custom_events(&graph, second));
    assert!(first_ok && second_ok);
    for events in [&first_events, &second_events] {
        assert_eq!(compact_types(events), ["compact.start", "compact.end"]);
    }
}

#[tokio::test]
async fn compaction_stream_and_workspace_log_agree() {
    let root = tempfile::tempdir().unwrap();
    let success_workspace = root.path().join("success");
    let skipped_workspace = root.path().join("skipped");
    std::fs::create_dir(&success_workspace).unwrap();
    std::fs::create_dir(&skipped_workspace).unwrap();

    for (workspace, fail_summary, expected_stream, expected_log) in [
        (
            &success_workspace,
            false,
            vec!["compact.start", "compact.end"],
            vec!["compact.start", "compact.end"],
        ),
        (
            &skipped_workspace,
            true,
            vec!["compact.start", "summarization_skipped"],
            vec!["compact.start", "compact.summarization_skipped"],
        ),
    ] {
        let graph = summary_graph_with_log(
            Size::Messages(2),
            Arc::new(CountingModel(Arc::new(AtomicUsize::new(0)))),
            fail_summary,
            Some(EventLogMiddleware::for_root(
                "recon".into(),
                root.path().into(),
            )),
        );
        let (success, events) = custom_events(
            &graph,
            json!({"messages": long_history(), "workspace_path": workspace}),
        )
        .await;
        assert!(success);
        assert_eq!(compact_types(&events), expected_stream);
        assert_eq!(logged_compact_types(workspace), expected_log);
    }
}

#[tokio::test]
async fn unavailable_workspace_does_not_stop_compaction() {
    let root = tempfile::tempdir().unwrap();
    let missing = root.path().join("missing");
    let graph = summary_graph_with_log(
        Size::Messages(100),
        Arc::new(CountingModel(Arc::new(AtomicUsize::new(0)))),
        false,
        Some(EventLogMiddleware::for_root(
            "recon".into(),
            root.path().into(),
        )),
    );
    let (success, events) = custom_events(
        &graph,
        json!({"messages": long_history(), "workspace_path": missing}),
    )
    .await;
    assert!(success);
    assert_eq!(compact_types(&events), ["compact.start", "compact.end"]);
    assert!(!missing.exists());
}
