use super::*;
use serde::Deserialize;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use crate::agent::{AgentBuild, build_agent};
use quantum_agent_harness::prelude::{
    ChatModel, ModelInfo, RunOpts, Saver, StateBackend, invoke_v2, messages,
};
use quantum_agent_harness::quantum_agent::checkpoint::value::BoxFut;
use quantum_agent_harness::quantum_agent::pregel::Input;
use quantum_agent_harness::quantum_agent_llm::chat_model::ModelRequest;

struct ReadModel(AtomicUsize);

struct PopulatedReadModel(AtomicUsize);

impl ChatModel for ReadModel {
    fn invoke(&self, request: ModelRequest) -> BoxFut<Result<Value, Fail>> {
        let turn = self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            let expected = if turn == 0 {
                "list_objectives"
            } else {
                "get_objective"
            };
            assert!(request.tools.iter().any(|tool| tool.name == expected));
            Ok(match turn {
                0 => messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(
                        "list_objectives",
                        json!({}),
                        "list-1",
                    )],
                ),
                1 => messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(
                        "get_objective",
                        json!({"objective_id":"missing"}),
                        "get-2",
                    )],
                ),
                _ => messages::ai("done", None, &[]),
            })
        })
    }
}

impl ChatModel for PopulatedReadModel {
    fn invoke(&self, _request: ModelRequest) -> BoxFut<Result<Value, Fail>> {
        let turn = self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            Ok(match turn {
                0 => messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(
                        "list_objectives",
                        json!({}),
                        "list-1",
                    )],
                ),
                1 => messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(
                        "get_objective",
                        json!({"objective_id":"OBJ-1"}),
                        "get-2",
                    )],
                ),
                _ => messages::ai("done", None, &[]),
            })
        })
    }
}

#[tokio::test]
async fn read_tools_use_checkpoint_objectives() {
    let mut graph = build_agent(AgentBuild {
        model: Arc::new(PopulatedReadModel(AtomicUsize::new(0))),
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
    .expect("graph");
    // A checkpoint restores the protected channel internally; external graph input remains closed.
    assert!(!graph.input_keys.contains(&"objectives".to_owned()));
    graph.input_keys.push("objectives".into());
    let model_cases: Value =
        serde_json::from_str(include_str!("../../../fixtures/opplan_model_cases.json")).unwrap();
    let objective = model_cases["objectives"][0]["expected"].clone();
    let state = invoke_v2(
        &Arc::new(graph),
        &Saver::null(),
        "read-plan",
        Input::Value(
            json!({"messages":[{"role":"user","content":"inspect plan"}],"objectives":[objective]}),
        ),
        &RunOpts {
            recursion_limit: 100,
            ..Default::default()
        },
    )
    .await
    .expect("run")
    .value;
    let tool_messages: Vec<_> = state["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| messages::is_tool(message))
        .collect();
    let list = tool_messages
        .iter()
        .find(|message| message["tool_call_id"] == "list-1")
        .expect("list result");
    assert!(messages::content_text(list).contains("# OPPLAN:"));
    assert!(messages::content_text(list).contains("Status-ready candidates: OBJ-1"));
    let get = tool_messages
        .iter()
        .find(|message| message["tool_call_id"] == "get-2")
        .expect("get result");
    assert_eq!(get["status"], "success");
    assert!(messages::content_text(get).contains("## OBJ-1 [PENDING]"));
}

#[tokio::test]
async fn read_tools_run_in_the_quantum_graph() {
    let graph = build_agent(AgentBuild {
        model: Arc::new(ReadModel(AtomicUsize::new(0))),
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
    .expect("graph");
    let state = invoke_v2(
        &Arc::new(graph),
        &Saver::null(),
        "read-empty-plan",
        Input::Value(json!({"messages":[{"role":"user","content":"inspect plan"}]})),
        &RunOpts {
            recursion_limit: 100,
            ..Default::default()
        },
    )
    .await
    .expect("run")
    .value;
    let tool_messages: Vec<_> = state["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| messages::is_tool(message))
        .collect();
    let list = tool_messages
        .iter()
        .find(|message| message["tool_call_id"] == "list-1")
        .expect("list result");
    assert_eq!(
        messages::content_text(list),
        "No objectives defined yet. Use `commit_opplan` to create a versioned DAG."
    );
    let get = tool_messages
        .iter()
        .find(|message| message["tool_call_id"] == "get-2")
        .expect("get result");
    assert_eq!(get["status"], "error");
    assert_eq!(
        messages::content_text(get),
        "Objective 'missing' not found. Available: none (use commit_opplan first)"
    );
}

#[derive(Deserialize)]
struct OverviewCase {
    objectives: Vec<Value>,
    engagement_name: String,
    threat_profile: String,
    status_ready_ids: Option<Vec<String>>,
    expected: String,
}

#[derive(Deserialize)]
struct DetailCase {
    objectives: Vec<Value>,
    facts: Vec<Value>,
    objective_id: String,
    expected: String,
    error: bool,
}

#[derive(Deserialize)]
struct Cases {
    overview: Vec<OverviewCase>,
    detail: Vec<DetailCase>,
}

#[test]
fn python_read_output_matches_recorded_cases() {
    let cases: Cases =
        serde_json::from_str(include_str!("../../../fixtures/opplan_read_cases.json"))
            .expect("recorded Python OPPLAN cases");
    for (index, case) in cases.overview.into_iter().enumerate() {
        assert_eq!(
            format_overview(
                &case.objectives,
                &case.engagement_name,
                &case.threat_profile,
                case.status_ready_ids.as_deref()
            ),
            case.expected,
            "overview case {index}"
        );
    }
    for (index, case) in cases.detail.into_iter().enumerate() {
        let actual = format_detail(&case.objectives, &case.facts, &case.objective_id);
        assert_eq!(actual.is_err(), case.error, "detail case {index} status");
        assert_eq!(
            actual.unwrap_or_else(|error| error),
            case.expected,
            "detail case {index}"
        );
    }
}
