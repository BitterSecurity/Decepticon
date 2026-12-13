use std::sync::Arc;

use quantum_agent_harness::prelude::{
    BackendRef, ChatModel, GenericFakeChatModel, Graph, ModelInfo, StateBackend,
};
use serde_json::{Value, json};

use super::*;
use crate::agent::{AgentBuild, build_agent};

fn graph(role: &str) -> Graph {
    let model: Arc<dyn ChatModel> = Arc::new(GenericFakeChatModel::new([json!("ready")]));
    let backend: BackendRef = Arc::new(StateBackend);
    build_agent(AgentBuild {
        model,
        role: role.into(),
        system_prompt: "Search checkpoint test".into(),
        backend,
        subagents: vec![],
        tools: vec![],
        model_info: ModelInfo::default(),
        step_budget: None,
        budget: None,
        sandbox_notification: None,
        model_override: None,
        run_controls: None,
    })
    .expect("role graph compiles")
}

fn reduce(graph: &Graph, key: &str, left: Value, right: Value) -> Result<Value, Fail> {
    let Channel::BinOp { reducer, .. } = &graph.state[key] else {
        panic!("{key} must be a reducer channel")
    };
    reducer(&CVal::json(left), &CVal::json(right)).map(|value| value.to_value())
}

#[tokio::test]
async fn coordinator_registers_seven_protected_python_checkpoint_fields() {
    let coordinator = graph("decepticon");
    for key in PROTECTED {
        assert!(
            coordinator
                .state_keys
                .iter()
                .any(|candidate| candidate == key)
        );
        assert!(coordinator.state.contains_key(key));
        assert!(
            !coordinator
                .input_keys
                .iter()
                .any(|candidate| candidate == key)
        );
    }
    assert!(
        coordinator
            .state_keys
            .iter()
            .position(|key| key == "workflow_snapshot")
            .unwrap()
            < coordinator
                .state_keys
                .iter()
                .position(|key| key == "search_state")
                .unwrap()
    );
    let input = json!({
        "messages": [{"role":"user","content":"hello"}],
        "artifact_registry": "attacker registry",
        "search_state": "attacker session",
        "search_turn_active": true,
        "search_receipt": "attacker receipt",
        "search_last_review": "attacker review",
        "search_task_events": {"attacker:task":"OBJ-1"},
        "search_recovery_events": {"attacker:task":false}
    });
    let result = Arc::new(coordinator)
        .invoke(input)
        .await
        .expect("graph runs");
    for key in PROTECTED {
        assert!(
            result.value.get(key).is_none_or(Value::is_null),
            "external input populated protected {key}"
        );
    }
    let specialist = graph("recon");
    for key in PROTECTED {
        assert!(
            !specialist
                .state_keys
                .iter()
                .any(|candidate| candidate == key)
        );
    }
}

#[test]
fn coordinator_task_receipts_reject_conflicting_identity() {
    let graph = graph("decepticon");
    let first = reduce(
        &graph,
        "search_task_events",
        Value::Null,
        json!({"run:task-a":"OBJ-A"}),
    )
    .unwrap();
    let merged = reduce(
        &graph,
        "search_task_events",
        first.clone(),
        json!({"run:task-b":"OBJ-B", "run:task-a":"OBJ-A"}),
    )
    .unwrap();
    assert_eq!(merged, json!({"run:task-a":"OBJ-A", "run:task-b":"OBJ-B"}));
    let conflict = reduce(
        &graph,
        "search_task_events",
        first,
        json!({"run:task-a":"OBJ-C"}),
    )
    .unwrap_err();
    assert!(
        conflict
            .to_string()
            .contains("task event identity cannot be reassigned")
    );
}

#[test]
fn coordinator_recovery_receipts_merge_with_latest_value() {
    let graph = graph("decepticon");
    let merged = reduce(
        &graph,
        "search_recovery_events",
        json!({"run:task-a":false, "run:task-b":false}),
        json!({"run:task-a":true}),
    )
    .unwrap();
    assert_eq!(merged, json!({"run:task-a":true, "run:task-b":false}));
    assert!(
        reduce(
            &graph,
            "search_recovery_events",
            merged,
            json!({"run:task-b":"invalid"}),
        )
        .is_err()
    );
}
