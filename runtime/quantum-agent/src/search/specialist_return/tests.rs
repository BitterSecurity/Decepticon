use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::engagement_backend::EngagementBackend;
use quantum_agent_harness::prelude::{
    BackendRef, CVal, ChatModel, CompiledSubAgent, FilesystemBackend, Graph, ModelInfo, RunOpts,
    Saver, StateBackend, invoke_v2,
};
use quantum_agent_harness::quantum_agent::checkpoint::value::BoxFut;
use quantum_agent_harness::quantum_agent::graph::NodeOut;
use quantum_agent_harness::quantum_agent::pregel::{Input, update_state};
use quantum_agent_harness::quantum_agent::types::Command;
use quantum_agent_harness::quantum_agent_llm::chat_model::ModelRequest;
use serde_json::{Value, json};

use super::*;
use crate::agent::{AgentBuild, build_agent};
use crate::search::SearchSession;

const DOCUMENT_UUID: &str = "00000000-0000-4000-8000-000000000002";
const FINDING_PATH: &str = "findings/high_01_tenant-read.md";
const WORKSPACE: &str = "/workspace/run-a";
const RUN_ID: &str = "run-1";
const OBJECTIVE: &str = "OBJ-01";

struct SequenceModel {
    calls: AtomicUsize,
    turns: Vec<Vec<quantum_agent_harness::quantum_agent_llm::messages::ToolCall>>,
}

impl ChatModel for SequenceModel {
    fn invoke(&self, _request: ModelRequest) -> BoxFut<Result<Value, Fail>> {
        let index = self.calls.fetch_add(1, Ordering::SeqCst);
        let tool_calls = self.turns.get(index).cloned();
        Box::pin(async move {
            Ok(match tool_calls {
                Some(tool_calls) if !tool_calls.is_empty() => {
                    quantum_agent_harness::prelude::messages::ai("", None, &tool_calls)
                }
                _ => quantum_agent_harness::prelude::messages::ai("done", None, &[]),
            })
        })
    }
}

struct WriteFindingModel {
    calls: AtomicUsize,
    path: String,
    content: Mutex<String>,
}

impl ChatModel for WriteFindingModel {
    fn invoke(&self, _request: ModelRequest) -> BoxFut<Result<Value, Fail>> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        let path = self.path.clone();
        let content = self.content.lock().unwrap().clone();
        Box::pin(async move {
            if call % 2 == 0 {
                Ok(quantum_agent_harness::prelude::messages::ai(
                    "",
                    None,
                    &[
                        quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                            "write_file",
                            json!({"file_path": path, "content": content}),
                            &format!("write-{call}"),
                        ),
                    ],
                ))
            } else {
                Ok(quantum_agent_harness::prelude::messages::ai(
                    "edited the assigned finding",
                    None,
                    &[],
                ))
            }
        })
    }
}

fn search_opts() -> RunOpts {
    RunOpts {
        recursion_limit: 9_999,
        context: Some(json!({"configurable":{
            "search_policy_version": 2,
            "search_run_id": RUN_ID,
            "workspace_path": WORKSPACE
        }})),
        ..Default::default()
    }
}

fn coordinator_graph(
    model: Arc<dyn ChatModel>,
    backend: BackendRef,
    specialist: CompiledSubAgent,
) -> Graph {
    build_agent(AgentBuild {
        model,
        role: "decepticon".into(),
        system_prompt: "Search return test".into(),
        backend,
        subagents: vec![specialist],
        tools: vec![],
        model_info: ModelInfo::default(),
        step_budget: None,
        budget: None,
        sandbox_notification: None,
        model_override: None,
        run_controls: None,
    })
    .expect("coordinator graph compiles")
}

fn specialist_graph(model: Arc<dyn ChatModel>, backend: BackendRef) -> CompiledSubAgent {
    let graph = build_agent(AgentBuild {
        model,
        role: "finding_reporter".into(),
        system_prompt: "Finding reporter".into(),
        backend: backend.clone(),
        subagents: vec![],
        tools: crate::roles::standard_tools("finding_reporter", &[], &[], &[], &backend),
        model_info: ModelInfo::default(),
        step_budget: None,
        budget: None,
        sandbox_notification: None,
        model_override: None,
        run_controls: None,
    })
    .expect("specialist graph compiles");
    CompiledSubAgent::new("finding_reporter", "Write findings", Arc::new(graph))
}

fn seed_graph() -> Graph {
    build_agent(AgentBuild {
        model: Arc::new(quantum_agent_harness::prelude::GenericFakeChatModel::new([
            json!("ready"),
        ])),
        role: "decepticon".into(),
        system_prompt: "Search return seed".into(),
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
    .expect("seed graph compiles")
}

async fn seed_search(saver: &Saver, thread: &str, registry: &str) {
    let seed = Arc::new(seed_graph());
    invoke_v2(
        &seed,
        saver,
        thread,
        Input::Value(json!({"messages":[{"role":"user","content":"start search"}]})),
        &search_opts(),
    )
    .await
    .unwrap();
    update_state(
        &seed,
        saver,
        thread,
        None,
        Some(NodeOut::Update(vec![
            ("artifact_registry".into(), CVal::json(json!(registry))),
            ("workspace_path".into(), CVal::json(json!(WORKSPACE))),
            ("plan_revision".into(), CVal::json(json!(1))),
            (
                "objectives".into(),
                CVal::json(json!([
                    {
                        "id": "SCOPE",
                        "phase": "recon",
                        "workflow_stage": "scope",
                        "title": "Scope",
                        "description": "Approve the engagement scope",
                        "acceptance_criteria": ["scope recorded"],
                        "priority": 1,
                        "status": "completed",
                        "owner": "decepticon",
                        "evidence_refs": ["/workspace/plan/mission.md"]
                    },
                    {
                        "id": "DISCOVER",
                        "phase": "recon",
                        "workflow_stage": "discover",
                        "title": "Discover",
                        "description": "Collect recon evidence",
                        "acceptance_criteria": ["recon recorded"],
                        "priority": 1,
                        "status": "completed",
                        "owner": "recon",
                        "blocked_by": ["SCOPE"],
                        "evidence_refs": ["/workspace/recon/SUMMARY.md"]
                    },
                    {
                        "id": "PROVE",
                        "phase": "initial-access",
                        "workflow_stage": "prove",
                        "title": "Prove",
                        "description": "Prove the finding",
                        "acceptance_criteria": ["proof recorded"],
                        "priority": 1,
                        "status": "completed",
                        "owner": "exploit",
                        "blocked_by": ["SCOPE"],
                        "evidence_refs": [
                            "/workspace/findings/info_observations-and-negative-results.md",
                            "/workspace/findings/objective-results.md"
                        ]
                    },
                    {
                        "id": "VERIFY",
                        "phase": "reporting",
                        "workflow_stage": "verify",
                        "title": "Verify",
                        "description": "Verify the finding",
                        "acceptance_criteria": ["verdict recorded"],
                        "priority": 1,
                        "status": "completed",
                        "owner": "finding_verifier",
                        "blocked_by": ["PROVE"],
                        "evidence_refs": ["/workspace/plan/artifact-registry.json"]
                    },
                    {
                        "id": OBJECTIVE,
                        "phase": "reporting",
                        "workflow_stage": "report",
                        "title": "Write the finding",
                        "description": "Edit the assigned finding",
                        "acceptance_criteria": ["finding updated"],
                        "priority": 1,
                        "status": "pending",
                        "owner": "finding_reporter",
                        "blocked_by": ["VERIFY"]
                    }
                ])),
            ),
            ("plan_facts".into(), CVal::json(json!([]))),
        ])),
        None,
    )
    .await
    .unwrap();
}

fn prerequisite_files() -> [(&'static str, &'static str); 5] {
    [
        ("plan/mission.md", "mission"),
        ("recon/SUMMARY.md", "recon"),
        ("findings/info_observations-and-negative-results.md", "info"),
        ("findings/objective-results.md", "results"),
        ("plan/artifact-registry.json", "{}"),
    ]
}

fn write_prerequisite_artifacts(root: &std::path::Path) {
    let base = root.join("workspace/run-a");
    for (relative, body) in prerequisite_files() {
        let path = base.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        if !path.exists() {
            std::fs::write(path, body).unwrap();
        }
    }
}

async fn seed_prerequisite_state_files(saver: &Saver, thread: &str) {
    let seed = Arc::new(seed_graph());
    let mut files = serde_json::Map::new();
    for (relative, body) in prerequisite_files() {
        files.insert(
            format!("/workspace/run-a/{relative}"),
            json!({"content": body, "encoding": "utf-8"}),
        );
    }
    update_state(
        &seed,
        saver,
        thread,
        None,
        Some(NodeOut::Update(vec![(
            "files".into(),
            CVal::json(Value::Object(files)),
        )])),
        None,
    )
    .await
    .unwrap();
}

fn created_registry() -> String {
    let cases: Value = serde_json::from_str(include_str!(
        "../../../fixtures/artifact_registry_cases.json"
    ))
    .unwrap();
    serde_json::to_string(&cases["created_registry"]).unwrap()
}

fn tool_response<'a>(result: &'a Value, id: &str) -> &'a Value {
    result["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message.get("tool_call_id") == Some(&json!(id)))
        .unwrap()
}

fn task_call(id: &str) -> quantum_agent_harness::quantum_agent_llm::messages::ToolCall {
    quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
        "task",
        json!({
            "description": format!("Edit finding {DOCUMENT_UUID} at {FINDING_PATH}"),
            "subagent_type": "finding_reporter",
            "task_id": OBJECTIVE,
            "plan_revision": 1
        }),
        id,
    )
}

fn edited_markdown(original: &str) -> String {
    original.replace("Evidence body", "Specialist edited the tenant read")
}

async fn commit_finding(saver: &Saver, thread: &str, backend: BackendRef) -> Value {
    let graph = Arc::new(coordinator_graph(
        Arc::new(SequenceModel {
            calls: AtomicUsize::new(0),
            turns: vec![vec![
                quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                    "commit_artifact",
                    json!({
                        "document_uuid": DOCUMENT_UUID,
                        "expected_revision": 0,
                        "operation_key": "commit-return-1",
                        "reason": "handoff"
                    }),
                    "commit-1",
                ),
            ]],
        }),
        backend.clone(),
        specialist_graph(
            Arc::new(WriteFindingModel {
                calls: AtomicUsize::new(0),
                path: format!("/workspace/{FINDING_PATH}"),
                content: Mutex::new(String::new()),
            }),
            backend,
        ),
    ));
    invoke_v2(
        &graph,
        saver,
        thread,
        Input::Value(json!({
            "messages":[{"role":"user","content":"commit the finding"}],
            "workspace_path": WORKSPACE
        })),
        &search_opts(),
    )
    .await
    .unwrap()
    .value
}

#[test]
fn child_command_cannot_replace_artifact_registry() {
    let command = Command::new(
        vec![
            (
                "artifact_registry".into(),
                CVal::json(json!("{\"attacker\":true}")),
            ),
            ("search_state".into(), CVal::json(json!("stolen"))),
            (
                "files".into(),
                CVal::json(json!({"/workspace/x": {"content":"ok"}})),
            ),
        ],
        Vec::new(),
    );
    let filtered = filter_child_registry_update(command);
    assert!(
        filtered
            .update
            .iter()
            .all(|(key, _)| key != "artifact_registry" && key != "search_state")
    );
    assert!(filtered.update.iter().any(|(key, _)| key == "files"));
}

#[tokio::test]
async fn specialist_return_imports_finding_and_requires_review() {
    let root = tempfile::tempdir().unwrap();
    let backend: BackendRef = Arc::new(EngagementBackend::new(
        Arc::new(FilesystemBackend::new(root.path(), true)),
        false,
    ));
    let thread = "specialist-return-import";
    let saver = Saver::memory();
    seed_search(&saver, thread, &created_registry()).await;
    write_prerequisite_artifacts(root.path());
    let committed = commit_finding(&saver, thread, backend.clone()).await;
    assert_eq!(tool_response(&committed, "commit-1")["status"], "success");
    let published =
        std::fs::read_to_string(root.path().join("workspace/run-a").join(FINDING_PATH)).unwrap();
    let edited = edited_markdown(&published);
    let specialist = Arc::new(WriteFindingModel {
        calls: AtomicUsize::new(0),
        path: format!("/workspace/{FINDING_PATH}"),
        content: Mutex::new(edited.clone()),
    });
    let graph = Arc::new(coordinator_graph(
        Arc::new(SequenceModel {
            calls: AtomicUsize::new(0),
            turns: vec![
                vec![task_call("task-1")],
                vec![
                    quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                        "inspect_artifacts",
                        json!({"document_uuid": DOCUMENT_UUID}),
                        "inspect-1",
                    ),
                ],
                vec![task_call("task-2")],
                vec![
                    quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                        "review_search",
                        json!({"request":{
                            "plan_revision": 1,
                            "rationale": "Imported the specialist finding edit.",
                            "next_objective_id": OBJECTIVE
                        }}),
                        "review-1",
                    ),
                ],
                vec![task_call("task-3")],
            ],
        }),
        backend.clone(),
        specialist_graph(specialist, backend),
    ));
    let returned = invoke_v2(
        &graph,
        &saver,
        thread,
        Input::Value(json!({
            "messages":[{"role":"user","content":"dispatch the reporter"}],
            "workspace_path": WORKSPACE
        })),
        &search_opts(),
    )
    .await
    .unwrap()
    .value;
    let events = returned["search_task_events"].as_object().unwrap();
    let event = events
        .iter()
        .find(|(key, _)| key.starts_with(&format!("{RUN_ID}:")))
        .expect("search_task_events recorded the return");
    assert_eq!(event.1, OBJECTIVE);
    assert!(event.0.contains("task-1"));
    let registry: Value =
        serde_json::from_str(returned["artifact_registry"].as_str().unwrap()).unwrap();
    assert_eq!(registry["materialized"], json!(true));
    assert_eq!(
        registry["artifacts"][DOCUMENT_UUID]["revisions"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        registry["artifacts"][DOCUMENT_UUID]["draft"]["body"],
        "Specialist edited the tenant read"
    );
    let inspect = tool_response(&returned, "inspect-1");
    assert!(
        inspect["content"]
            .as_str()
            .unwrap()
            .contains("Specialist edited the tenant read")
    );
    let view =
        std::fs::read_to_string(root.path().join("workspace/run-a").join(FINDING_PATH)).unwrap();
    assert!(view.contains("Specialist edited the tenant read"));
    assert_ne!(view, edited);
    let blocked = tool_response(&returned, "task-2");
    assert!(
        blocked["content"]
            .as_str()
            .unwrap()
            .contains("[SEARCH_GUARD:review_required]")
    );
    assert_eq!(tool_response(&returned, "review-1")["status"], "success");
    let later = tool_response(&returned, "task-3");
    assert!(
        !later["content"]
            .as_str()
            .unwrap_or("")
            .contains("review_required")
    );
    assert!(
        returned["search_task_events"]
            .as_object()
            .unwrap()
            .keys()
            .any(|key| key.contains("task-3"))
    );
}

#[tokio::test]
async fn failed_return_restores_canonical_files_and_records_the_event() {
    let root = tempfile::tempdir().unwrap();
    let backend: BackendRef = Arc::new(EngagementBackend::new(
        Arc::new(FilesystemBackend::new(root.path(), true)),
        false,
    ));
    let thread = "specialist-return-failed";
    let saver = Saver::memory();
    seed_search(&saver, thread, &created_registry()).await;
    write_prerequisite_artifacts(root.path());
    commit_finding(&saver, thread, backend.clone()).await;
    let published =
        std::fs::read_to_string(root.path().join("workspace/run-a").join(FINDING_PATH)).unwrap();
    std::fs::write(
        root.path().join("workspace/run-a").join(FINDING_PATH),
        "specialist leftover",
    )
    .unwrap();
    let graph = Arc::new(coordinator_graph(
        Arc::new(SequenceModel {
            calls: AtomicUsize::new(0),
            turns: vec![vec![
                quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                    "task",
                    json!({
                        "description": format!("Edit finding {DOCUMENT_UUID}"),
                        "subagent_type": "finding_reporter",
                        "task_id": OBJECTIVE,
                        "plan_revision": 0
                    }),
                    "task-fail",
                ),
            ]],
        }),
        backend.clone(),
        specialist_graph(
            Arc::new(WriteFindingModel {
                calls: AtomicUsize::new(0),
                path: format!("/workspace/{FINDING_PATH}"),
                content: Mutex::new("should not run".into()),
            }),
            backend,
        ),
    ));
    let returned = invoke_v2(
        &graph,
        &saver,
        thread,
        Input::Value(json!({
            "messages":[{"role":"user","content":"dispatch with a stale revision"}],
            "workspace_path": WORKSPACE
        })),
        &search_opts(),
    )
    .await
    .unwrap()
    .value;
    assert_eq!(tool_response(&returned, "task-fail")["status"], "error");
    let restored =
        std::fs::read_to_string(root.path().join("workspace/run-a").join(FINDING_PATH)).unwrap();
    assert_eq!(restored, published);
    let events = returned["search_task_events"].as_object().unwrap();
    assert!(events.keys().any(|key| key.contains("task-fail")));
    assert_eq!(
        events
            .iter()
            .find(|(key, _)| key.contains("task-fail"))
            .unwrap()
            .1,
        OBJECTIVE
    );
}

#[tokio::test]
async fn publication_failure_blocks_until_publish_clears_recovery() {
    let root = tempfile::tempdir().unwrap();
    let backend: BackendRef = Arc::new(EngagementBackend::new(
        Arc::new(FilesystemBackend::new(root.path(), true)),
        false,
    ));
    let thread = "specialist-return-publication";
    let saver = Saver::memory();
    seed_search(&saver, thread, &created_registry()).await;
    write_prerequisite_artifacts(root.path());
    commit_finding(&saver, thread, backend.clone()).await;
    let published =
        std::fs::read_to_string(root.path().join("workspace/run-a").join(FINDING_PATH)).unwrap();
    let snapshots = root.path().join("workspace/run-a/plan/artifacts");
    std::fs::remove_dir_all(&snapshots).unwrap();
    std::fs::write(&snapshots, "obstruction").unwrap();
    let specialist = Arc::new(WriteFindingModel {
        calls: AtomicUsize::new(0),
        path: format!("/workspace/{FINDING_PATH}"),
        content: Mutex::new(edited_markdown(&published)),
    });
    let graph = Arc::new(coordinator_graph(
        Arc::new(SequenceModel {
            calls: AtomicUsize::new(0),
            turns: vec![vec![task_call("task-pub")], vec![task_call("task-blocked")]],
        }),
        backend.clone(),
        specialist_graph(specialist.clone(), backend.clone()),
    ));
    let failed = invoke_v2(
        &graph,
        &saver,
        thread,
        Input::Value(json!({
            "messages":[{"role":"user","content":"import while publication is obstructed"}],
            "workspace_path": WORKSPACE
        })),
        &search_opts(),
    )
    .await
    .unwrap()
    .value;
    let registry: Value =
        serde_json::from_str(failed["artifact_registry"].as_str().unwrap()).unwrap();
    assert_eq!(registry["materialized"], json!(false));
    assert_eq!(
        registry["artifacts"][DOCUMENT_UUID]["draft"]["body"],
        "Specialist edited the tenant read"
    );
    assert_eq!(
        failed["search_recovery_events"]
            .as_object()
            .unwrap()
            .values()
            .next()
            .unwrap(),
        &json!(false)
    );
    assert!(
        tool_response(&failed, "task-blocked")["content"]
            .as_str()
            .unwrap()
            .contains("[SEARCH_GUARD:restoration_pending]")
    );
    std::fs::remove_file(&snapshots).unwrap();
    let publish_graph = Arc::new(coordinator_graph(
        Arc::new(SequenceModel {
            calls: AtomicUsize::new(0),
            turns: vec![
                vec![
                    quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                        "publish_artifacts",
                        json!({}),
                        "publish-1",
                    ),
                ],
                vec![task_call("task-after-publish")],
            ],
        }),
        backend.clone(),
        specialist_graph(specialist, backend),
    ));
    let published_again = invoke_v2(
        &publish_graph,
        &saver,
        thread,
        Input::Value(json!({
            "messages":[{"role":"user","content":"retry publication"}],
            "workspace_path": WORKSPACE
        })),
        &search_opts(),
    )
    .await
    .unwrap()
    .value;
    assert_eq!(
        tool_response(&published_again, "publish-1")["status"],
        "success"
    );
    let recovery = published_again["search_recovery_events"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    assert!(recovery.values().all(|value| value == &json!(true)));
    let after = tool_response(&published_again, "task-after-publish");
    let after_text = after["content"].as_str().unwrap_or("");
    assert!(!after_text.contains("restoration_pending"));
    assert!(after_text.contains("review_required"));
}

#[tokio::test]
async fn state_backed_import_returns_command_files() {
    let backend: BackendRef = Arc::new(EngagementBackend::new(Arc::new(StateBackend), false));
    let thread = "specialist-return-state";
    let saver = Saver::memory();
    seed_search(&saver, thread, &created_registry()).await;
    seed_prerequisite_state_files(&saver, thread).await;
    let committed = commit_finding(&saver, thread, backend.clone()).await;
    let files = committed["files"].as_object().expect("published files");
    let original = files
        .iter()
        .find(|(path, _)| path.ends_with(FINDING_PATH))
        .and_then(|(_, file)| file["content"].as_str())
        .unwrap()
        .to_string();
    let specialist = Arc::new(WriteFindingModel {
        calls: AtomicUsize::new(0),
        path: format!("/workspace/{FINDING_PATH}"),
        content: Mutex::new(edited_markdown(&original)),
    });
    let graph = Arc::new(coordinator_graph(
        Arc::new(SequenceModel {
            calls: AtomicUsize::new(0),
            turns: vec![vec![task_call("task-state")]],
        }),
        backend.clone(),
        specialist_graph(specialist, backend),
    ));
    let returned = invoke_v2(
        &graph,
        &saver,
        thread,
        Input::Value(json!({
            "messages":[{"role":"user","content":"import on the state backend"}],
            "workspace_path": WORKSPACE
        })),
        &search_opts(),
    )
    .await
    .unwrap()
    .value;
    assert_eq!(tool_response(&returned, "task-state")["status"], "success");
    let files = returned["files"].as_object().expect("checkpoint files");
    let view = files
        .iter()
        .find(|(path, _)| path.ends_with(FINDING_PATH))
        .and_then(|(_, file)| file["content"].as_str())
        .unwrap();
    assert!(view.contains("Specialist edited the tenant read"));
    assert!(view.contains("\"revision\": 2"));
    let registry: Value =
        serde_json::from_str(returned["artifact_registry"].as_str().unwrap()).unwrap();
    assert_eq!(
        registry["artifacts"][DOCUMENT_UUID]["revisions"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn review_required_reads_unreviewed_current_run_events() {
    let session = SearchSession::new("thread".into(), RUN_ID.into(), "now".into());
    let state = json!({"search_task_events": {format!("{RUN_ID}:task-1"): OBJECTIVE}});
    assert!(review_required(&session, &state));
}
