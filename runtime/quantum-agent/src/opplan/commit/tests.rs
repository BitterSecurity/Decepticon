use super::*;
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use crate::{
    agent::{AgentBuild, build_agent},
    engagement_backend::EngagementBackend,
};
use quantum_agent_harness::prelude::{
    ChatModel, FilesystemBackend, ModelInfo, StateBackend, messages,
};
use quantum_agent_harness::quantum_agent::checkpoint::value::BoxFut;
use quantum_agent_harness::quantum_agent_llm::chat_model::ModelRequest;
use quantum_agent_harness::quantum_agent_llm::schema;

struct CommittingModel(AtomicUsize);

#[test]
fn tool_schema_keeps_positional_refs_and_server_mapping_inputs() {
    let tool = tool(Arc::new(StateBackend));
    let mut first = objective();
    first["blocked_by"] = json!([1]);
    first["mitre"] = json!(["T1685"]);
    first["attack_tactic_id"] = json!("TA0112");
    first["attack"] = json!({"catalog":"forged","version":"0","tactic_id":"TA0112"});
    let args = json!({
        "objectives":[first,objective()],
        "facts":[{"id":"authorization","producer_id":0,"summary":"Approval reviewed"}],
        "expected_revision":0
    });
    let valid = schema::validate(tool.args_schema(), &args).expect("model-provided references");
    assert_eq!(valid["objectives"][0]["blocked_by"], json!([1]));
    assert_eq!(valid["objectives"][0]["attack_tactic_id"], "TA0112");
    assert_eq!(valid["objectives"][0]["attack"]["catalog"], "forged");
    assert_eq!(valid["facts"][0]["producer_id"], 0);
}

impl ChatModel for CommittingModel {
    fn invoke(&self, request: ModelRequest) -> BoxFut<Result<Value, Fail>> {
        let turn = self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            assert!(
                request
                    .tools
                    .iter()
                    .any(|tool| tool.name == "commit_opplan")
            );
            let mut mapped = objective();
            mapped["mitre"] = json!(["T1685"]);
            mapped["attack_tactic_id"] = json!("TA0112");
            mapped["attack"] = json!({"catalog":"forged","version":"0","tactic_id":"TA0112"});
            Ok(if turn == 0 {
                messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(
                        "commit_opplan",
                        json!({
                            "objectives":[mapped],
                            "facts":[{"id":"authorization","producer_id":0,"summary":"Approval reviewed"}],
                            "expected_revision":0,
                            "engagement_name":"demo",
                            "threat_profile":"apt-x"
                        }),
                        "commit-1",
                    )],
                )
            } else {
                messages::ai("done", None, &[])
            })
        })
    }
}

#[tokio::test]
async fn graph_commit_persists_file_before_advancing_state() {
    let root = tempfile::tempdir().unwrap();
    let backend: BackendRef = Arc::new(EngagementBackend::new(
        Arc::new(FilesystemBackend::new(root.path(), true)),
        false,
    ));
    let graph = build_agent(AgentBuild {
        model: Arc::new(CommittingModel(AtomicUsize::new(0))),
        role: "decepticon".into(),
        system_prompt: "Coordinator".into(),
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
    .unwrap();
    let result = Arc::new(graph)
        .invoke(json!({
            "messages":[{"role":"user","content":"plan"}],
            "workspace_path":"/workspace/run-a"
        }))
        .await
        .unwrap()
        .value;
    let persisted = root.path().join("workspace/run-a/plan/opplan.json");
    let disk: Value = serde_json::from_str(&std::fs::read_to_string(persisted).unwrap()).unwrap();
    assert_eq!(disk["revision"], 1);
    assert_eq!(disk["objectives"][0]["workflow_stage"], "scope");
    assert_eq!(disk["objectives"][0]["attack"]["version"], "19.2");
    assert_eq!(disk["facts"][0]["producer_id"], disk["objectives"][0]["id"]);
    assert_eq!(result["plan_revision"], 1);
    let committed = result["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message.get("tool_call_id") == Some(&json!("commit-1")))
        .unwrap();
    assert_eq!(committed["status"], "success");
    assert!(messages::content_text(committed).contains("Status-ready:"));
}

#[tokio::test]
async fn state_backend_commit_carries_file_write_into_graph_checkpoint() {
    let backend: BackendRef = Arc::new(EngagementBackend::new(Arc::new(StateBackend), false));
    let graph = build_agent(AgentBuild {
        model: Arc::new(CommittingModel(AtomicUsize::new(0))),
        role: "decepticon".into(),
        system_prompt: "Coordinator".into(),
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
    .unwrap();
    let state = Arc::new(graph)
        .invoke(json!({
            "messages":[{"role":"user","content":"plan"}],
            "workspace_path":"/workspace/run-a"
        }))
        .await
        .unwrap()
        .value;
    let content = state["files"]["/workspace/run-a/plan/opplan.json"]["content"]
        .as_str()
        .expect("checkpointed file");
    let disk: Value = serde_json::from_str(content).unwrap();
    assert_eq!(disk["revision"], 1);
    assert_eq!(state["plan_revision"], 1);
}

#[tokio::test]
async fn failed_disk_revision_does_not_advance_graph_state() {
    let root = tempfile::tempdir().unwrap();
    let plan_path = root.path().join("workspace/run-a/plan/opplan.json");
    std::fs::create_dir_all(plan_path.parent().unwrap()).unwrap();
    std::fs::write(&plan_path, r#"{"revision":2,"objectives":[]}"#).unwrap();
    let backend: BackendRef = Arc::new(EngagementBackend::new(
        Arc::new(FilesystemBackend::new(root.path(), true)),
        false,
    ));
    let graph = build_agent(AgentBuild {
        model: Arc::new(CommittingModel(AtomicUsize::new(0))),
        role: "decepticon".into(),
        system_prompt: "Coordinator".into(),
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
    .unwrap();
    let result = Arc::new(graph)
        .invoke(json!({
            "messages":[{"role":"user","content":"plan"}],
            "workspace_path":"/workspace/run-a"
        }))
        .await
        .unwrap()
        .value;
    let reply = result["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message.get("tool_call_id") == Some(&json!("commit-1")))
        .unwrap();
    assert_eq!(reply["status"], "error");
    assert!(messages::content_text(reply).contains("OPPLAN changed on disk"));
    assert!(result.get("plan_revision").is_none_or(Value::is_null));
    assert!(result.get("objectives").is_none_or(Value::is_null));
    assert_eq!(
        std::fs::read_to_string(plan_path).unwrap(),
        r#"{"revision":2,"objectives":[]}"#
    );
}

fn objective() -> Value {
    json!({
        "phase":"recon",
        "workflow_stage":"scope",
        "title":"Review authorization",
        "description":"Inspect the engagement scope",
        "acceptance_criteria":["approved scope"],
        "priority":1
    })
}

#[test]
fn new_plan_assigns_server_id_and_resolves_fact_producer() {
    let args = json!({
        "expected_revision":0,
        "objectives":[objective()],
        "facts":[{"id":"approval","producer_id":0,"summary":"Approval exists"}],
        "engagement_name":"demo",
        "threat_profile":"apt-x"
    });
    let prepared = prepare(&json!({}), args.as_object().unwrap(), || "server-id".into()).unwrap();
    assert_eq!(prepared.plan.revision, 1);
    assert_eq!(prepared.plan.objectives[0].id, "server-id");
    assert_eq!(prepared.plan.facts[0].producer_id, "server-id");
    assert_eq!(prepared.issued, [(0, "server-id".into())]);
    assert_eq!(prepared.inspection.status_ready_ids, ["server-id"]);
}

#[test]
fn stale_and_rewrite_attempts_fail_before_persistence() {
    let mut existing = objective();
    existing["id"] = json!("kept");
    existing["status"] = json!("in-progress");
    let state = json!({"plan_revision":3,"objectives":[existing]});
    let stale = json!({"expected_revision":2,"objectives":[]});
    assert_eq!(
        prepare(&state, stale.as_object().unwrap(), String::new)
            .err()
            .unwrap(),
        "Stale OPPLAN revision: expected 3, got 2."
    );
    let rewrite = json!({"expected_revision":3,"objectives":[]});
    assert_eq!(
        prepare(&state, rewrite.as_object().unwrap(), String::new)
            .err()
            .unwrap(),
        "OPPLAN must contain at least one objective."
    );
    let mut changed = state["objectives"][0].clone();
    changed["title"] = json!("Changed");
    let rewrite = json!({"expected_revision":3,"objectives":[changed]});
    assert_eq!(
        prepare(&state, rewrite.as_object().unwrap(), String::new)
            .err()
            .unwrap(),
        "Cannot rewrite or remove active/terminal objective kept."
    );
}

#[test]
fn pending_objective_can_bind_committed_finding_but_active_one_cannot() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../fixtures/artifact_registry_cases.json"
    ))
    .unwrap();
    let registry = &fixture["committed_registry"];
    let id = registry["artifacts"]
        .as_object()
        .unwrap()
        .keys()
        .next()
        .unwrap();
    let mut pending = objective();
    pending["id"] = json!("kept");
    let mut amended = pending.clone();
    amended["assigned_document_uuids"] = json!([id]);
    let state = json!({
        "plan_revision":1,
        "objectives":[pending],
        "artifact_registry":registry.to_string()
    });
    let args = json!({"expected_revision":1,"objectives":[amended]});
    let prepared = prepare(&state, args.as_object().unwrap(), String::new).unwrap();
    assert_eq!(
        prepared.plan.objectives[0].assigned_document_uuids[0].to_string(),
        id.as_str()
    );

    let mut active = state.clone();
    active["objectives"][0]["status"] = json!("in-progress");
    let mut active_args = args.clone();
    active_args["objectives"][0]["status"] = json!("in-progress");
    assert!(
        prepare(&active, active_args.as_object().unwrap(), String::new)
            .err()
            .unwrap()
            .contains("Cannot rewrite or remove active/terminal objective")
    );

    let created = json!({
        "plan_revision":1,
        "objectives":state["objectives"],
        "artifact_registry":fixture["created_registry"].to_string()
    });
    assert!(
        prepare(&created, args.as_object().unwrap(), String::new)
            .err()
            .unwrap()
            .contains("not a committed finding")
    );

    let mut wrong_kind_registry = registry.clone();
    wrong_kind_registry["artifacts"][id.as_str()]["draft"]["kind"] = json!("hypothesis");
    let wrong_kind = json!({
        "plan_revision":1,
        "objectives":state["objectives"],
        "artifact_registry":wrong_kind_registry.to_string()
    });
    assert!(
        prepare(&wrong_kind, args.as_object().unwrap(), String::new)
            .err()
            .unwrap()
            .contains("not a committed finding")
    );

    for assigned in [
        json!([id, id]),
        json!(["00000000-0000-4000-8000-000000000099"]),
    ] {
        let mut rejected = args.clone();
        rejected["objectives"][0]["assigned_document_uuids"] = assigned;
        assert!(
            prepare(&state, rejected.as_object().unwrap(), String::new)
                .err()
                .unwrap()
                .contains("Invalid document assignment")
        );
    }
}

#[test]
fn unknown_ids_and_new_active_nodes_are_rejected() {
    let mut supplied = objective();
    supplied["id"] = json!("attacker-id");
    let unknown = json!({"expected_revision":0,"objectives":[supplied]});
    assert!(
        prepare(&json!({}), unknown.as_object().unwrap(), String::new)
            .err()
            .unwrap()
            .contains("supplies an unknown ID")
    );
    let mut active = objective();
    active["status"] = json!("in-progress");
    let active = json!({"expected_revision":0,"objectives":[active]});
    assert_eq!(
        prepare(&json!({}), active.as_object().unwrap(), || "new-id".into())
            .err()
            .unwrap(),
        "New objective new-id must start pending."
    );
}
