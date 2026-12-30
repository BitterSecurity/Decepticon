use super::*;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use crate::{
    agent::{AgentBuild, build_agent},
    engagement_backend::EngagementBackend,
};
use quantum_agent_harness::prelude::{ChatModel, FilesystemBackend, ModelInfo, messages};
use quantum_agent_harness::quantum_agent::checkpoint::value::BoxFut;
use quantum_agent_harness::quantum_agent_llm::chat_model::ModelRequest;

struct LoadingModel(AtomicUsize);

impl ChatModel for LoadingModel {
    fn invoke(&self, request: ModelRequest) -> BoxFut<Result<Value, Fail>> {
        let turn = self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            assert!(request.tools.iter().any(|tool| tool.name == "load_opplan"));
            Ok(if turn == 0 {
                messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(
                        "load_opplan",
                        json!({"workspace_path":"/workspace/other"}),
                        "load-1",
                    )],
                )
            } else {
                messages::ai("done", None, &[])
            })
        })
    }
}

fn objective() -> Value {
    json!({
        "id":"OBJ-001",
        "phase":"recon",
        "title":"Review authorization",
        "description":"Inspect the engagement scope",
        "acceptance_criteria":["approved scope"],
        "priority":1
    })
}

async fn run(root: &std::path::Path) -> Value {
    let backend: BackendRef = Arc::new(EngagementBackend::new(
        Arc::new(FilesystemBackend::new(root, true)),
        false,
    ));
    let graph = build_agent(AgentBuild {
        model: Arc::new(LoadingModel(AtomicUsize::new(0))),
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
    Arc::new(graph)
        .invoke(json!({
            "messages":[{"role":"user","content":"load"}],
            "workspace_path":"/workspace/run-a"
        }))
        .await
        .unwrap()
        .value
}

fn plan_path(root: &std::path::Path) -> std::path::PathBuf {
    root.join("workspace/run-a/plan/opplan.json")
}

fn write_plan(root: &std::path::Path, value: &Value) {
    let path = plan_path(root);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
}

fn reply(state: &Value) -> &Value {
    state["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message.get("tool_call_id") == Some(&json!("load-1")))
        .unwrap()
}

#[tokio::test]
async fn loads_persisted_plan_from_launcher_bound_workspace() {
    let root = tempfile::tempdir().unwrap();
    write_plan(
        root.path(),
        &json!({
            "schema_version":"2", "saved_at":"2026-12-04T00:00:00Z", "summary":{},
            "engagement_name":"demo", "threat_profile":"apt-x", "revision":2,
            "objectives":[objective()], "facts":[]
        }),
    );
    let state = run(root.path()).await;
    assert_eq!(state["plan_revision"], 2);
    assert_eq!(state["objectives"][0]["id"], "OBJ-001");
    assert_eq!(state["engagement_name"], "demo");
    assert_eq!(state["workspace_path"], "/workspace/run-a");
    assert_eq!(reply(&state)["status"], "success");
    assert!(messages::content_text(reply(&state)).contains("Loaded 1 objectives"));
}

#[tokio::test]
async fn upgrades_valid_legacy_plan_before_restoring_state() {
    let root = tempfile::tempdir().unwrap();
    write_plan(
        root.path(),
        &json!({
            "engagement_name":"demo", "threat_profile":"apt-x", "revision":0,
            "objectives":[objective()], "facts":[]
        }),
    );
    let state = run(root.path()).await;
    assert_eq!(reply(&state)["status"], "success");
    assert_eq!(state["plan_revision"], 1);
    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(plan_path(root.path())).unwrap()).unwrap();
    assert_eq!(saved["schema_version"], "2");
    assert_eq!(saved["revision"], 1);
}

#[tokio::test]
async fn missing_or_invalid_plan_does_not_replace_state() {
    let root = tempfile::tempdir().unwrap();
    let missing = run(root.path()).await;
    assert_eq!(reply(&missing)["status"], "success");
    assert!(messages::content_text(reply(&missing)).contains("No opplan.json found"));
    assert!(missing.get("objectives").is_none_or(Value::is_null));

    let mut broken = objective();
    broken["blocked_by"] = json!(["OBJ-999"]);
    write_plan(
        root.path(),
        &json!({
            "engagement_name":"demo", "threat_profile":"apt-x", "revision":0,
            "objectives":[broken], "facts":[]
        }),
    );
    let invalid = run(root.path()).await;
    assert_eq!(reply(&invalid)["status"], "error");
    assert!(messages::content_text(reply(&invalid)).contains("missing_dependency"));
    assert!(invalid.get("objectives").is_none_or(Value::is_null));
    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(plan_path(root.path())).unwrap()).unwrap();
    assert_eq!(saved["revision"], 0);
}

#[test]
fn bound_runtime_keeps_its_slug_when_the_saved_plan_has_a_title() {
    let module = module_path!().split_once("::").expect("crate path").1;
    let output = std::process::Command::new(std::env::current_exe().expect("test binary"))
        .args([
            "--exact",
            "--ignored",
            &format!("{module}::bound_runtime_load_child"),
        ])
        .env("DECEPTICON_RUNTIME_ENGAGEMENT", "demo-eng")
        .output()
        .expect("run child test");
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && text.contains("1 passed"),
        "{text}"
    );
}

#[tokio::test]
#[ignore = "needs a launcher-bound process; run by bound_runtime_keeps_its_slug_when_the_saved_plan_has_a_title"]
async fn bound_runtime_load_child() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("workspace/plan/opplan.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        serde_json::to_vec(&json!({
            "engagement_name":"Demo web assessment", "threat_profile":"apt-x", "revision":2,
            "objectives":[objective()], "facts":[]
        }))
        .unwrap(),
    )
    .unwrap();
    let backend: BackendRef = Arc::new(EngagementBackend::new(
        Arc::new(FilesystemBackend::new(root.path(), true)),
        false,
    ));
    let graph = build_agent(AgentBuild {
        model: Arc::new(LoadingModel(AtomicUsize::new(0))),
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
            "messages":[{"role":"user","content":"load"}],
            "engagement_name":"demo-eng",
            "workspace_path":"/workspace"
        }))
        .await
        .unwrap()
        .value;
    assert_eq!(reply(&state)["status"], "success");
    assert_eq!(state["engagement_name"], "demo-eng");
}
