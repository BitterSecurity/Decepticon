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

fn objective(id: &str) -> Value {
    json!({
        "id":id,
        "phase":"recon",
        "workflow_stage":"scope",
        "title":id,
        "description":"Inspect service",
        "acceptance_criteria":["evidence"],
        "priority":1,
        "status":"completed",
        "outcome":"objective-met",
        "evidence_refs":["/workspace/recon/proof.md"]
    })
}

fn plan() -> Value {
    let producer = objective("producer");
    let mut consumer = objective("consumer");
    consumer["required_fact_ids"] = json!(["fact-1"]);
    let mut dependent = objective("dependent");
    dependent["blocked_by"] = json!(["consumer"]);
    let mut alternative = objective("alternative");
    alternative["any_of"] = json!([["consumer", "independent"]]);
    let independent = objective("independent");
    json!({
        "engagement_name":"demo",
        "threat_profile":"apt-x",
        "revision":7,
        "objectives":[producer,consumer,dependent,alternative,independent],
        "facts":[{
            "id":"fact-1",
            "producer_id":"producer",
            "summary":"Service exists",
            "verified":true,
            "evidence_refs":["/workspace/recon/proof.md"]
        }]
    })
}

fn state() -> Value {
    let mut value = plan();
    value["plan_revision"] = value["revision"].clone();
    value["plan_facts"] = value["facts"].clone();
    value
}

#[test]
fn revocation_invalidates_only_dependent_work_and_keeps_audit_evidence() {
    let prepared = prepare_revoke(&state(), "fact-1", "Evidence disproven").unwrap();
    assert_eq!(prepared.plan.revision, 8);
    assert!(!prepared.plan.facts[0].verified);
    assert_eq!(
        prepared.plan.facts[0].evidence_refs,
        ["/workspace/recon/proof.md"]
    );
    assert_eq!(
        prepared.affected,
        ["consumer".into(), "dependent".into()].into()
    );
    let statuses: HashMap<_, _> = prepared
        .plan
        .objectives
        .iter()
        .map(|row| (row.id.as_str(), row.status))
        .collect();
    assert_eq!(statuses["producer"], ObjectiveStatus::Completed);
    assert_eq!(statuses["consumer"], ObjectiveStatus::Blocked);
    assert_eq!(statuses["dependent"], ObjectiveStatus::Blocked);
    assert_eq!(statuses["alternative"], ObjectiveStatus::Completed);
    assert_eq!(statuses["independent"], ObjectiveStatus::Completed);
    assert!(
        prepared.plan.objectives[1]
            .notes
            .contains("Invalidated by fact-1: Evidence disproven")
    );
}

#[test]
fn revocation_requires_version_reason_and_verified_fact() {
    let mut unversioned = state();
    unversioned["plan_revision"] = json!(0);
    assert_eq!(
        prepare_revoke(&unversioned, "fact-1", "reason")
            .err()
            .unwrap(),
        "Create a versioned DAG before revoking facts."
    );
    assert_eq!(
        prepare_revoke(&state(), "fact-1", "  ").err().unwrap(),
        "A fact revocation requires a reason."
    );
    assert_eq!(
        prepare_revoke(&state(), "missing", "reason").err().unwrap(),
        "Fact missing is not verified in OPPLAN."
    );
}

struct RevokingModel(AtomicUsize);

impl ChatModel for RevokingModel {
    fn invoke(&self, request: ModelRequest) -> BoxFut<Result<Value, Fail>> {
        let turn = self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            assert!(
                request
                    .tools
                    .iter()
                    .any(|tool| tool.name == "revoke_plan_fact")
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
                        "revoke_plan_fact",
                        json!({"fact_id":"fact-1","reason":"Evidence disproven"}),
                        "revoke-1",
                    )],
                ),
                _ => messages::ai("done", None, &[]),
            })
        })
    }
}

#[tokio::test]
async fn graph_revocation_persists_transitive_invalidation_before_state_update() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("workspace/run-a/plan/opplan.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, serde_json::to_vec(&plan()).unwrap()).unwrap();
    let backend: BackendRef = Arc::new(EngagementBackend::new(
        Arc::new(FilesystemBackend::new(root.path(), true)),
        false,
    ));
    let graph = build_agent(AgentBuild {
        model: Arc::new(RevokingModel(AtomicUsize::new(0))),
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
        "revoke-fact",
        Input::Value(json!({
            "messages":[{"role":"user","content":"revoke"}],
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
    assert_eq!(state["plan_revision"], 8, "{}", state["messages"]);
    assert_eq!(state["plan_facts"][0]["verified"], false);
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(saved["revision"], 8);
    assert_eq!(saved["facts"][0]["verified"], false);
    let statuses: HashMap<_, _> = saved["objectives"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| (row["id"].as_str().unwrap(), row["status"].as_str().unwrap()))
        .collect();
    assert_eq!(statuses["consumer"], "blocked");
    assert_eq!(statuses["dependent"], "blocked");
    assert_eq!(statuses["alternative"], "completed");
    let reply = state["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message.get("tool_call_id") == Some(&json!("revoke-1")))
        .unwrap();
    assert_eq!(reply["status"], "success");
    assert!(messages::content_text(reply).contains("consumer, dependent"));
}
