use super::*;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use crate::{
    agent::{AgentBuild, build_agent},
    engagement_backend::EngagementBackend,
};
use quantum_agent_harness::prelude::{
    ChatModel, FilesystemBackend, ModelInfo, RunOpts, Saver, invoke_v2, messages,
};
use quantum_agent_harness::quantum_agent::checkpoint::value::BoxFut;
use quantum_agent_harness::quantum_agent::pregel::Input;
use quantum_agent_harness::quantum_agent_llm::chat_model::ModelRequest;

fn objective(id: &str, status: &str) -> Value {
    json!({
        "id":id,
        "phase":"recon",
        "workflow_stage":"scope",
        "title":"Inspect service",
        "description":"Collect evidence",
        "acceptance_criteria":["service observed"],
        "priority":1,
        "status":status
    })
}

fn state(status: &str) -> Value {
    json!({
        "engagement_name":"demo",
        "threat_profile":"apt-x",
        "plan_revision":1,
        "objectives":[objective("objective-1", status)],
        "plan_facts":[]
    })
}

fn args(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

#[test]
fn transition_and_completion_requirements_match_versioned_plan() {
    let started = prepare(
        &state("pending"),
        &args(json!({"objective_id":"objective-1","status":"in-progress"})),
    )
    .unwrap();
    assert_eq!(started.plan.revision, 2);
    assert_eq!(
        started.plan.objectives[0].status,
        ObjectiveStatus::InProgress
    );
    let empty = prepare(
        &state("in-progress"),
        &args(json!({"objective_id":"objective-1","status":"completed"})),
    )
    .err()
    .unwrap();
    assert_eq!(empty, "Completed objectives require an explicit outcome.");
    let no_evidence = prepare(
        &state("in-progress"),
        &args(json!({"objective_id":"objective-1","status":"completed","outcome":"objective-met"})),
    )
    .err()
    .unwrap();
    assert_eq!(
        no_evidence,
        "Completed objectives require evidence references."
    );
    let mut with_prior_evidence = state("in-progress");
    with_prior_evidence["objectives"][0]["evidence_refs"] = json!(["/workspace/recon/prior.md"]);
    let cleared = prepare(
        &with_prior_evidence,
        &args(json!({"objective_id":"objective-1","status":"completed","outcome":"objective-met","evidence_refs":[]})),
    )
    .err()
    .unwrap();
    assert_eq!(cleared, "Completed objectives require evidence references.");
    let mut already_completed = state("completed");
    already_completed["objectives"][0]["outcome"] = json!("objective-met");
    already_completed["objectives"][0]["evidence_refs"] = json!(["/workspace/recon/prior.md"]);
    let cleared = prepare(
        &already_completed,
        &args(json!({"objective_id":"objective-1","evidence_refs":[]})),
    )
    .err()
    .unwrap();
    assert_eq!(cleared, "Completed objectives require evidence references.");
    let complete = prepare(&state("in-progress"), &args(json!({"objective_id":"objective-1","status":"completed","outcome":"objective-met","evidence_refs":["/workspace/recon/proof.md"]}))).unwrap();
    assert_eq!(
        complete.plan.objectives[0].status,
        ObjectiveStatus::Completed
    );
    assert_eq!(
        complete.evidence_check,
        Some(vec!["/workspace/recon/proof.md".into()])
    );
    let premature = prepare(&state("pending"), &args(json!({"objective_id":"objective-1","status":"completed","outcome":"objective-met","evidence_refs":["/workspace/recon/proof.md"]}))).err().unwrap();
    assert!(premature.contains("Invalid transition: pending → completed"));
}

#[test]
fn blocked_and_dependency_gates_reject_invalid_updates() {
    let no_reason = prepare(
        &state("in-progress"),
        &args(json!({"objective_id":"objective-1","status":"blocked","outcome":"inconclusive"})),
    )
    .err()
    .unwrap();
    assert_eq!(no_reason, "Blocked objectives require a reason in notes.");
    let mut with_prior_notes = state("in-progress");
    with_prior_notes["objectives"][0]["notes"] = json!("Earlier reason");
    let cleared = prepare(
        &with_prior_notes,
        &args(json!({"objective_id":"objective-1","status":"blocked","outcome":"inconclusive","notes":""})),
    )
    .err()
    .unwrap();
    assert_eq!(cleared, "Blocked objectives require a reason in notes.");
    let blocked = prepare(&state("in-progress"), &args(json!({"objective_id":"objective-1","status":"blocked","outcome":"inconclusive","notes":"No route"}))).unwrap();
    assert_eq!(blocked.plan.objectives[0].status, ObjectiveStatus::Blocked);

    let mut dependent = objective("objective-2", "pending");
    dependent["blocked_by"] = json!(["objective-1"]);
    let state = json!({"engagement_name":"demo","threat_profile":"apt-x","plan_revision":1,"objectives":[objective("objective-1","pending"),dependent],"plan_facts":[]});
    let error = prepare(
        &state,
        &args(json!({"objective_id":"objective-2","status":"in-progress"})),
    )
    .err()
    .unwrap();
    assert_eq!(
        error,
        "Objective objective-2 prerequisites are unmet: objective-1."
    );
}

#[test]
fn fact_and_open_child_gates_hold_and_legacy_revision_stays_unversioned() {
    let mut consumer = objective("consumer", "pending");
    consumer["required_fact_ids"] = json!(["fact-1"]);
    let mut producer = objective("producer", "completed");
    producer["outcome"] = json!("objective-met");
    producer["evidence_refs"] = json!(["/workspace/recon/proof.md"]);
    let plan = json!({
        "engagement_name":"demo", "threat_profile":"apt-x", "plan_revision":2,
        "objectives":[producer, consumer],
        "plan_facts":[{"id":"fact-1","producer_id":"producer","summary":"Service exists"}]
    });
    let missing_fact = prepare(
        &plan,
        &args(json!({"objective_id":"consumer","status":"in-progress"})),
    )
    .err()
    .unwrap();
    assert_eq!(
        missing_fact,
        "Objective consumer prerequisites are unmet: fact fact-1."
    );

    let mut child = objective("child", "pending");
    child["parent_id"] = json!("parent");
    let parent_plan = json!({
        "engagement_name":"demo", "threat_profile":"apt-x", "plan_revision":2,
        "objectives":[objective("parent", "in-progress"), child], "plan_facts":[]
    });
    let open_child = prepare(&parent_plan, &args(json!({"objective_id":"parent","status":"completed","outcome":"objective-met","evidence_refs":["/workspace/recon/proof.md"]}))).err().unwrap();
    assert_eq!(
        open_child,
        "Cannot complete parent: children still open: child. Complete or cancel each child first."
    );

    let mut legacy = state("pending");
    legacy["plan_revision"] = json!(0);
    let changed = prepare(
        &legacy,
        &args(json!({"objective_id":"objective-1","status":"in-progress"})),
    )
    .unwrap();
    assert_eq!(changed.plan.revision, 0);
    assert_eq!(
        changed.plan.objectives[0].status,
        ObjectiveStatus::InProgress
    );
}

struct UpdatingModel(AtomicUsize);

impl ChatModel for UpdatingModel {
    fn invoke(&self, request: ModelRequest) -> BoxFut<Result<Value, Fail>> {
        let turn = self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            assert!(
                request
                    .tools
                    .iter()
                    .any(|tool| tool.name == "update_objective")
            );
            Ok(match turn {
                0 => messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new("load_opplan", json!({}), "load-1")],
                ),
                1 => messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(
                        "update_objective",
                        json!({"objective_id":"objective-1","status":"in-progress"}),
                        "start-1",
                    )],
                ),
                2 => messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(
                        "update_objective",
                        json!({"objective_id":"objective-1","status":"completed","outcome":"objective-met","evidence_refs":["/workspace/plan/mission.md","/workspace/recon/proof.md"]}),
                        "complete-1",
                    )],
                ),
                _ => messages::ai("done", None, &[]),
            })
        })
    }
}

#[tokio::test]
async fn graph_updates_status_and_persists_each_revision() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("workspace/run-a/plan/opplan.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        serde_json::to_vec(&json!({
            "engagement_name":"demo", "threat_profile":"apt-x", "revision":1,
            "objectives":[objective("objective-1","pending")], "facts":[]
        }))
        .unwrap(),
    )
    .unwrap();
    let evidence = root.path().join("workspace/run-a/recon/proof.md");
    std::fs::create_dir_all(evidence.parent().unwrap()).unwrap();
    std::fs::write(evidence, "Service observed").unwrap();
    std::fs::write(
        root.path().join("workspace/run-a/plan/mission.md"),
        "Approved scope",
    )
    .unwrap();
    let backend: BackendRef = Arc::new(EngagementBackend::new(
        Arc::new(FilesystemBackend::new(root.path(), true)),
        false,
    ));
    let graph = build_agent(AgentBuild {
        model: Arc::new(UpdatingModel(AtomicUsize::new(0))),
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
    let state = invoke_v2(
        &Arc::new(graph),
        &Saver::null(),
        "update-plan",
        Input::Value(json!({
            "messages":[{"role":"user","content":"update"}],
            "workspace_path":"/workspace/run-a"
        })),
        &RunOpts {
            recursion_limit: 100,
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .value;
    assert_eq!(state["plan_revision"], 3, "{}", state["messages"]);
    assert_eq!(state["objectives"][0]["status"], "completed");
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(saved["revision"], 3);
    assert_eq!(saved["objectives"][0]["status"], "completed");
    let reply = state["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message.get("tool_call_id") == Some(&json!("complete-1")))
        .unwrap();
    assert_eq!(reply["status"], "success");
    assert!(messages::content_text(reply).contains("Progress: 1/1 completed"));
}
