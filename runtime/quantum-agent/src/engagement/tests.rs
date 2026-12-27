use super::*;
use std::sync::Mutex;

use quantum_agent_harness::prelude::*;
use quantum_agent_harness::quantum_agent::checkpoint::value::BoxFut;
use quantum_agent_harness::quantum_agent_llm::chat_model::ModelRequest;
use serde::Deserialize;

use crate::agent::{AgentBuild, build_agent};

#[derive(Deserialize)]
struct HydrationCase {
    state: Map<String, Value>,
    context: Map<String, Value>,
    expected: Map<String, Value>,
}

#[test]
fn python_hydration_cases_match() {
    let cases: Vec<HydrationCase> = serde_json::from_str(include_str!(
        "../../fixtures/engagement_hydration_cases.json"
    ))
    .expect("Python cases");
    for case in cases {
        let actual: Map<_, _> = hydrate(&case.state, &case.context).into_iter().collect();
        assert_eq!(actual, case.expected);
    }
}

#[derive(Deserialize)]
struct InjectionCase {
    kind: String,
    slug: Option<String>,
    workspace: Option<String>,
    target_type: Option<String>,
    target_value: Option<String>,
    confirmed: Option<bool>,
    expected: String,
}

#[test]
fn python_engagement_and_autohunt_blocks_match() {
    let cases: Vec<InjectionCase> = serde_json::from_str(include_str!(
        "../../fixtures/engagement_injection_cases.json"
    ))
    .expect("Python cases");
    for case in cases {
        let actual = if case.kind == "engagement" {
            injection::engagement(&case.slug.unwrap(), &case.workspace.unwrap())
        } else {
            injection::autohunt(
                &case.target_type.unwrap(),
                &case.target_value.unwrap(),
                case.confirmed.unwrap(),
            )
        };
        assert_eq!(actual, case.expected);
    }
}

#[derive(Deserialize)]
struct OtherInjectionCase {
    kind: String,
    target_url: Option<String>,
    extra_ports: Option<Map<String, Value>>,
    tags: Option<Vec<String>>,
    flag_format: Option<String>,
    brief: Option<String>,
    data: Option<Map<String, Value>>,
    expected: String,
}

#[test]
fn python_benchmark_and_deconfliction_blocks_match() {
    let cases: Vec<OtherInjectionCase> = serde_json::from_str(include_str!(
        "../../fixtures/engagement_other_injection_cases.json"
    ))
    .expect("Python cases");
    for case in cases {
        let actual = if case.kind == "benchmark" {
            injection::benchmark(
                case.target_url.as_deref().unwrap(),
                case.extra_ports.as_ref(),
                case.tags.as_deref().unwrap(),
                case.flag_format.as_deref().unwrap(),
                case.brief.as_deref().unwrap(),
            )
        } else {
            injection::deconfliction(case.data.as_ref().unwrap())
        };
        assert_eq!(actual, case.expected);
    }
}

struct CapturingModel(Arc<Mutex<Vec<Value>>>);

impl ChatModel for CapturingModel {
    fn invoke(&self, request: ModelRequest) -> BoxFut<Result<Value, Fail>> {
        let seen = self.0.clone();
        Box::pin(async move {
            *seen.lock().expect("messages") = request.messages;
            Ok(messages::ai("done", None, &[]))
        })
    }
}

#[tokio::test]
async fn launcher_context_hydrates_state_and_reaches_model_prompt() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let graph = Arc::new(
        build_agent(AgentBuild {
            model: Arc::new(CapturingModel(seen.clone())),
            role: "decepticon".into(),
            system_prompt: "Base coordinator".into(),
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
        .expect("graph"),
    );
    let result = invoke_v2(
        &graph,
        &Saver::memory(),
        "engagement-context",
        Input::Value(json!({"messages": [{"role":"user", "content":"continue"}]})),
        &RunOpts {
            context: Some(json!({
                "engagement_name": "local-run",
                "workspace_path": "/workspace/local-run",
                "language": "ko",
                "target_type": "direct_scope",
                "target_value": "example.org",
                "authorization_confirmed": true
            })),
            ..Default::default()
        },
    )
    .await
    .expect("run");
    assert_eq!(result.value["engagement_name"], "local-run");
    assert_eq!(result.value["workspace_path"], "/workspace/local-run");
    assert_eq!(result.value["authorization_confirmed"], true);
    let messages = seen.lock().expect("messages");
    let system = messages.first().expect("system message").to_string();
    assert!(system.contains("Workspace slug: local-run"));
    assert!(system.contains("Declared primary target: example.org"));
    assert!(system.contains("Korean"));
}

#[tokio::test]
async fn resumed_approval_follows_current_launcher_context() {
    let graph = Arc::new(
        build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([json!("ready"), json!("ready")])),
            role: "decepticon".into(),
            system_prompt: "Coordinator".into(),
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
        .expect("graph"),
    );
    let saver = Saver::memory();
    let first = invoke_v2(
        &graph,
        &saver,
        "approval-resume",
        Input::Value(json!({"messages": [{"role":"user", "content":"start"}]})),
        &RunOpts {
            context: Some(json!({"authorization_confirmed": true})),
            ..Default::default()
        },
    )
    .await
    .expect("first turn");
    assert_eq!(first.value["authorization_confirmed"], true);
    let resumed = invoke_v2(
        &graph,
        &saver,
        "approval-resume",
        Input::Value(json!({"messages": [{"role":"user", "content":"continue"}]})),
        &RunOpts {
            context: Some(json!({"authorization_confirmed": false})),
            ..Default::default()
        },
    )
    .await
    .expect("resumed turn");
    assert_eq!(resumed.value["authorization_confirmed"], false);
}

/// Whether the tool ran, and how the graph ended.
async fn call_tool(name: &'static str, state: Value) -> (bool, Result<Value, String>) {
    let ran = Arc::new(Mutex::new(false));
    let seen = ran.clone();
    let tool = tool_fn(
        name,
        "Read the graph for testing.",
        json!({"type": "object", "properties": {}}),
        move |_, _| {
            let seen = seen.clone();
            async move {
                *seen.lock().unwrap() = true;
                Ok::<_, Fail>("read")
            }
        },
    );
    let call = messages::ToolCall::new(name, json!({}), "call-1");
    let graph = quantum_agent_harness::agents::create_quantum_agent(
        Arc::new(GenericFakeChatModel::new([
            messages::ai("", None, &[call]),
            json!("done"),
        ])),
        quantum_agent_harness::agents::AgentOpts {
            tools: vec![tool.into_ref()],
            middleware: vec![Arc::new(EngagementContextMiddleware)],
            ..Default::default()
        },
    )
    .unwrap();
    let mut input = state;
    input["messages"] = json!([{"role": "user", "content": "go"}]);
    let result = Arc::new(graph).invoke(input).await;
    let result = result
        .map(|result| result.value)
        .map_err(|error| format!("{error:?}"));
    let ran = *ran.lock().unwrap();
    (ran, result)
}

#[tokio::test]
async fn a_tool_runs_only_with_the_scope_that_it_needs() {
    for (tool, state) in [
        ("kg_query", json!({})),
        ("kg_query", json!({"engagement_name": "audit-case"})),
        ("report_executive", json!({"engagement_name": "audit-case"})),
    ] {
        let (ran, result) = call_tool(tool, state.clone()).await;
        assert!(ran && result.is_ok(), "{tool} {state} {result:?}");
    }
    for (tool, state) in [
        ("report_executive", json!({})),
        ("report_sarif", json!({"engagement_name": "../other"})),
        ("kg_query", json!({"engagement_name": "../other"})),
    ] {
        let (ran, result) = call_tool(tool, state.clone()).await;
        let error = result.unwrap_err();
        assert!(!ran, "{tool} {state}");
        assert!(
            error.contains("trusted graph engagement label invalid"),
            "{error}"
        );
    }
}
