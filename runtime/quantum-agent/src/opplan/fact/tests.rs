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

fn objective(status: &str) -> Value {
    json!({
        "id":"producer",
        "phase":"recon",
        "title":"Inspect service",
        "description":"Collect evidence",
        "acceptance_criteria":["service observed"],
        "priority":1,
        "status":status,
        "outcome":if status == "completed" { Some("objective-met") } else { None },
        "evidence_refs":if status == "completed" { vec!["/workspace/recon/proof.md"] } else { vec![] }
    })
}

fn state(status: &str) -> Value {
    json!({
        "engagement_name":"demo",
        "threat_profile":"apt-x",
        "plan_revision":2,
        "objectives":[objective(status)],
        "plan_facts":[{"id":"fact-1","producer_id":"producer","summary":"Service exists"}]
    })
}

#[test]
fn fact_record_requires_completed_producer_and_evidence() {
    assert_eq!(
        prepare_record(
            &state("in-progress"),
            "fact-1",
            vec!["/workspace/recon/proof.md".into()]
        )
        .unwrap_err(),
        "Producer producer must complete first."
    );
    assert_eq!(
        prepare_record(&state("completed"), "fact-1", vec![]).unwrap_err(),
        "A fact requires at least one evidence path."
    );
    assert_eq!(
        prepare_record(
            &state("completed"),
            "missing",
            vec!["/workspace/recon/proof.md".into()]
        )
        .unwrap_err(),
        "Fact missing is not declared in OPPLAN."
    );
    let ready = prepare_record(
        &state("completed"),
        "fact-1",
        vec!["/workspace/recon/proof.md".into()],
    )
    .unwrap();
    assert_eq!(ready.revision, 3);
    assert!(ready.facts[0].verified);
}

struct FactModel(AtomicUsize, String);

impl ChatModel for FactModel {
    fn invoke(&self, request: ModelRequest) -> BoxFut<Result<Value, Fail>> {
        let turn = self.0.fetch_add(1, Ordering::SeqCst);
        let reference = self.1.clone();
        Box::pin(async move {
            assert!(
                request
                    .tools
                    .iter()
                    .any(|tool| tool.name == "record_plan_fact")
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
                        "record_plan_fact",
                        json!({"fact_id":"fact-1","evidence_refs":[reference]}),
                        "fact-1",
                    )],
                ),
                _ => messages::ai("done", None, &[]),
            })
        })
    }
}

fn plan_path(root: &std::path::Path) -> std::path::PathBuf {
    root.join("workspace/run-a/plan/opplan.json")
}

fn seed_plan(root: &std::path::Path) {
    let path = plan_path(root);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        serde_json::to_vec(&json!({
            "engagement_name":"demo",
            "threat_profile":"apt-x",
            "revision":2,
            "objectives":[objective("completed")],
            "facts":[{"id":"fact-1","producer_id":"producer","summary":"Service exists"}]
        }))
        .unwrap(),
    )
    .unwrap();
}

async fn run(root: &std::path::Path, reference: &str) -> Value {
    let backend: BackendRef = Arc::new(EngagementBackend::new(
        Arc::new(FilesystemBackend::new(root, true)),
        false,
    ));
    let graph = build_agent(AgentBuild {
        model: Arc::new(FactModel(AtomicUsize::new(0), reference.into())),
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
    invoke_v2(
        &Arc::new(graph),
        &Saver::null(),
        "record-fact",
        Input::Value(json!({
            "messages":[{"role":"user","content":"record"}],
            "workspace_path":"/workspace/run-a"
        })),
        &RunOpts {
            recursion_limit: 100,
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .value
}

fn reply(state: &Value) -> &Value {
    state["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message.get("tool_call_id") == Some(&json!("fact-1")))
        .unwrap()
}

#[tokio::test]
async fn graph_records_existing_evidence_then_persists_verified_fact() {
    let root = tempfile::tempdir().unwrap();
    seed_plan(root.path());
    let evidence = root.path().join("workspace/run-a/recon/proof.md");
    std::fs::create_dir_all(evidence.parent().unwrap()).unwrap();
    std::fs::write(&evidence, "Observed service").unwrap();
    let result = run(root.path(), "/workspace/recon/proof.md").await;
    assert_eq!(result["plan_revision"], 3);
    assert_eq!(result["plan_facts"][0]["verified"], true);
    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(plan_path(root.path())).unwrap()).unwrap();
    assert_eq!(saved["revision"], 3);
    assert_eq!(saved["facts"][0]["verified"], true);
    assert_eq!(reply(&result)["status"], "success");
    assert!(messages::content_text(reply(&result)).contains("The artifact exists"));
}

#[tokio::test]
async fn missing_or_escaping_evidence_cannot_verify_fact() {
    let root = tempfile::tempdir().unwrap();
    seed_plan(root.path());
    let missing = run(root.path(), "/workspace/recon/missing.md").await;
    assert_eq!(reply(&missing)["status"], "error");
    assert!(messages::content_text(reply(&missing)).contains("Cannot read evidence"));
    assert_eq!(missing["plan_revision"], 2);
    assert!(
        !missing["plan_facts"][0]["verified"]
            .as_bool()
            .unwrap_or(false)
    );
    let escaped = run(root.path(), "/workspace/../etc/passwd").await;
    assert_eq!(reply(&escaped)["status"], "error");
    assert!(
        messages::content_text(reply(&escaped)).contains("Evidence path must be under /workspace")
    );
    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(plan_path(root.path())).unwrap()).unwrap();
    assert_eq!(saved["revision"], 2);
    assert!(!saved["facts"][0]["verified"].as_bool().unwrap_or(false));
}
