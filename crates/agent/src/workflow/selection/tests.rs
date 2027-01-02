use super::*;
use std::collections::VecDeque;
use std::sync::Mutex;

use crate::agent::{AgentBuild, build_agent};
use quantum_agent_harness::prelude::{
    ChatModel, Graph, ModelInfo, RunOpts, Saver, StateBackend, invoke_v2, messages,
};
use quantum_agent_harness::quantum_agent::checkpoint::value::BoxFut;
use quantum_agent_harness::quantum_agent::graph::NodeOut;
use quantum_agent_harness::quantum_agent::pregel::{Input, update_state};
use quantum_agent_harness::quantum_agent_llm::chat_model::ModelRequest;

/// Plays scripted tool calls, then answers; records what each call was offered.
#[derive(Default)]
struct Scripted {
    calls: Mutex<VecDeque<messages::ToolCall>>,
    seen: Mutex<Vec<(String, bool)>>,
}

impl ChatModel for Scripted {
    fn invoke(&self, request: ModelRequest) -> BoxFut<Result<Value, Fail>> {
        self.seen.lock().unwrap().push((
            messages::content_text(&request.messages[0]),
            request.tools.iter().any(|tool| tool.name == TOOL),
        ));
        let call = self.calls.lock().unwrap().pop_front();
        Box::pin(async move {
            Ok(match call {
                Some(call) => messages::ai("", None, &[call]),
                None => messages::ai("done", None, &[]),
            })
        })
    }
}

fn select_call(id: &str) -> messages::ToolCall {
    messages::ToolCall::new(TOOL, json!({"workflow_id":id}), "select-1")
}

fn scripted(calls: impl IntoIterator<Item = messages::ToolCall>) -> Arc<Scripted> {
    Arc::new(Scripted {
        calls: Mutex::new(calls.into_iter().collect()),
        ..Default::default()
    })
}

fn graph(role: &str, model: Arc<Scripted>) -> Arc<Graph> {
    Arc::new(
        build_agent(AgentBuild {
            model,
            role: role.into(),
            system_prompt: "Selection test".into(),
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
        .unwrap(),
    )
}

async fn turn(graph: &Arc<Graph>, saver: &Saver, config: Value) -> Result<Value, Fail> {
    invoke_v2(
        graph,
        saver,
        "selection",
        Input::Value(json!({"messages":[{"role":"user","content":"assess the target"}]})),
        &RunOpts {
            context: Some(config),
            recursion_limit: 80,
            ..Default::default()
        },
    )
    .await
    .map(|result| result.value)
}

async fn seed_plan(graph: &Arc<Graph>, saver: &Saver, stage: Value) {
    let objectives = json!([{
        "id":"OBJ-1","phase":"recon","title":"Scope","description":"Record scope",
        "acceptance_criteria":["recorded"],"priority":1,"status":"completed",
        "owner":"decepticon","outcome":"objective-met",
        "evidence_refs":["plan/mission.md"],"workflow_stage":stage
    }]);
    update_state(
        graph,
        saver,
        "selection",
        None,
        Some(NodeOut::Update(vec![
            ("objectives".into(), CVal::json(objectives)),
            ("plan_revision".into(), CVal::json(json!(1))),
        ])),
        None,
    )
    .await
    .unwrap();
}

fn pin(state: &Value) -> Option<WorkflowSnapshot> {
    state
        .get(PIN)
        .and_then(Value::as_str)
        .map(|pin| serde_json::from_str(pin).unwrap())
}

fn response(state: &Value) -> &Value {
    state["messages"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|message| message.get("tool_call_id") == Some(&json!("select-1")))
        .expect("select_workflow result")
}

#[tokio::test]
async fn orchestrator_selection_pins_the_contract_and_starts_its_search() {
    for id in [
        "bug-bounty",
        "pentest",
        "red-team",
        "vulnerability-research",
    ] {
        let model = scripted([select_call(id)]);
        let saver = Saver::memory();
        let graph = graph("decepticon", model.clone());
        let state = turn(&graph, &saver, json!({})).await.unwrap();
        let selected = pin(&state).expect("workflow pin");
        assert_eq!((selected.id.as_str(), selected.version.as_str()), (id, "2"));
        assert!(state["search_state"].is_string());
        assert_eq!(state["search_turn_active"], false);

        let resumed = turn(&graph, &saver, json!({})).await.unwrap();
        assert_eq!(pin(&resumed).unwrap(), selected);
        let contract = selected.validate().unwrap().compile("decepticon").unwrap();
        let seen = model.seen.lock().unwrap();
        assert_eq!(seen.len(), 3);
        assert!(seen[0].1 && seen[0].0.contains("<workflow-selection>"));
        assert!(!seen[0].0.contains("<workflow-contract>"));
        for (system, offered) in &seen[1..] {
            assert!(!offered);
            assert!(system.contains(&contract));
            assert!(!system.contains("<workflow-selection>"));
        }
    }
}

#[tokio::test]
async fn orchestrator_can_proceed_without_a_workflow() {
    let model = scripted([]);
    let saver = Saver::memory();
    let graph = graph("decepticon", model.clone());
    for _ in 0..2 {
        let state = turn(&graph, &saver, json!({})).await.unwrap();
        assert!(pin(&state).is_none());
    }
    let seen = model.seen.lock().unwrap();
    for (system, offered) in seen.iter() {
        assert!(offered);
        for id in [
            "bug-bounty",
            "pentest",
            "red-team",
            "vulnerability-research",
        ] {
            assert!(system.contains(&format!("\n- {id}: ")), "{id}");
        }
        assert!(!system.contains("\n- planning: "));
    }
}

#[tokio::test]
async fn caller_selection_wins_over_the_orchestrator() {
    let model = scripted([select_call("red-team")]);
    let state = turn(
        &graph("decepticon", model.clone()),
        &Saver::memory(),
        json!({"workflow_id":"pentest"}),
    )
    .await
    .unwrap();
    assert_eq!(pin(&state).unwrap().id, "pentest");
    assert_eq!(response(&state)["status"], "error");
    assert!(
        model
            .seen
            .lock()
            .unwrap()
            .iter()
            .all(|(_, offered)| !offered)
    );
}

#[tokio::test]
async fn unregistered_and_planning_workflows_cannot_be_selected() {
    for id in ["planning", "missing", "../pentest"] {
        let state = turn(
            &graph("decepticon", scripted([select_call(id)])),
            &Saver::memory(),
            json!({}),
        )
        .await
        .unwrap();
        assert!(pin(&state).is_none(), "{id}");
        assert_eq!(response(&state)["status"], "error", "{id}");
    }
}

#[tokio::test]
async fn plan_written_without_a_workflow_stays_unselected_and_usable() {
    let model = scripted([]);
    let saver = Saver::memory();
    let graph = graph("decepticon", model.clone());
    turn(&graph, &saver, json!({})).await.unwrap();
    seed_plan(&graph, &saver, Value::Null).await;

    let error = turn(&graph, &saver, json!({"workflow_id":"pentest"}))
        .await
        .expect_err("late caller selection must not pin over the plan");
    assert!(format!("{error:?}").contains("start a new conversation"));

    model
        .calls
        .lock()
        .unwrap()
        .push_back(select_call("pentest"));
    let state = turn(&graph, &saver, json!({})).await.unwrap();
    assert!(pin(&state).is_none());
    assert_eq!(response(&state)["status"], "error");
    assert_eq!(state["objectives"][0]["id"], "OBJ-1");
    let seen = model.seen.lock().unwrap();
    assert!(!seen.last().unwrap().1);
}

#[tokio::test]
async fn restored_staged_plan_can_select_only_the_workflow_it_follows() {
    // The seeded scope evidence satisfies red-team; pentest requires another artifact.
    for (id, follows) in [("red-team", true), ("pentest", false)] {
        for caller in [false, true] {
            let model = scripted([]);
            let saver = Saver::memory();
            let graph = graph("decepticon", model.clone());
            turn(&graph, &saver, json!({})).await.unwrap();
            seed_plan(&graph, &saver, json!("scope")).await;
            if caller {
                let result = turn(&graph, &saver, json!({"workflow_id":id})).await;
                assert_eq!(result.is_ok(), follows, "{id}");
            } else {
                model.calls.lock().unwrap().push_back(select_call(id));
            }
            let state = turn(&graph, &saver, json!({})).await.unwrap();
            assert_eq!(
                pin(&state).map(|pin| pin.id).as_deref(),
                follows.then_some(id),
                "caller={caller}"
            );
        }
    }
}

#[tokio::test]
async fn specialists_are_not_offered_selection() {
    let model = scripted([]);
    turn(&graph("recon", model.clone()), &Saver::memory(), json!({}))
        .await
        .unwrap();
    let seen = model.seen.lock().unwrap();
    assert!(!seen[0].1);
    assert!(!seen[0].0.contains("<workflow-selection>"));
}
