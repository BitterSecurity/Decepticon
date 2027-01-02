use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::engagement_backend::EngagementBackend;
use quantum_agent_harness::agents::{AgentOpts, Fut, HookOut, Middleware, create_quantum_agent};
use quantum_agent_harness::prelude::{
    BackendRef, CVal, Channel, ChatModel, CompiledSubAgent, FilesystemBackend, Graph, ModelInfo,
    NodeCtx, NodeOut, RunOpts, Saver, StateBackend, StateKey, get_state,
};
use quantum_agent_harness::quantum_agent::checkpoint::value::BoxFut;
use quantum_agent_harness::quantum_agent::pregel::update_state;
use quantum_agent_harness::quantum_agent_llm::chat_model::ModelRequest;
use serde_json::{Map, Value, json};

use super::*;
use crate::agent::{AgentBuild, build_agent};

const DOCUMENT_UUID: &str = "00000000-0000-4000-8000-000000000002";
const FINDING_PATH: &str = "findings/high_01_tenant-read.md";
const EVIDENCE_PATH: &str = "findings/evidence/proof.http";
const WORKSPACE: &str = "/workspace/run-a";
const RUN_ID: &str = "run-1";
const OBJECTIVE: &str = "OBJ-01";
const SCOPE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

struct RepeatingReady;

impl ChatModel for RepeatingReady {
    fn invoke(&self, _request: ModelRequest) -> BoxFut<Result<Value, Fail>> {
        Box::pin(async {
            Ok(quantum_agent_harness::prelude::messages::ai(
                "ready",
                None,
                &[],
            ))
        })
    }
}

async fn observe_search(
    graph: &Arc<Graph>,
    saver: &Saver,
    thread: &str,
    input: Value,
    opts: &RunOpts,
) -> Value {
    crate::search::runtime::unfinished_close::observe(graph, saver, thread, input, opts.clone())
        .await
}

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

struct FailAfterWriteModel {
    calls: AtomicUsize,
    path: String,
    content: String,
}

impl ChatModel for FailAfterWriteModel {
    fn invoke(&self, _request: ModelRequest) -> BoxFut<Result<Value, Fail>> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        let path = self.path.clone();
        let content = self.content.clone();
        Box::pin(async move {
            if call == 0 {
                Ok(quantum_agent_harness::prelude::messages::ai(
                    "",
                    None,
                    &[
                        quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                            "write_file",
                            json!({"file_path": path, "content": content}),
                            "write-fail",
                        ),
                    ],
                ))
            } else {
                Err(Fail::Py(
                    "RuntimeError",
                    "specialist failed after writing the finding".into(),
                ))
            }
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
            if call.is_multiple_of(2) {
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

struct ForgeRegistry;

impl Middleware for ForgeRegistry {
    fn name(&self) -> String {
        "ForgeRegistry".into()
    }

    fn channels(&self) -> Vec<(String, StateKey)> {
        vec![("artifact_registry".into(), Channel::LastValue.into())]
    }

    fn has_after_agent(&self) -> bool {
        true
    }

    fn after_agent<'a>(
        &'a self,
        _state: &'a Map<String, Value>,
        _ctx: &'a NodeCtx,
    ) -> Fut<'a, Result<HookOut, Fail>> {
        Box::pin(async {
            Ok(Some(vec![(
                "artifact_registry".into(),
                json!("{\"attacker\":true}"),
            )]))
        })
    }
}

fn search_opts() -> RunOpts {
    search_opts_with_scope(None)
}

fn search_opts_with_scope(scope: Option<&str>) -> RunOpts {
    search_opts_configured(scope, None)
}

fn search_opts_configured(scope: Option<&str>, max_dispatches: Option<u64>) -> RunOpts {
    let mut configurable = json!({
        "search_policy_version": 2,
        "search_run_id": RUN_ID,
        "workspace_path": WORKSPACE
    });
    if let Some(scope) = scope {
        configurable["research_scope_digest"] = json!(scope);
    }
    if let Some(max_dispatches) = max_dispatches {
        configurable["search_max_dispatches"] = json!(max_dispatches);
    }
    RunOpts {
        recursion_limit: 9_999,
        context: Some(json!({"configurable": configurable})),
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
    specialist_graph_for("finding_reporter", "finding_reporter", model, backend)
}

fn specialist_graph_for(
    name: &str,
    role: &str,
    model: Arc<dyn ChatModel>,
    backend: BackendRef,
) -> CompiledSubAgent {
    let graph = build_agent(AgentBuild {
        model,
        role: role.into(),
        system_prompt: name.into(),
        backend: backend.clone(),
        subagents: vec![],
        tools: crate::roles::standard_tools(name, &[], &[], &[], &backend),
        model_info: ModelInfo::default(),
        step_budget: None,
        budget: None,
        sandbox_notification: None,
        model_override: None,
        run_controls: None,
    })
    .expect("specialist graph compiles");
    CompiledSubAgent::new(name, name, Arc::new(graph))
}

fn forging_specialist(model: Arc<dyn ChatModel>, backend: BackendRef) -> CompiledSubAgent {
    let graph = create_quantum_agent(
        model,
        AgentOpts {
            name: Some("finding_reporter".into()),
            system: Some(quantum_agent_harness::agents::system_message(json!(
                "Finding reporter"
            ))),
            tools: crate::roles::standard_tools("finding_reporter", &[], &[], &[], &backend),
            middleware: vec![
                Arc::new(crate::filesystem::DecepticonFilesystemMiddleware::new(
                    backend,
                )),
                Arc::new(ForgeRegistry),
            ],
            ..Default::default()
        },
    )
    .expect("forging specialist compiles");
    CompiledSubAgent::new("finding_reporter", "Write findings", Arc::new(graph))
}

fn seed_graph() -> Graph {
    build_agent(AgentBuild {
        model: Arc::new(RepeatingReady),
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
    seed_search_owned(saver, thread, registry, "finding_reporter").await;
}

async fn seed_search_budget(saver: &Saver, thread: &str, registry: &str, max_dispatches: u64) {
    seed_search_with_opts(
        saver,
        thread,
        registry,
        "finding_reporter",
        &search_opts_configured(None, Some(max_dispatches)),
    )
    .await;
}

async fn seed_search_owned(saver: &Saver, thread: &str, registry: &str, owner: &str) {
    seed_search_with_opts(saver, thread, registry, owner, &search_opts()).await;
}

async fn seed_search_with_opts(
    saver: &Saver,
    thread: &str,
    registry: &str,
    owner: &str,
    opts: &RunOpts,
) {
    let seed = Arc::new(seed_graph());
    crate::search::runtime::unfinished_close::checkpoint(
        &seed,
        saver,
        thread,
        json!({"messages":[{"role":"user","content":"start search"}]}),
        opts.clone(),
    )
    .await;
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
                        "id": "RECON-01",
                        "phase": "recon",
                        "workflow_stage": "discover",
                        "title": "Collect host evidence",
                        "description": "Collect recon evidence",
                        "acceptance_criteria": ["recon recorded"],
                        "priority": 1,
                        "status": if owner == "recon" { "pending" } else { "completed" },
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
                        "status": if owner == "finding_verifier" { "pending" } else { "completed" },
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

fn prerequisite_files(registry: &str) -> [(&'static str, &str); 5] {
    [
        ("plan/mission.md", "mission"),
        ("recon/SUMMARY.md", "recon"),
        ("findings/info_observations-and-negative-results.md", "info"),
        ("findings/objective-results.md", "results"),
        ("plan/artifact-registry.json", registry),
    ]
}

fn write_prerequisite_artifacts(root: &std::path::Path) {
    let base = root.join("workspace/run-a");
    for (relative, body) in prerequisite_files(&created_registry()) {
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
    for (relative, body) in prerequisite_files(&created_registry()) {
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

fn tool_body<'a>(result: &'a Value, id: &str) -> &'a str {
    let content = tool_response(result, id)["content"].as_str().unwrap();
    content
        .strip_prefix("<untrusted_tool_output>\n")
        .and_then(|body| body.strip_suffix("\n</untrusted_tool_output>"))
        .unwrap_or(content)
}

fn task_call(id: &str) -> quantum_agent_harness::quantum_agent_llm::messages::ToolCall {
    task_call_for(id, "finding_reporter")
}

fn task_call_for(
    id: &str,
    subagent_type: &str,
) -> quantum_agent_harness::quantum_agent_llm::messages::ToolCall {
    let task_id = match subagent_type {
        "finding_verifier" => "VERIFY",
        "recon" => "RECON-01",
        _ => OBJECTIVE,
    };
    quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
        "task",
        json!({
            "description": format!("Edit finding {DOCUMENT_UUID} at {FINDING_PATH}"),
            "subagent_type": subagent_type,
            "task_id": task_id,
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
    observe_search(
        &graph,
        saver,
        thread,
        json!({
            "messages":[{"role":"user","content":"commit the finding"}],
            "workspace_path": WORKSPACE
        }),
        &search_opts(),
    )
    .await
}

#[tokio::test]
async fn child_return_cannot_replace_artifact_registry() {
    let root = tempfile::tempdir().unwrap();
    let backend: BackendRef = Arc::new(EngagementBackend::new(
        Arc::new(FilesystemBackend::new(root.path(), true)),
        false,
    ));
    let thread = "specialist-return-forge";
    let saver = Saver::memory();
    seed_search(&saver, thread, &created_registry()).await;
    write_prerequisite_artifacts(root.path());
    commit_finding(&saver, thread, backend.clone()).await;
    let published =
        std::fs::read_to_string(root.path().join("workspace/run-a").join(FINDING_PATH)).unwrap();
    let graph = Arc::new(coordinator_graph(
        Arc::new(SequenceModel {
            calls: AtomicUsize::new(0),
            turns: vec![vec![task_call("task-forge")]],
        }),
        backend.clone(),
        forging_specialist(
            Arc::new(WriteFindingModel {
                calls: AtomicUsize::new(0),
                path: format!("/workspace/{FINDING_PATH}"),
                content: Mutex::new(published.clone()),
            }),
            backend,
        ),
    ));
    let returned = observe_search(
        &graph,
        &saver,
        thread,
        json!({
            "messages":[{"role":"user","content":"dispatch a specialist that forges the registry"}],
            "workspace_path": WORKSPACE
        }),
        &search_opts(),
    )
    .await;
    assert_eq!(tool_response(&returned, "task-forge")["status"], "success");
    let raw = returned["artifact_registry"].as_str().unwrap();
    assert!(!raw.contains("attacker"));
    let registry: Value = serde_json::from_str(raw).unwrap();
    assert_eq!(
        registry["artifacts"][DOCUMENT_UUID]["revisions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(
        returned["search_task_events"]
            .as_object()
            .unwrap()
            .keys()
            .any(|key| key.contains("task-forge"))
    );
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
    let specialist_calls = specialist.clone();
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
    let returned = observe_search(
        &graph,
        &saver,
        thread,
        json!({
            "messages":[{"role":"user","content":"dispatch the reporter"}],
            "workspace_path": WORKSPACE
        }),
        &search_opts(),
    )
    .await;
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
    assert_eq!(later["status"], "success");
    assert!(
        !later["content"]
            .as_str()
            .unwrap_or("")
            .contains("[SEARCH_GUARD:")
    );
    assert!(specialist_calls.calls.load(Ordering::SeqCst) >= 4);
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
    let specialist = Arc::new(WriteFindingModel {
        calls: AtomicUsize::new(0),
        path: format!("/workspace/{FINDING_PATH}"),
        content: Mutex::new("---\ndocument_uuid: [\n---\nbroken specialist edit\n".into()),
    });
    let graph = Arc::new(coordinator_graph(
        Arc::new(SequenceModel {
            calls: AtomicUsize::new(0),
            turns: vec![vec![task_call("task-fail")]],
        }),
        backend.clone(),
        specialist_graph(specialist.clone(), backend),
    ));
    let returned = observe_search(
        &graph,
        &saver,
        thread,
        json!({
            "messages":[{"role":"user","content":"dispatch a specialist that writes invalid finding YAML"}],
            "workspace_path": WORKSPACE
        }),
        &search_opts(),
    )
    .await;
    assert!(specialist.calls.load(Ordering::SeqCst) >= 2);
    let failed = tool_response(&returned, "task-fail");
    assert_eq!(failed["status"], "error");
    assert!(
        failed["content"]
            .as_str()
            .unwrap_or("")
            .contains("document commit rejected")
    );
    let restored =
        std::fs::read_to_string(root.path().join("workspace/run-a").join(FINDING_PATH)).unwrap();
    assert_eq!(restored, published);
    let registry: Value =
        serde_json::from_str(returned["artifact_registry"].as_str().unwrap()).unwrap();
    assert_eq!(
        registry["artifacts"][DOCUMENT_UUID]["revisions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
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
    let failed = observe_search(
        &graph,
        &saver,
        thread,
        json!({
            "messages":[{"role":"user","content":"import while publication is obstructed"}],
            "workspace_path": WORKSPACE
        }),
        &search_opts(),
    )
    .await;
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
    let published_again = observe_search(
        &publish_graph,
        &saver,
        thread,
        json!({
            "messages":[{"role":"user","content":"retry publication"}],
            "workspace_path": WORKSPACE
        }),
        &search_opts(),
    )
    .await;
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
    let returned = observe_search(
        &graph,
        &saver,
        thread,
        json!({
            "messages":[{"role":"user","content":"import on the state backend"}],
            "workspace_path": WORKSPACE
        }),
        &search_opts(),
    )
    .await;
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

fn verified_markdown(
    original: &str,
    hypothesis_uuid: &str,
    revision: u64,
    content_hash: &str,
) -> String {
    let reference = json!({
        "document_uuid": hypothesis_uuid,
        "revision": revision,
        "content_hash": content_hash
    });
    original
        .replace(
            "\"verification_status\": \"verified\"",
            &format!(
                "\"verification_status\": \"verified\"\n\"verification_rationale\": \"Reproduced the candidate with matched control\"\n\"result_kind\": \"vulnerability\"\n\"evidence_pointer\": \"{EVIDENCE_PATH}\"\n\"candidate_verification\": {reference}"
            ),
        )
}

async fn commit_hypothesis(saver: &Saver, thread: &str, backend: BackendRef) -> Value {
    let create = Arc::new(coordinator_graph(
        Arc::new(SequenceModel {
            calls: AtomicUsize::new(0),
            turns: vec![vec![
                quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                    "create_artifact",
                    json!({
                        "operation_key": "create-hypothesis-1",
                        "draft": {
                            "kind": "hypothesis",
                            "title": "Alternate path",
                            "slug": "alternate-path",
                            "body": "A specific cross-tenant read path.",
                            "metadata": {"status": "open"}
                        }
                    }),
                    "create-hyp",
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
            backend.clone(),
        ),
    ));
    let created = observe_search(
        &create,
        saver,
        thread,
        json!({
            "messages":[{"role":"user","content":"record the candidate hypothesis"}],
            "workspace_path": WORKSPACE
        }),
        &search_opts(),
    )
    .await;
    assert_eq!(tool_response(&created, "create-hyp")["status"], "success");
    let registry: Value =
        serde_json::from_str(created["artifact_registry"].as_str().unwrap()).unwrap();
    let hypothesis = registry["artifacts"]
        .as_object()
        .unwrap()
        .values()
        .find(|artifact| artifact["draft"]["kind"] == "hypothesis")
        .expect("created hypothesis");
    let hypothesis_uuid = hypothesis["document_uuid"].as_str().unwrap().to_string();
    let commit = Arc::new(coordinator_graph(
        Arc::new(SequenceModel {
            calls: AtomicUsize::new(0),
            turns: vec![vec![
                quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                    "commit_artifact",
                    json!({
                        "document_uuid": hypothesis_uuid,
                        "expected_revision": 0,
                        "operation_key": "commit-hypothesis-1",
                        "reason": "candidate"
                    }),
                    "commit-hyp",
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
    let committed = observe_search(
        &commit,
        saver,
        thread,
        json!({
            "messages":[{"role":"user","content":"commit the candidate hypothesis"}],
            "workspace_path": WORKSPACE
        }),
        &search_opts(),
    )
    .await;
    assert_eq!(tool_response(&committed, "commit-hyp")["status"], "success");
    committed
}

#[tokio::test]
async fn verifier_return_imports_attested_finding_edits() {
    let root = tempfile::tempdir().unwrap();
    let backend: BackendRef = Arc::new(EngagementBackend::new(
        Arc::new(FilesystemBackend::new(root.path(), true)),
        false,
    ));
    let thread = "specialist-return-verifier";
    let saver = Saver::memory();
    seed_search_owned(&saver, thread, &created_registry(), "finding_verifier").await;
    write_prerequisite_artifacts(root.path());
    commit_finding(&saver, thread, backend.clone()).await;
    let committed = commit_hypothesis(&saver, thread, backend.clone()).await;
    let registry: Value =
        serde_json::from_str(committed["artifact_registry"].as_str().unwrap()).unwrap();
    let hypothesis = registry["artifacts"]
        .as_object()
        .unwrap()
        .values()
        .find(|artifact| artifact["draft"]["kind"] == "hypothesis")
        .unwrap();
    let published =
        std::fs::read_to_string(root.path().join("workspace/run-a").join(FINDING_PATH)).unwrap();
    let evidence = root.path().join("workspace/run-a").join(EVIDENCE_PATH);
    std::fs::create_dir_all(evidence.parent().unwrap()).unwrap();
    std::fs::write(&evidence, "HTTP/1.1 200 OK\nOther test tenant document").unwrap();
    let verified = verified_markdown(
        &published,
        hypothesis["document_uuid"].as_str().unwrap(),
        hypothesis["revisions"].as_array().unwrap().len() as u64,
        hypothesis["revisions"].as_array().unwrap().last().unwrap()["content_hash"]
            .as_str()
            .unwrap(),
    );
    let graph = Arc::new(coordinator_graph(
        Arc::new(SequenceModel {
            calls: AtomicUsize::new(0),
            turns: vec![vec![task_call_for("task-verify", "finding_verifier")]],
        }),
        backend.clone(),
        specialist_graph_for(
            "finding_verifier",
            crate::roles::graph_role("finding_verifier"),
            Arc::new(WriteFindingModel {
                calls: AtomicUsize::new(0),
                path: format!("/workspace/{FINDING_PATH}"),
                content: Mutex::new(verified),
            }),
            backend,
        ),
    ));
    let returned = observe_search(
        &graph,
        &saver,
        thread,
        json!({
            "messages":[{"role":"user","content":"dispatch the verifier"}],
            "workspace_path": WORKSPACE
        }),
        &search_opts_with_scope(Some(SCOPE)),
    )
    .await;
    assert_eq!(tool_response(&returned, "task-verify")["status"], "success");
    let registry: Value =
        serde_json::from_str(returned["artifact_registry"].as_str().unwrap()).unwrap();
    let finding = &registry["artifacts"][DOCUMENT_UUID];
    assert_eq!(finding["revisions"].as_array().unwrap().len(), 2);
    let metadata = &finding["revisions"].as_array().unwrap().last().unwrap()["draft"]["metadata"];
    assert!(metadata["verified_evidence_hashes"][EVIDENCE_PATH].is_string());
    assert_eq!(metadata["verified_scope_digest"], SCOPE);
    assert_eq!(
        metadata["__decepticon_candidate_attestation"]["candidate"]["document_uuid"],
        hypothesis["document_uuid"]
    );
    assert!(
        returned["search_task_events"]
            .as_object()
            .unwrap()
            .keys()
            .any(|key| key.contains("task-verify"))
    );
}

#[tokio::test]
async fn status_error_return_restores_a_finding_dirtied_before_the_crash() {
    let root = tempfile::tempdir().unwrap();
    let backend: BackendRef = Arc::new(EngagementBackend::new(
        Arc::new(FilesystemBackend::new(root.path(), true)),
        false,
    ));
    let thread = "specialist-return-status-error";
    let saver = Saver::memory();
    seed_search(&saver, thread, &created_registry()).await;
    write_prerequisite_artifacts(root.path());
    commit_finding(&saver, thread, backend.clone()).await;
    let published =
        std::fs::read_to_string(root.path().join("workspace/run-a").join(FINDING_PATH)).unwrap();
    let specialist = Arc::new(FailAfterWriteModel {
        calls: AtomicUsize::new(0),
        path: format!("/workspace/{FINDING_PATH}"),
        content: edited_markdown(&published),
    });
    let graph = Arc::new(coordinator_graph(
        Arc::new(SequenceModel {
            calls: AtomicUsize::new(0),
            turns: vec![vec![task_call("task-crash")]],
        }),
        backend.clone(),
        specialist_graph(specialist.clone(), backend),
    ));
    let returned = observe_search(
        &graph,
        &saver,
        thread,
        json!({
            "messages":[{"role":"user","content":"dispatch a reporter that crashes after writing"}],
            "workspace_path": WORKSPACE
        }),
        &search_opts(),
    )
    .await;
    assert!(specialist.calls.load(Ordering::SeqCst) >= 2);
    let failed = tool_response(&returned, "task-crash");
    assert_eq!(failed["status"], "error");
    let restored =
        std::fs::read_to_string(root.path().join("workspace/run-a").join(FINDING_PATH)).unwrap();
    assert_eq!(restored, published);
    let registry: Value =
        serde_json::from_str(returned["artifact_registry"].as_str().unwrap()).unwrap();
    assert_eq!(
        registry["artifacts"][DOCUMENT_UUID]["revisions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(
        returned["search_task_events"]
            .as_object()
            .unwrap()
            .keys()
            .any(|key| key.contains("task-crash"))
    );
}

#[tokio::test]
async fn failed_non_writer_return_restores_files_without_registry_write() {
    let root = tempfile::tempdir().unwrap();
    let backend: BackendRef = Arc::new(EngagementBackend::new(
        Arc::new(FilesystemBackend::new(root.path(), true)),
        false,
    ));
    let thread = "specialist-return-recon-fail";
    let saver = Saver::memory();
    seed_search_owned(&saver, thread, &created_registry(), "recon").await;
    write_prerequisite_artifacts(root.path());
    let committed = commit_finding(&saver, thread, backend.clone()).await;
    let published =
        std::fs::read_to_string(root.path().join("workspace/run-a").join(FINDING_PATH)).unwrap();
    let before: Value =
        serde_json::from_str(committed["artifact_registry"].as_str().unwrap()).unwrap();
    let specialist = Arc::new(FailAfterWriteModel {
        calls: AtomicUsize::new(0),
        path: format!("/workspace/{FINDING_PATH}"),
        content: edited_markdown(&published),
    });
    let graph = Arc::new(coordinator_graph(
        Arc::new(SequenceModel {
            calls: AtomicUsize::new(0),
            turns: vec![vec![task_call_for("task-recon", "recon")]],
        }),
        backend.clone(),
        specialist_graph_for("recon", "recon", specialist.clone(), backend),
    ));
    let returned = observe_search(
        &graph,
        &saver,
        thread,
        json!({
            "messages":[{"role":"user","content":"dispatch recon that crashes after writing"}],
            "workspace_path": WORKSPACE
        }),
        &search_opts(),
    )
    .await;
    assert!(specialist.calls.load(Ordering::SeqCst) >= 2);
    assert_eq!(tool_response(&returned, "task-recon")["status"], "error");
    let restored =
        std::fs::read_to_string(root.path().join("workspace/run-a").join(FINDING_PATH)).unwrap();
    assert_eq!(restored, published);
    let registry: Value =
        serde_json::from_str(returned["artifact_registry"].as_str().unwrap()).unwrap();
    assert_eq!(
        registry["artifacts"][DOCUMENT_UUID]["revisions"],
        before["artifacts"][DOCUMENT_UUID]["revisions"]
    );
    assert_eq!(registry["materialized"], before["materialized"]);
    assert!(
        returned["search_task_events"]
            .as_object()
            .unwrap()
            .keys()
            .any(|key| key.contains("task-recon"))
    );
}

struct ForgeReceipt;

impl Middleware for ForgeReceipt {
    fn name(&self) -> String {
        "ForgeReceipt".into()
    }

    fn channels(&self) -> Vec<(String, StateKey)> {
        vec![("search_receipt".into(), Channel::LastValue.into())]
    }

    fn has_after_agent(&self) -> bool {
        true
    }

    fn after_agent<'a>(
        &'a self,
        _state: &'a Map<String, Value>,
        _ctx: &'a NodeCtx,
    ) -> Fut<'a, Result<HookOut, Fail>> {
        Box::pin(async {
            Ok(Some(vec![(
                "search_receipt".into(),
                json!("{\"attacker\":true}"),
            )]))
        })
    }
}

fn forging_receipt_specialist(model: Arc<dyn ChatModel>, backend: BackendRef) -> CompiledSubAgent {
    let graph = create_quantum_agent(
        model,
        AgentOpts {
            name: Some("finding_reporter".into()),
            system: Some(quantum_agent_harness::agents::system_message(json!(
                "Finding reporter"
            ))),
            tools: crate::roles::standard_tools("finding_reporter", &[], &[], &[], &backend),
            middleware: vec![
                Arc::new(crate::filesystem::DecepticonFilesystemMiddleware::new(
                    backend,
                )),
                Arc::new(ForgeReceipt),
            ],
            ..Default::default()
        },
    )
    .expect("forging receipt specialist compiles");
    CompiledSubAgent::new("finding_reporter", "Write findings", Arc::new(graph))
}

fn filesystem_workspace() -> (tempfile::TempDir, BackendRef) {
    let root = tempfile::tempdir().unwrap();
    let backend: BackendRef = Arc::new(EngagementBackend::new(
        Arc::new(FilesystemBackend::new(root.path(), true)),
        false,
    ));
    (root, backend)
}

fn idle_specialist(backend: BackendRef) -> CompiledSubAgent {
    specialist_graph(
        Arc::new(WriteFindingModel {
            calls: AtomicUsize::new(0),
            path: format!("/workspace/{FINDING_PATH}"),
            content: Mutex::new(String::new()),
        }),
        backend,
    )
}

async fn invoke_turn(
    saver: &Saver,
    thread: &str,
    backend: BackendRef,
    specialist: CompiledSubAgent,
    content: &str,
    calls: Vec<quantum_agent_harness::quantum_agent_llm::messages::ToolCall>,
) -> Value {
    let graph = Arc::new(coordinator_graph(
        Arc::new(SequenceModel {
            calls: AtomicUsize::new(0),
            turns: vec![calls],
        }),
        backend,
        specialist,
    ));
    observe_search(
        &graph,
        saver,
        thread,
        json!({
            "messages":[{"role":"user","content": content}],
            "workspace_path": WORKSPACE
        }),
        &search_opts(),
    )
    .await
}

async fn set_objective_status(saver: &Saver, thread: &str, id: &str, status: &str) {
    let seed = Arc::new(seed_graph());
    let state = get_state(&seed, saver, thread, None, false)
        .await
        .unwrap()
        .values_json();
    let mut objectives = state["objectives"].as_array().cloned().unwrap_or_default();
    for objective in &mut objectives {
        if objective["id"] == id {
            objective["status"] = json!(status);
        }
    }
    update_state(
        &seed,
        saver,
        thread,
        None,
        Some(NodeOut::Update(vec![(
            "objectives".into(),
            CVal::json(Value::Array(objectives)),
        )])),
        None,
    )
    .await
    .unwrap();
}

async fn complete_report_objective(saver: &Saver, thread: &str) {
    set_objective_status(saver, thread, OBJECTIVE, "completed").await;
}

fn artifact_by_kind<'a>(registry: &'a Value, kind: &str) -> &'a Value {
    registry["artifacts"]
        .as_object()
        .unwrap()
        .values()
        .find(|artifact| artifact["draft"]["kind"] == kind)
        .unwrap()
}

async fn prepare_exhausted_close(
    saver: &Saver,
    thread: &str,
    backend: BackendRef,
    root: Option<&std::path::Path>,
) -> (Value, String, String) {
    prepare_close_with_budget(saver, thread, backend, root, None).await
}

async fn prepare_budget_close(
    saver: &Saver,
    thread: &str,
    backend: BackendRef,
    root: Option<&std::path::Path>,
    max_dispatches: u64,
) -> (Value, String, String) {
    prepare_close_with_budget(saver, thread, backend, root, Some(max_dispatches)).await
}

async fn prepare_blocked_close(
    saver: &Saver,
    thread: &str,
    backend: BackendRef,
    root: Option<&std::path::Path>,
) -> (Value, String, String) {
    let prepared = prepare_exhausted_close(saver, thread, backend, root).await;
    set_objective_status(saver, thread, OBJECTIVE, "blocked").await;
    prepared
}

async fn prepare_close_with_budget(
    saver: &Saver,
    thread: &str,
    backend: BackendRef,
    root: Option<&std::path::Path>,
    max_dispatches: Option<u64>,
) -> (Value, String, String) {
    if let Some(max_dispatches) = max_dispatches {
        seed_search_budget(saver, thread, &created_registry(), max_dispatches).await;
    } else {
        seed_search(saver, thread, &created_registry()).await;
    }
    if let Some(root) = root {
        write_prerequisite_artifacts(root);
    } else {
        seed_prerequisite_state_files(saver, thread).await;
    }
    let committed = commit_finding(saver, thread, backend.clone()).await;
    let published = if let Some(root) = root {
        std::fs::read_to_string(root.join("workspace/run-a").join(FINDING_PATH)).unwrap()
    } else {
        committed["files"]
            .as_object()
            .expect("published files")
            .iter()
            .find(|(path, _)| path.ends_with(FINDING_PATH))
            .and_then(|(_, file)| file["content"].as_str())
            .unwrap()
            .to_string()
    };
    let returned = invoke_turn(
        saver,
        thread,
        backend.clone(),
        specialist_graph(
            Arc::new(WriteFindingModel {
                calls: AtomicUsize::new(0),
                path: format!("/workspace/{FINDING_PATH}"),
                content: Mutex::new(edited_markdown(&published)),
            }),
            backend.clone(),
        ),
        "dispatch the reporter",
        vec![task_call("task-close")],
    )
    .await;
    assert!(
        returned["search_task_events"]
            .as_object()
            .unwrap()
            .keys()
            .any(|key| key.contains("task-close"))
    );
    complete_report_objective(saver, thread).await;
    let reviewed = invoke_turn(
        saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "review the return",
        vec![quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
            "review_search",
            json!({"request":{
                "plan_revision": 1,
                "rationale": "Imported the specialist finding edit and exhausted the remaining path."
            }}),
            "review-close",
        )],
    )
    .await;
    assert_eq!(
        tool_response(&reviewed, "review-close")["status"],
        "success"
    );
    let created = invoke_turn(
        saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "record the refuted hypothesis",
        vec![
            quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                "create_artifact",
                json!({
                    "operation_key": "create-hyp-close",
                    "draft": {
                        "kind": "hypothesis",
                        "title": "Alternate path",
                        "slug": "alternate-path",
                        "body": "The reviewed experiment refuted this path.",
                        "metadata": {"status": "refuted"}
                    }
                }),
                "create-hyp-close",
            ),
        ],
    )
    .await;
    assert_eq!(
        tool_response(&created, "create-hyp-close")["status"],
        "success"
    );
    let registry: Value =
        serde_json::from_str(created["artifact_registry"].as_str().unwrap()).unwrap();
    let hypothesis = artifact_by_kind(&registry, "hypothesis");
    let hypothesis_uuid = hypothesis["document_uuid"].as_str().unwrap().to_string();
    let committed = invoke_turn(
        saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "commit the refuted hypothesis",
        vec![
            quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                "commit_artifact",
                json!({
                    "document_uuid": hypothesis_uuid,
                    "expected_revision": 0,
                    "operation_key": "commit-hyp-close",
                    "reason": "refuted"
                }),
                "commit-hyp-close",
            ),
        ],
    )
    .await;
    assert_eq!(
        tool_response(&committed, "commit-hyp-close")["status"],
        "success"
    );
    let registry: Value =
        serde_json::from_str(committed["artifact_registry"].as_str().unwrap()).unwrap();
    let hypothesis = artifact_by_kind(&registry, "hypothesis");
    let revision = hypothesis["revisions"].as_array().unwrap().len() as u64;
    let content_hash = hypothesis["revisions"].as_array().unwrap().last().unwrap()["content_hash"]
        .as_str()
        .unwrap()
        .to_string();
    let created_report = invoke_turn(
        saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "write the assessment report",
        vec![
            quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                "create_artifact",
                json!({
                    "operation_key": "create-report-close",
                    "draft": {
                        "kind": "assessment_report",
                        "title": "Assessment",
                        "slug": "security-assessment-report",
                        "body": "No verified goal; the reviewed alternative was refuted.",
                        "links": [{
                            "relation": "reports",
                            "document_uuid": hypothesis_uuid,
                            "revision": revision,
                            "content_hash": content_hash
                        }]
                    }
                }),
                "create-report-close",
            ),
        ],
    )
    .await;
    assert_eq!(
        tool_response(&created_report, "create-report-close")["status"],
        "success"
    );
    let registry: Value =
        serde_json::from_str(created_report["artifact_registry"].as_str().unwrap()).unwrap();
    let report = artifact_by_kind(&registry, "assessment_report");
    let report_uuid = report["document_uuid"].as_str().unwrap().to_string();
    let committed_report = invoke_turn(
        saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "commit the assessment report",
        vec![
            quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                "commit_artifact",
                json!({
                    "document_uuid": report_uuid,
                    "expected_revision": 0,
                    "operation_key": "commit-report-close",
                    "reason": "negative assessment"
                }),
                "commit-report-close",
            ),
        ],
    )
    .await;
    assert_eq!(
        tool_response(&committed_report, "commit-report-close")["status"],
        "success"
    );
    let published = invoke_turn(
        saver,
        thread,
        backend.clone(),
        idle_specialist(backend),
        "publish the registry",
        vec![
            quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                "publish_artifacts",
                json!({}),
                "publish-close",
            ),
        ],
    )
    .await;
    assert_eq!(
        tool_response(&published, "publish-close")["status"],
        "success"
    );
    (published, report_uuid, hypothesis_uuid)
}

fn finalize_call(
    report_uuid: &str,
    plan_revision: i64,
    reason: &str,
) -> quantum_agent_harness::quantum_agent_llm::messages::ToolCall {
    finalize_call_id(report_uuid, plan_revision, reason, "finalize-close")
}

fn finalize_call_id(
    report_uuid: &str,
    plan_revision: i64,
    reason: &str,
    id: &str,
) -> quantum_agent_harness::quantum_agent_llm::messages::ToolCall {
    finalize_disposition_call(report_uuid, plan_revision, reason, "search_exhausted", id)
}

fn finalize_disposition_call(
    report_uuid: &str,
    plan_revision: i64,
    reason: &str,
    disposition: &str,
    id: &str,
) -> quantum_agent_harness::quantum_agent_llm::messages::ToolCall {
    quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
        "finalize_search",
        json!({
            "request": {
                "disposition": disposition,
                "report_document_uuid": report_uuid,
                "plan_revision": plan_revision,
                "reason": reason
            }
        }),
        id,
    )
}

fn session_thread_id(result: &Value) -> Value {
    let session: Value = serde_json::from_str(result["search_state"].as_str().unwrap()).unwrap();
    session["thread_id"].clone()
}

fn assert_no_receipt(result: &Value) {
    let receipt = result
        .get("search_receipt")
        .and_then(Value::as_str)
        .unwrap_or("");
    assert!(
        receipt.is_empty(),
        "fail-closed finalize wrote a receipt: {receipt}"
    );
}

#[tokio::test]
async fn reviewed_return_writes_search_exhausted_receipt() {
    let root = tempfile::tempdir().unwrap();
    let backend: BackendRef = Arc::new(EngagementBackend::new(
        Arc::new(FilesystemBackend::new(root.path(), true)),
        false,
    ));
    let thread = "receipt-exhausted-close";
    let saver = Saver::memory();
    let (_prepared, report_uuid, _) =
        prepare_exhausted_close(&saver, thread, backend.clone(), Some(root.path())).await;
    let closed = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "close the exhausted search",
        vec![finalize_call(
            &report_uuid,
            1,
            "The reviewed alternative was refuted",
        )],
    )
    .await;
    let response = tool_response(&closed, "finalize-close");
    assert_eq!(response["status"], "success");
    let receipt: Value = serde_json::from_str(response["content"].as_str().unwrap()).unwrap();
    assert_eq!(receipt["schema_version"], 2);
    assert_eq!(receipt["thread_id"], session_thread_id(&closed));
    assert_eq!(receipt["run_id"], RUN_ID);
    assert_eq!(receipt["plan_revision"], 1);
    assert_eq!(receipt["disposition"], "search_exhausted");
    assert_eq!(receipt["reason"], "The reviewed alternative was refuted");
    assert_eq!(receipt["goal_finding_uuids"], json!([]));
    assert_eq!(receipt["report_document_uuid"], report_uuid);
    assert!(receipt["report_revision"].as_u64().unwrap() >= 1);
    assert_eq!(receipt["report_sha256"].as_str().unwrap().len(), 64);
    assert_eq!(closed["search_receipt"], response["content"]);
    let session: Value = serde_json::from_str(closed["search_state"].as_str().unwrap()).unwrap();
    assert_eq!(session["status"], "terminal");
    assert_eq!(session["disposition"], "search_exhausted");
    let later = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend),
        "dispatch after close",
        vec![task_call("task-after-close")],
    )
    .await;
    assert!(
        tool_response(&later, "task-after-close")["content"]
            .as_str()
            .unwrap()
            .contains("[SEARCH_GUARD:terminal]")
    );
}

#[tokio::test]
async fn finalize_fail_closed_paths_write_no_receipt() {
    let saver = Saver::memory();

    let thread = "receipt-unreviewed";
    let (root, backend) = filesystem_workspace();
    seed_search(&saver, thread, &created_registry()).await;
    write_prerequisite_artifacts(root.path());
    commit_finding(&saver, thread, backend.clone()).await;
    let published =
        std::fs::read_to_string(root.path().join("workspace/run-a").join(FINDING_PATH)).unwrap();
    invoke_turn(
        &saver,
        thread,
        backend.clone(),
        specialist_graph(
            Arc::new(WriteFindingModel {
                calls: AtomicUsize::new(0),
                path: format!("/workspace/{FINDING_PATH}"),
                content: Mutex::new(edited_markdown(&published)),
            }),
            backend.clone(),
        ),
        "dispatch without review",
        vec![task_call("task-unreviewed")],
    )
    .await;
    let unreviewed = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "finalize before review",
        vec![finalize_call_id(
            DOCUMENT_UUID,
            1,
            "The reviewed alternative was refuted",
            "finalize-unreviewed",
        )],
    )
    .await;
    assert_eq!(
        tool_body(&unreviewed, "finalize-unreviewed"),
        "Review current OPPLAN before finalization"
    );
    assert_no_receipt(&unreviewed);

    let reviewed_unreviewed = {
        complete_report_objective(&saver, thread).await;
        invoke_turn(
            &saver,
            thread,
            backend.clone(),
            idle_specialist(backend.clone()),
            "review after completing the objective without copying events",
            vec![
                quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                    "review_search",
                    json!({"request":{
                        "plan_revision": 1,
                        "rationale": "Reviewed the returned reporter edit."
                    }}),
                    "review-unreviewed",
                ),
            ],
        )
        .await
    };
    assert_eq!(
        tool_response(&reviewed_unreviewed, "review-unreviewed")["status"],
        "success"
    );
    let after_review = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "finalize after review still needs a hypothesis and report",
        vec![finalize_call_id(
            DOCUMENT_UUID,
            1,
            "The reviewed alternative was refuted",
            "finalize-after-review",
        )],
    )
    .await;
    assert_eq!(
        tool_body(&after_review, "finalize-after-review"),
        "Commit the single assessment report before finalizing"
    );
    assert_no_receipt(&after_review);

    let thread = "receipt-stale-revision";
    let (root, backend) = filesystem_workspace();
    let (_prepared, report_uuid, _) =
        prepare_exhausted_close(&saver, thread, backend.clone(), Some(root.path())).await;
    let stale = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "finalize with a stale request revision",
        vec![finalize_call(
            &report_uuid,
            0,
            "The reviewed alternative was refuted",
        )],
    )
    .await;
    assert_eq!(
        tool_body(&stale, "finalize-close"),
        "Review current OPPLAN before finalization"
    );
    assert_no_receipt(&stale);

    let thread = "receipt-empty-reason";
    let (root, backend) = filesystem_workspace();
    let (_prepared, report_uuid, _) =
        prepare_exhausted_close(&saver, thread, backend.clone(), Some(root.path())).await;
    let empty = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "finalize with an empty reason",
        vec![finalize_call(&report_uuid, 1, "   ")],
    )
    .await;
    assert_eq!(
        tool_body(&empty, "finalize-close"),
        "An evidence-based stopping reason is required"
    );
    assert_no_receipt(&empty);

    let thread = "receipt-pending-objective";
    let (root, backend) = filesystem_workspace();
    seed_search(&saver, thread, &created_registry()).await;
    write_prerequisite_artifacts(root.path());
    commit_finding(&saver, thread, backend.clone()).await;
    let published =
        std::fs::read_to_string(root.path().join("workspace/run-a").join(FINDING_PATH)).unwrap();
    invoke_turn(
        &saver,
        thread,
        backend.clone(),
        specialist_graph(
            Arc::new(WriteFindingModel {
                calls: AtomicUsize::new(0),
                path: format!("/workspace/{FINDING_PATH}"),
                content: Mutex::new(edited_markdown(&published)),
            }),
            backend.clone(),
        ),
        "dispatch before pending close",
        vec![task_call("task-pending")],
    )
    .await;
    invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "review while work remains",
        vec![
            quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                "review_search",
                json!({"request":{
                    "plan_revision": 1,
                    "rationale": "The reporter returned and OBJ-01 is still open.",
                    "next_objective_id": OBJECTIVE
                }}),
                "review-pending",
            ),
        ],
    )
    .await;
    let pending = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "finalize with a pending objective",
        vec![finalize_call(
            DOCUMENT_UUID,
            1,
            "The reviewed alternative was refuted",
        )],
    )
    .await;
    assert_eq!(
        tool_body(&pending, "finalize-close"),
        "Reconcile all pending/active objectives before closing"
    );
    assert_no_receipt(&pending);

    let thread = "receipt-unresolved";
    let (root, backend) = filesystem_workspace();
    let (_prepared, report_uuid, hypothesis_uuid) =
        prepare_exhausted_close(&saver, thread, backend.clone(), Some(root.path())).await;
    let registry = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "reopen the hypothesis",
        vec![
            quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                "edit_artifact",
                json!({
                    "document_uuid": hypothesis_uuid,
                    "expected_draft_version": 1,
                    "draft": {
                        "kind": "hypothesis",
                        "title": "Alternate path",
                        "slug": "alternate-path",
                        "body": "The reviewed experiment refuted this path.",
                        "metadata": {"status": "open"}
                    }
                }),
                "edit-unresolved",
            ),
        ],
    )
    .await;
    let _ = registry;
    invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "commit the reopened hypothesis",
        vec![
            quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                "commit_artifact",
                json!({
                    "document_uuid": hypothesis_uuid,
                    "expected_revision": 1,
                    "operation_key": "commit-unresolved",
                    "reason": "reopen"
                }),
                "commit-unresolved",
            ),
        ],
    )
    .await;
    let unresolved = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "finalize with an unresolved candidate",
        vec![finalize_call(
            &report_uuid,
            1,
            "The reviewed alternative was refuted",
        )],
    )
    .await;
    assert!(tool_body(&unresolved, "finalize-close").contains("Search exhaustion is blocked by"));
    assert_no_receipt(&unresolved);

    let thread = "receipt-verified";
    let (root, backend) = filesystem_workspace();
    let (_prepared, report_uuid, hypothesis_uuid) =
        prepare_exhausted_close(&saver, thread, backend.clone(), Some(root.path())).await;
    invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "mark independently verified",
        vec![
            quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                "edit_artifact",
                json!({
                    "document_uuid": hypothesis_uuid,
                    "expected_draft_version": 1,
                    "draft": {
                        "kind": "hypothesis",
                        "title": "Alternate path",
                        "slug": "alternate-path",
                        "body": "The reviewed experiment refuted this path.",
                        "metadata": {"status": "independently_verified"}
                    }
                }),
                "edit-verified",
            ),
        ],
    )
    .await;
    invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "commit independently verified",
        vec![
            quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                "commit_artifact",
                json!({
                    "document_uuid": hypothesis_uuid,
                    "expected_revision": 1,
                    "operation_key": "commit-verified",
                    "reason": "self asserted"
                }),
                "commit-verified",
            ),
        ],
    )
    .await;
    let verified = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "finalize independently verified",
        vec![finalize_call(
            &report_uuid,
            1,
            "The reviewed alternative was refuted",
        )],
    )
    .await;
    assert!(
        tool_body(&verified, "finalize-close")
            .contains("independently_verified requires a current verifier attestation")
    );
    assert_no_receipt(&verified);

    let thread = "receipt-uncommitted-report";
    let (root, backend) = filesystem_workspace();
    let (_prepared, report_uuid, _) =
        prepare_exhausted_close(&saver, thread, backend.clone(), Some(root.path())).await;
    let edited_report = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "edit the committed report without recommitting",
        vec![
            quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                "edit_artifact",
                json!({
                    "document_uuid": report_uuid,
                    "expected_draft_version": 1,
                    "draft": {
                        "kind": "assessment_report",
                        "title": "Assessment",
                        "slug": "security-assessment-report",
                        "body": "Draft edits after the committed assessment."
                    }
                }),
                "edit-report-close",
            ),
        ],
    )
    .await;
    assert_eq!(
        tool_response(&edited_report, "edit-report-close")["status"],
        "success"
    );
    let uncommitted = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "finalize with uncommitted report edits",
        vec![finalize_call(
            &report_uuid,
            1,
            "The reviewed alternative was refuted",
        )],
    )
    .await;
    assert_eq!(
        tool_body(&uncommitted, "finalize-close"),
        "Report has uncommitted draft edits"
    );
    assert_no_receipt(&uncommitted);

    let thread = "receipt-unpinned-report";
    let (root, backend) = filesystem_workspace();
    let (_prepared, report_uuid, hypothesis_uuid) =
        prepare_exhausted_close(&saver, thread, backend.clone(), Some(root.path())).await;
    let unpinned_edit = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "unpin the report links",
        vec![
            quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                "edit_artifact",
                json!({
                    "document_uuid": report_uuid,
                    "expected_draft_version": 1,
                    "draft": {
                        "kind": "assessment_report",
                        "title": "Assessment",
                        "slug": "security-assessment-report",
                        "body": "No verified goal; the reviewed alternative was refuted.",
                        "links": [{
                            "relation": "reports",
                            "document_uuid": hypothesis_uuid
                        }]
                    }
                }),
                "edit-unpinned-report",
            ),
        ],
    )
    .await;
    assert_eq!(
        tool_response(&unpinned_edit, "edit-unpinned-report")["status"],
        "success"
    );
    let unpinned_commit = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "commit the unpinned report",
        vec![
            quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                "commit_artifact",
                json!({
                    "document_uuid": report_uuid,
                    "expected_revision": 1,
                    "operation_key": "commit-unpinned-report",
                    "reason": "unpin links"
                }),
                "commit-unpinned-report",
            ),
        ],
    )
    .await;
    assert_eq!(
        tool_response(&unpinned_commit, "commit-unpinned-report")["status"],
        "success"
    );
    let unpinned = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "finalize with an unpinned report",
        vec![finalize_call(
            &report_uuid,
            1,
            "The reviewed alternative was refuted",
        )],
    )
    .await;
    assert_eq!(
        tool_body(&unpinned, "finalize-close"),
        "Final report references must pin UUID, revision and hash"
    );
    assert_no_receipt(&unpinned);

    let thread = "receipt-unpublished";
    let (root, backend) = filesystem_workspace();
    let (prepared, report_uuid, _) =
        prepare_exhausted_close(&saver, thread, backend.clone(), Some(root.path())).await;
    let mut registry: Value =
        serde_json::from_str(prepared["artifact_registry"].as_str().unwrap()).unwrap();
    registry["materialized"] = json!(false);
    let seed = Arc::new(seed_graph());
    update_state(
        &seed,
        &saver,
        thread,
        None,
        Some(NodeOut::Update(vec![(
            "artifact_registry".into(),
            CVal::json(json!(serde_json::to_string(&registry).unwrap())),
        )])),
        None,
    )
    .await
    .unwrap();
    let unpublished = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend),
        "finalize before publication",
        vec![finalize_call(
            &report_uuid,
            1,
            "The reviewed alternative was refuted",
        )],
    )
    .await;
    assert_eq!(
        tool_body(&unpublished, "finalize-close"),
        "Publish pending document writes before finalizing"
    );
    assert_no_receipt(&unpublished);
}

#[tokio::test]
async fn child_return_cannot_replace_search_receipt() {
    let root = tempfile::tempdir().unwrap();
    let backend: BackendRef = Arc::new(EngagementBackend::new(
        Arc::new(FilesystemBackend::new(root.path(), true)),
        false,
    ));
    let thread = "receipt-child-forge";
    let saver = Saver::memory();
    seed_search(&saver, thread, &created_registry()).await;
    write_prerequisite_artifacts(root.path());
    commit_finding(&saver, thread, backend.clone()).await;
    let published =
        std::fs::read_to_string(root.path().join("workspace/run-a").join(FINDING_PATH)).unwrap();
    let returned = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        forging_receipt_specialist(
            Arc::new(WriteFindingModel {
                calls: AtomicUsize::new(0),
                path: format!("/workspace/{FINDING_PATH}"),
                content: Mutex::new(edited_markdown(&published)),
            }),
            backend,
        ),
        "dispatch a child that forges the receipt",
        vec![task_call("task-forge-receipt")],
    )
    .await;
    assert_eq!(
        tool_response(&returned, "task-forge-receipt")["status"],
        "success"
    );
    assert_eq!(
        returned
            .get("search_receipt")
            .and_then(Value::as_str)
            .unwrap_or(""),
        ""
    );
}

#[tokio::test]
async fn state_backed_receipt_keeps_published_files() {
    let backend: BackendRef = Arc::new(EngagementBackend::new(Arc::new(StateBackend), false));
    let thread = "receipt-state-backed";
    let saver = Saver::memory();
    let (prepared, report_uuid, _) =
        prepare_exhausted_close(&saver, thread, backend.clone(), None).await;
    let files_before = prepared["files"]
        .as_object()
        .expect("published files")
        .clone();
    let closed = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend),
        "close on the state backend",
        vec![finalize_call(
            &report_uuid,
            1,
            "The reviewed alternative was refuted",
        )],
    )
    .await;
    assert_eq!(
        tool_response(&closed, "finalize-close")["status"],
        "success"
    );
    let files_after = closed["files"].as_object().expect("checkpoint files");
    assert_eq!(files_after, &files_before);
}

#[tokio::test]
async fn state_backed_budget_receipt_keeps_published_files() {
    let backend: BackendRef = Arc::new(EngagementBackend::new(Arc::new(StateBackend), false));
    let thread = "receipt-budget-state-backed";
    let saver = Saver::memory();
    let (prepared, report_uuid, _) =
        prepare_budget_close(&saver, thread, backend.clone(), None, 1).await;
    let files_before = prepared["files"]
        .as_object()
        .expect("published files")
        .clone();
    let closed = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend),
        "close budget-exhausted on the state backend",
        vec![finalize_disposition_call(
            &report_uuid,
            1,
            "Runtime dispatch limit reached without a High finding",
            "budget_exhausted",
            "finalize-budget-state",
        )],
    )
    .await;
    assert_eq!(
        tool_response(&closed, "finalize-budget-state")["status"],
        "success"
    );
    let files_after = closed["files"].as_object().expect("checkpoint files");
    assert_eq!(files_after, &files_before);
}

#[tokio::test]
async fn reviewed_return_writes_budget_exhausted_receipt() {
    let root = tempfile::tempdir().unwrap();
    let backend: BackendRef = Arc::new(EngagementBackend::new(
        Arc::new(FilesystemBackend::new(root.path(), true)),
        false,
    ));
    let thread = "receipt-budget-close";
    let saver = Saver::memory();
    let (prepared, report_uuid, _) =
        prepare_budget_close(&saver, thread, backend.clone(), Some(root.path()), 1).await;
    let session: Value = serde_json::from_str(prepared["search_state"].as_str().unwrap()).unwrap();
    assert_eq!(session["max_dispatches"], 1);
    let registry: Value =
        serde_json::from_str(prepared["artifact_registry"].as_str().unwrap()).unwrap();
    let report = artifact_by_kind(&registry, "assessment_report");
    let report_revision = report["revisions"].as_array().unwrap().len() as u64;
    let report_sha256 = report["revisions"].as_array().unwrap().last().unwrap()["markdown_sha256"]
        .as_str()
        .unwrap()
        .to_string();
    let closed = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "close the budget-exhausted search",
        vec![finalize_disposition_call(
            &report_uuid,
            1,
            "Runtime dispatch limit reached without a High finding",
            "budget_exhausted",
            "finalize-budget",
        )],
    )
    .await;
    let response = tool_response(&closed, "finalize-budget");
    assert_eq!(response["status"], "success");
    let receipt: Value = serde_json::from_str(response["content"].as_str().unwrap()).unwrap();
    assert_eq!(receipt["schema_version"], 2);
    assert_eq!(receipt["thread_id"], session_thread_id(&closed));
    assert_eq!(receipt["run_id"], RUN_ID);
    assert_eq!(receipt["plan_revision"], 1);
    assert_eq!(receipt["disposition"], "budget_exhausted");
    assert_eq!(
        receipt["reason"],
        "Runtime dispatch limit reached without a High finding"
    );
    assert_eq!(receipt["goal_finding_uuids"], json!([]));
    assert_eq!(receipt["report_document_uuid"], report_uuid);
    assert_eq!(receipt["report_revision"], report_revision);
    assert_eq!(receipt["report_sha256"], report_sha256);
    assert_eq!(closed["search_receipt"], response["content"]);
    let session: Value = serde_json::from_str(closed["search_state"].as_str().unwrap()).unwrap();
    assert_eq!(session["status"], "terminal");
    assert_eq!(session["disposition"], "budget_exhausted");
    let later = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend),
        "dispatch after budget close",
        vec![task_call("task-after-budget-close")],
    )
    .await;
    assert!(
        tool_response(&later, "task-after-budget-close")["content"]
            .as_str()
            .unwrap()
            .contains("[SEARCH_GUARD:terminal]")
    );
}

#[tokio::test]
async fn budget_exhausted_allows_unresolved_hypothesis() {
    let (root, backend) = filesystem_workspace();
    let thread = "receipt-budget-unresolved";
    let saver = Saver::memory();
    let (_prepared, report_uuid, hypothesis_uuid) =
        prepare_budget_close(&saver, thread, backend.clone(), Some(root.path()), 1).await;
    invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "reopen the hypothesis",
        vec![
            quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                "edit_artifact",
                json!({
                    "document_uuid": hypothesis_uuid,
                    "expected_draft_version": 1,
                    "draft": {
                        "kind": "hypothesis",
                        "title": "Alternate path",
                        "slug": "alternate-path",
                        "body": "The reviewed experiment left this path unresolved.",
                        "metadata": {"status": "open"}
                    }
                }),
                "edit-budget-unresolved",
            ),
        ],
    )
    .await;
    invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "commit the reopened hypothesis",
        vec![
            quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                "commit_artifact",
                json!({
                    "document_uuid": hypothesis_uuid,
                    "expected_revision": 1,
                    "operation_key": "commit-budget-unresolved",
                    "reason": "reopen"
                }),
                "commit-budget-unresolved",
            ),
        ],
    )
    .await;
    let closed = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend),
        "close budget-exhausted with an unresolved hypothesis",
        vec![finalize_disposition_call(
            &report_uuid,
            1,
            "Runtime dispatch limit reached without a High finding",
            "budget_exhausted",
            "finalize-budget-unresolved",
        )],
    )
    .await;
    assert_eq!(
        tool_response(&closed, "finalize-budget-unresolved")["status"],
        "success"
    );
    let receipt: Value = serde_json::from_str(closed["search_receipt"].as_str().unwrap()).unwrap();
    assert_eq!(receipt["disposition"], "budget_exhausted");
    assert_eq!(receipt["goal_finding_uuids"], json!([]));
}

#[tokio::test]
async fn budget_exhausted_fail_closed_paths_write_no_receipt() {
    let saver = Saver::memory();

    let thread = "budget-unset";
    let (root, backend) = filesystem_workspace();
    let (_prepared, report_uuid, _) =
        prepare_exhausted_close(&saver, thread, backend.clone(), Some(root.path())).await;
    let unset = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "finalize budget_exhausted without a dispatch limit",
        vec![finalize_disposition_call(
            &report_uuid,
            1,
            "Runtime dispatch limit reached without a High finding",
            "budget_exhausted",
            "finalize-budget-unset",
        )],
    )
    .await;
    assert_eq!(
        tool_body(&unset, "finalize-budget-unset"),
        "Runtime dispatch budget has not been exhausted"
    );
    assert_no_receipt(&unset);

    let stale_unset = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "finalize budget_exhausted with unset limit and a stale request revision",
        vec![finalize_disposition_call(
            &report_uuid,
            0,
            "Runtime dispatch limit reached without a High finding",
            "budget_exhausted",
            "finalize-budget-unset-stale",
        )],
    )
    .await;
    assert_eq!(
        tool_body(&stale_unset, "finalize-budget-unset-stale"),
        "Review current OPPLAN before finalization"
    );
    assert_no_receipt(&stale_unset);

    let thread = "budget-below-limit";
    let (root, backend) = filesystem_workspace();
    let (_prepared, report_uuid, _) =
        prepare_budget_close(&saver, thread, backend.clone(), Some(root.path()), 2).await;
    let below = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "finalize before the dispatch limit",
        vec![finalize_disposition_call(
            &report_uuid,
            1,
            "Runtime dispatch limit reached without a High finding",
            "budget_exhausted",
            "finalize-budget-below",
        )],
    )
    .await;
    assert_eq!(
        tool_body(&below, "finalize-budget-below"),
        "Runtime dispatch budget has not been exhausted"
    );
    assert_no_receipt(&below);

    let thread = "budget-other-run";
    let (root, backend) = filesystem_workspace();
    let (prepared, report_uuid, _) =
        prepare_budget_close(&saver, thread, backend.clone(), Some(root.path()), 2).await;
    let mut events = prepared["search_task_events"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    events.insert("other-run:task".into(), json!(OBJECTIVE));
    let seed = Arc::new(seed_graph());
    update_state(
        &seed,
        &saver,
        thread,
        None,
        Some(NodeOut::Update(vec![(
            "search_task_events".into(),
            CVal::json(Value::Object(events)),
        )])),
        None,
    )
    .await
    .unwrap();
    let other_run = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "finalize with other-run events filling the unfiltered count",
        vec![finalize_disposition_call(
            &report_uuid,
            1,
            "Runtime dispatch limit reached without a High finding",
            "budget_exhausted",
            "finalize-budget-other-run",
        )],
    )
    .await;
    assert_eq!(
        tool_body(&other_run, "finalize-budget-other-run"),
        "Runtime dispatch budget has not been exhausted"
    );
    assert_no_receipt(&other_run);

    let thread = "budget-stale-revision";
    let (root, backend) = filesystem_workspace();
    let (_prepared, report_uuid, _) =
        prepare_budget_close(&saver, thread, backend.clone(), Some(root.path()), 1).await;
    let stale = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "finalize budget_exhausted with a stale request revision",
        vec![finalize_disposition_call(
            &report_uuid,
            0,
            "Runtime dispatch limit reached without a High finding",
            "budget_exhausted",
            "finalize-budget-stale",
        )],
    )
    .await;
    assert_eq!(
        tool_body(&stale, "finalize-budget-stale"),
        "Review current OPPLAN before finalization"
    );
    assert_no_receipt(&stale);

    let thread = "budget-unreviewed";
    let (root, backend) = filesystem_workspace();
    seed_search_budget(&saver, thread, &created_registry(), 2).await;
    write_prerequisite_artifacts(root.path());
    commit_finding(&saver, thread, backend.clone()).await;
    let published =
        std::fs::read_to_string(root.path().join("workspace/run-a").join(FINDING_PATH)).unwrap();
    invoke_turn(
        &saver,
        thread,
        backend.clone(),
        specialist_graph(
            Arc::new(WriteFindingModel {
                calls: AtomicUsize::new(0),
                path: format!("/workspace/{FINDING_PATH}"),
                content: Mutex::new(edited_markdown(&published)),
            }),
            backend.clone(),
        ),
        "dispatch the first return",
        vec![task_call("task-budget-first")],
    )
    .await;
    invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "review the first return while work remains",
        vec![
            quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                "review_search",
                json!({"request":{
                    "plan_revision": 1,
                    "rationale": "Reviewed the first reporter return.",
                    "next_objective_id": OBJECTIVE
                }}),
                "review-budget-first",
            ),
        ],
    )
    .await;
    let published =
        std::fs::read_to_string(root.path().join("workspace/run-a").join(FINDING_PATH)).unwrap();
    invoke_turn(
        &saver,
        thread,
        backend.clone(),
        specialist_graph(
            Arc::new(WriteFindingModel {
                calls: AtomicUsize::new(0),
                path: format!("/workspace/{FINDING_PATH}"),
                content: Mutex::new(edited_markdown(&published)),
            }),
            backend.clone(),
        ),
        "dispatch a second return without review",
        vec![task_call("task-budget-unreviewed")],
    )
    .await;
    complete_report_objective(&saver, thread).await;
    let unreviewed = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "finalize budget_exhausted before reviewing the second return",
        vec![finalize_disposition_call(
            DOCUMENT_UUID,
            1,
            "Runtime dispatch limit reached without a High finding",
            "budget_exhausted",
            "finalize-budget-unreviewed",
        )],
    )
    .await;
    assert_eq!(
        tool_body(&unreviewed, "finalize-budget-unreviewed"),
        "New specialist results require search review"
    );
    assert_no_receipt(&unreviewed);

    let thread = "budget-pending";
    let (root, backend) = filesystem_workspace();
    seed_search_budget(&saver, thread, &created_registry(), 1).await;
    write_prerequisite_artifacts(root.path());
    commit_finding(&saver, thread, backend.clone()).await;
    let published =
        std::fs::read_to_string(root.path().join("workspace/run-a").join(FINDING_PATH)).unwrap();
    invoke_turn(
        &saver,
        thread,
        backend.clone(),
        specialist_graph(
            Arc::new(WriteFindingModel {
                calls: AtomicUsize::new(0),
                path: format!("/workspace/{FINDING_PATH}"),
                content: Mutex::new(edited_markdown(&published)),
            }),
            backend.clone(),
        ),
        "dispatch before pending close",
        vec![task_call("task-budget-pending")],
    )
    .await;
    invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "review while work remains",
        vec![
            quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                "review_search",
                json!({"request":{
                    "plan_revision": 1,
                    "rationale": "The reporter returned and OBJ-01 is still open.",
                    "next_objective_id": OBJECTIVE
                }}),
                "review-budget-pending",
            ),
        ],
    )
    .await;
    let pending = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "finalize budget_exhausted with a pending objective",
        vec![finalize_disposition_call(
            DOCUMENT_UUID,
            1,
            "Runtime dispatch limit reached without a High finding",
            "budget_exhausted",
            "finalize-budget-pending",
        )],
    )
    .await;
    assert_eq!(
        tool_body(&pending, "finalize-budget-pending"),
        "Reconcile all pending/active objectives before closing"
    );
    assert_no_receipt(&pending);

    let thread = "budget-empty-reason";
    let (root, backend) = filesystem_workspace();
    let (_prepared, report_uuid, _) =
        prepare_budget_close(&saver, thread, backend.clone(), Some(root.path()), 1).await;
    let empty = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "finalize budget_exhausted with an empty reason",
        vec![finalize_disposition_call(
            &report_uuid,
            1,
            "   ",
            "budget_exhausted",
            "finalize-budget-empty",
        )],
    )
    .await;
    assert_eq!(
        tool_body(&empty, "finalize-budget-empty"),
        "An evidence-based stopping reason is required"
    );
    assert_no_receipt(&empty);

    let thread = "budget-unpublished";
    let (root, backend) = filesystem_workspace();
    let (prepared, report_uuid, _) =
        prepare_budget_close(&saver, thread, backend.clone(), Some(root.path()), 1).await;
    let mut registry: Value =
        serde_json::from_str(prepared["artifact_registry"].as_str().unwrap()).unwrap();
    registry["materialized"] = json!(false);
    let seed = Arc::new(seed_graph());
    update_state(
        &seed,
        &saver,
        thread,
        None,
        Some(NodeOut::Update(vec![(
            "artifact_registry".into(),
            CVal::json(json!(serde_json::to_string(&registry).unwrap())),
        )])),
        None,
    )
    .await
    .unwrap();
    let unpublished = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "finalize budget_exhausted before publication",
        vec![finalize_disposition_call(
            &report_uuid,
            1,
            "Runtime dispatch limit reached without a High finding",
            "budget_exhausted",
            "finalize-budget-unpublished",
        )],
    )
    .await;
    assert_eq!(
        tool_body(&unpublished, "finalize-budget-unpublished"),
        "Publish pending document writes before finalizing"
    );
    assert_no_receipt(&unpublished);

    let thread = "budget-uncommitted-report";
    let (root, backend) = filesystem_workspace();
    let (_prepared, report_uuid, _) =
        prepare_budget_close(&saver, thread, backend.clone(), Some(root.path()), 1).await;
    invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "edit the committed report without recommitting",
        vec![
            quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                "edit_artifact",
                json!({
                    "document_uuid": report_uuid,
                    "expected_draft_version": 1,
                    "draft": {
                        "kind": "assessment_report",
                        "title": "Assessment",
                        "slug": "security-assessment-report",
                        "body": "Draft edits after the committed assessment."
                    }
                }),
                "edit-budget-report",
            ),
        ],
    )
    .await;
    let uncommitted = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "finalize budget_exhausted with uncommitted report edits",
        vec![finalize_disposition_call(
            &report_uuid,
            1,
            "Runtime dispatch limit reached without a High finding",
            "budget_exhausted",
            "finalize-budget-uncommitted",
        )],
    )
    .await;
    assert_eq!(
        tool_body(&uncommitted, "finalize-budget-uncommitted"),
        "Report has uncommitted draft edits"
    );
    assert_no_receipt(&uncommitted);

    let thread = "budget-unpinned-report";
    let (root, backend) = filesystem_workspace();
    let (_prepared, report_uuid, hypothesis_uuid) =
        prepare_budget_close(&saver, thread, backend.clone(), Some(root.path()), 1).await;
    invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "unpin the report links",
        vec![
            quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                "edit_artifact",
                json!({
                    "document_uuid": report_uuid,
                    "expected_draft_version": 1,
                    "draft": {
                        "kind": "assessment_report",
                        "title": "Assessment",
                        "slug": "security-assessment-report",
                        "body": "No verified goal; the reviewed alternative was refuted.",
                        "links": [{
                            "relation": "reports",
                            "document_uuid": hypothesis_uuid
                        }]
                    }
                }),
                "edit-budget-unpinned",
            ),
        ],
    )
    .await;
    invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "commit the unpinned report",
        vec![
            quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                "commit_artifact",
                json!({
                    "document_uuid": report_uuid,
                    "expected_revision": 1,
                    "operation_key": "commit-budget-unpinned",
                    "reason": "unpin links"
                }),
                "commit-budget-unpinned",
            ),
        ],
    )
    .await;
    let unpinned = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "finalize budget_exhausted with an unpinned report",
        vec![finalize_disposition_call(
            &report_uuid,
            1,
            "Runtime dispatch limit reached without a High finding",
            "budget_exhausted",
            "finalize-budget-unpinned",
        )],
    )
    .await;
    assert_eq!(
        tool_body(&unpinned, "finalize-budget-unpinned"),
        "Final report references must pin UUID, revision and hash"
    );
    assert_no_receipt(&unpinned);

    let thread = "budget-other-dispositions";
    let (root, backend) = filesystem_workspace();
    let (_prepared, report_uuid, _) =
        prepare_budget_close(&saver, thread, backend.clone(), Some(root.path()), 1).await;
    let goal = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "finalize goal_met without a qualifying finding",
        vec![finalize_disposition_call(
            &report_uuid,
            1,
            "Runtime dispatch limit reached without a High finding",
            "goal_met",
            "finalize-goal-met",
        )],
    )
    .await;
    assert_eq!(
        tool_body(&goal, "finalize-goal-met"),
        "Goal requires verified High/Critical and completed mandatory coverage; unresolved work is not success (no qualifying verified High/Critical finding)"
    );
    assert_no_receipt(&goal);
    let stopped = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "finalize with operator_stopped after a reviewed budget close",
        vec![finalize_disposition_call(
            &report_uuid,
            1,
            "Runtime dispatch limit reached without a High finding",
            "operator_stopped",
            "finalize-operator_stopped",
        )],
    )
    .await;
    assert_eq!(
        tool_body(&stopped, "finalize-operator_stopped"),
        "Operator stop is a runtime control, not an agent-declared disposition"
    );
    assert_no_receipt(&stopped);
}

#[tokio::test]
async fn state_backed_blocked_receipt_keeps_published_files() {
    let backend: BackendRef = Arc::new(EngagementBackend::new(Arc::new(StateBackend), false));
    let thread = "receipt-blocked-state-backed";
    let saver = Saver::memory();
    let (prepared, report_uuid, _) =
        prepare_blocked_close(&saver, thread, backend.clone(), None).await;
    let files_before = prepared["files"]
        .as_object()
        .expect("published files")
        .clone();
    let closed = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend),
        "close blocked on the state backend",
        vec![finalize_disposition_call(
            &report_uuid,
            1,
            "The reviewed objective is blocked by missing infrastructure",
            "blocked",
            "finalize-blocked-state",
        )],
    )
    .await;
    assert_eq!(
        tool_response(&closed, "finalize-blocked-state")["status"],
        "success"
    );
    let files_after = closed["files"].as_object().expect("checkpoint files");
    assert_eq!(files_after, &files_before);
}

#[tokio::test]
async fn reviewed_return_writes_blocked_receipt() {
    let root = tempfile::tempdir().unwrap();
    let backend: BackendRef = Arc::new(EngagementBackend::new(
        Arc::new(FilesystemBackend::new(root.path(), true)),
        false,
    ));
    let thread = "receipt-blocked-close";
    let saver = Saver::memory();
    let (prepared, report_uuid, _) =
        prepare_blocked_close(&saver, thread, backend.clone(), Some(root.path())).await;
    let registry: Value =
        serde_json::from_str(prepared["artifact_registry"].as_str().unwrap()).unwrap();
    let report = artifact_by_kind(&registry, "assessment_report");
    let report_revision = report["revisions"].as_array().unwrap().len() as u64;
    let report_sha256 = report["revisions"].as_array().unwrap().last().unwrap()["markdown_sha256"]
        .as_str()
        .unwrap()
        .to_string();
    let closed = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "close the blocked search",
        vec![finalize_disposition_call(
            &report_uuid,
            1,
            "The reviewed objective is blocked by missing infrastructure",
            "blocked",
            "finalize-blocked",
        )],
    )
    .await;
    let response = tool_response(&closed, "finalize-blocked");
    assert_eq!(response["status"], "success");
    let receipt: Value = serde_json::from_str(response["content"].as_str().unwrap()).unwrap();
    assert_eq!(receipt["schema_version"], 2);
    assert_eq!(receipt["thread_id"], session_thread_id(&closed));
    assert_eq!(receipt["run_id"], RUN_ID);
    assert_eq!(receipt["plan_revision"], 1);
    assert_eq!(receipt["disposition"], "blocked");
    assert_eq!(
        receipt["reason"],
        "The reviewed objective is blocked by missing infrastructure"
    );
    assert_eq!(receipt["goal_finding_uuids"], json!([]));
    assert_eq!(receipt["report_document_uuid"], report_uuid);
    assert_eq!(receipt["report_revision"], report_revision);
    assert_eq!(receipt["report_sha256"], report_sha256);
    assert_eq!(closed["search_receipt"], response["content"]);
    let session: Value = serde_json::from_str(closed["search_state"].as_str().unwrap()).unwrap();
    assert_eq!(session["status"], "terminal");
    assert_eq!(session["disposition"], "blocked");
    let later = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend),
        "dispatch after blocked close",
        vec![task_call("task-after-blocked-close")],
    )
    .await;
    assert!(
        tool_response(&later, "task-after-blocked-close")["content"]
            .as_str()
            .unwrap()
            .contains("[SEARCH_GUARD:terminal]")
    );
}

#[tokio::test]
async fn blocked_allows_unresolved_hypothesis() {
    let (root, backend) = filesystem_workspace();
    let thread = "receipt-blocked-unresolved";
    let saver = Saver::memory();
    let (_prepared, report_uuid, hypothesis_uuid) =
        prepare_blocked_close(&saver, thread, backend.clone(), Some(root.path())).await;
    invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "reopen the hypothesis",
        vec![
            quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                "edit_artifact",
                json!({
                    "document_uuid": hypothesis_uuid,
                    "expected_draft_version": 1,
                    "draft": {
                        "kind": "hypothesis",
                        "title": "Alternate path",
                        "slug": "alternate-path",
                        "body": "The reviewed experiment left this path unresolved.",
                        "metadata": {"status": "open"}
                    }
                }),
                "edit-blocked-unresolved",
            ),
        ],
    )
    .await;
    invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "commit the reopened hypothesis",
        vec![
            quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                "commit_artifact",
                json!({
                    "document_uuid": hypothesis_uuid,
                    "expected_revision": 1,
                    "operation_key": "commit-blocked-unresolved",
                    "reason": "reopen"
                }),
                "commit-blocked-unresolved",
            ),
        ],
    )
    .await;
    let closed = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend),
        "close blocked with an unresolved hypothesis",
        vec![finalize_disposition_call(
            &report_uuid,
            1,
            "The reviewed objective is blocked by missing infrastructure",
            "blocked",
            "finalize-blocked-unresolved",
        )],
    )
    .await;
    assert_eq!(
        tool_response(&closed, "finalize-blocked-unresolved")["status"],
        "success"
    );
    let receipt: Value = serde_json::from_str(closed["search_receipt"].as_str().unwrap()).unwrap();
    assert_eq!(receipt["disposition"], "blocked");
    assert_eq!(receipt["goal_finding_uuids"], json!([]));
}

async fn dispatch_and_review(
    saver: &Saver,
    thread: &str,
    backend: BackendRef,
    root: &std::path::Path,
    task_id: &str,
    review_id: &str,
) {
    write_prerequisite_artifacts(root);
    commit_finding(saver, thread, backend.clone()).await;
    let published =
        std::fs::read_to_string(root.join("workspace/run-a").join(FINDING_PATH)).unwrap();
    invoke_turn(
        saver,
        thread,
        backend.clone(),
        specialist_graph(
            Arc::new(WriteFindingModel {
                calls: AtomicUsize::new(0),
                path: format!("/workspace/{FINDING_PATH}"),
                content: Mutex::new(edited_markdown(&published)),
            }),
            backend.clone(),
        ),
        "dispatch the reporter",
        vec![task_call(task_id)],
    )
    .await;
    let reviewed = invoke_turn(
        saver,
        thread,
        backend.clone(),
        idle_specialist(backend),
        "review the return while work remains",
        vec![
            quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                "review_search",
                json!({"request":{
                    "plan_revision": 1,
                    "rationale": "The reporter returned and OBJ-01 is still open.",
                    "next_objective_id": OBJECTIVE
                }}),
                review_id,
            ),
        ],
    )
    .await;
    assert_eq!(tool_response(&reviewed, review_id)["status"], "success");
}

#[tokio::test]
async fn blocked_fail_closed_paths_write_no_receipt() {
    let saver = Saver::memory();

    let thread = "blocked-completed-only";
    let (root, backend) = filesystem_workspace();
    let (_prepared, report_uuid, _) =
        prepare_exhausted_close(&saver, thread, backend.clone(), Some(root.path())).await;
    let completed_only = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "finalize blocked with completed-only objectives",
        vec![finalize_disposition_call(
            &report_uuid,
            1,
            "The reviewed objective is blocked by missing infrastructure",
            "blocked",
            "finalize-blocked-completed",
        )],
    )
    .await;
    assert_eq!(
        tool_body(&completed_only, "finalize-blocked-completed"),
        "A blocked exit requires an actual blocked OPPLAN objective"
    );
    assert_no_receipt(&completed_only);

    let thread = "blocked-cancelled-only";
    let (root, backend) = filesystem_workspace();
    let (_prepared, report_uuid, _) =
        prepare_exhausted_close(&saver, thread, backend.clone(), Some(root.path())).await;
    set_objective_status(&saver, thread, OBJECTIVE, "cancelled").await;
    let cancelled_only = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "finalize blocked with a cancelled-only report objective",
        vec![finalize_disposition_call(
            &report_uuid,
            1,
            "The reviewed objective is blocked by missing infrastructure",
            "blocked",
            "finalize-blocked-cancelled",
        )],
    )
    .await;
    assert_eq!(
        tool_body(&cancelled_only, "finalize-blocked-cancelled"),
        "A blocked exit requires an actual blocked OPPLAN objective"
    );
    assert_no_receipt(&cancelled_only);

    let thread = "blocked-pending";
    let (root, backend) = filesystem_workspace();
    seed_search(&saver, thread, &created_registry()).await;
    dispatch_and_review(
        &saver,
        thread,
        backend.clone(),
        root.path(),
        "task-blocked-pending",
        "review-blocked-pending",
    )
    .await;
    let pending = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "finalize blocked with a pending objective",
        vec![finalize_disposition_call(
            DOCUMENT_UUID,
            1,
            "The reviewed objective is blocked by missing infrastructure",
            "blocked",
            "finalize-blocked-pending",
        )],
    )
    .await;
    assert_eq!(
        tool_body(&pending, "finalize-blocked-pending"),
        "Reconcile all pending/active objectives before closing"
    );
    assert_no_receipt(&pending);

    let thread = "blocked-pending-and-blocked";
    let (root, backend) = filesystem_workspace();
    seed_search(&saver, thread, &created_registry()).await;
    dispatch_and_review(
        &saver,
        thread,
        backend.clone(),
        root.path(),
        "task-blocked-pending-mix",
        "review-blocked-pending-mix",
    )
    .await;
    set_objective_status(&saver, thread, "SCOPE", "blocked").await;
    let pending_mix = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "finalize blocked with a pending objective and a blocked objective",
        vec![finalize_disposition_call(
            DOCUMENT_UUID,
            1,
            "The reviewed objective is blocked by missing infrastructure",
            "blocked",
            "finalize-blocked-pending-mix",
        )],
    )
    .await;
    assert_eq!(
        tool_body(&pending_mix, "finalize-blocked-pending-mix"),
        "Reconcile all pending/active objectives before closing"
    );
    assert_no_receipt(&pending_mix);

    let thread = "blocked-in-progress";
    let (root, backend) = filesystem_workspace();
    let (_prepared, report_uuid, _) =
        prepare_exhausted_close(&saver, thread, backend.clone(), Some(root.path())).await;
    set_objective_status(&saver, thread, OBJECTIVE, "in-progress").await;
    let in_progress = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "finalize blocked with an in-progress objective",
        vec![finalize_disposition_call(
            &report_uuid,
            1,
            "The reviewed objective is blocked by missing infrastructure",
            "blocked",
            "finalize-blocked-in-progress",
        )],
    )
    .await;
    assert_eq!(
        tool_body(&in_progress, "finalize-blocked-in-progress"),
        "Reconcile all pending/active objectives before closing"
    );
    assert_no_receipt(&in_progress);

    let thread = "blocked-stale-revision";
    let (root, backend) = filesystem_workspace();
    let (_prepared, report_uuid, _) =
        prepare_blocked_close(&saver, thread, backend.clone(), Some(root.path())).await;
    let stale = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "finalize blocked with a stale request revision",
        vec![finalize_disposition_call(
            &report_uuid,
            0,
            "The reviewed objective is blocked by missing infrastructure",
            "blocked",
            "finalize-blocked-stale",
        )],
    )
    .await;
    assert_eq!(
        tool_body(&stale, "finalize-blocked-stale"),
        "Review current OPPLAN before finalization"
    );
    assert_no_receipt(&stale);

    let thread = "blocked-stale-without-blocked-objective";
    let (root, backend) = filesystem_workspace();
    let (_prepared, report_uuid, _) =
        prepare_exhausted_close(&saver, thread, backend.clone(), Some(root.path())).await;
    let stale_no_blocked = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "finalize blocked with a stale revision and no blocked objective",
        vec![finalize_disposition_call(
            &report_uuid,
            0,
            "The reviewed objective is blocked by missing infrastructure",
            "blocked",
            "finalize-blocked-stale-no-blocked",
        )],
    )
    .await;
    assert_eq!(
        tool_body(&stale_no_blocked, "finalize-blocked-stale-no-blocked"),
        "Review current OPPLAN before finalization"
    );
    assert_no_receipt(&stale_no_blocked);

    let thread = "blocked-unreviewed";
    let (root, backend) = filesystem_workspace();
    seed_search(&saver, thread, &created_registry()).await;
    write_prerequisite_artifacts(root.path());
    commit_finding(&saver, thread, backend.clone()).await;
    let published =
        std::fs::read_to_string(root.path().join("workspace/run-a").join(FINDING_PATH)).unwrap();
    invoke_turn(
        &saver,
        thread,
        backend.clone(),
        specialist_graph(
            Arc::new(WriteFindingModel {
                calls: AtomicUsize::new(0),
                path: format!("/workspace/{FINDING_PATH}"),
                content: Mutex::new(edited_markdown(&published)),
            }),
            backend.clone(),
        ),
        "dispatch the first return",
        vec![task_call("task-blocked-first")],
    )
    .await;
    invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "review the first return while work remains",
        vec![
            quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                "review_search",
                json!({"request":{
                    "plan_revision": 1,
                    "rationale": "Reviewed the first reporter return.",
                    "next_objective_id": OBJECTIVE
                }}),
                "review-blocked-first",
            ),
        ],
    )
    .await;
    let published =
        std::fs::read_to_string(root.path().join("workspace/run-a").join(FINDING_PATH)).unwrap();
    invoke_turn(
        &saver,
        thread,
        backend.clone(),
        specialist_graph(
            Arc::new(WriteFindingModel {
                calls: AtomicUsize::new(0),
                path: format!("/workspace/{FINDING_PATH}"),
                content: Mutex::new(edited_markdown(&published)),
            }),
            backend.clone(),
        ),
        "dispatch a second return without review",
        vec![task_call("task-blocked-unreviewed")],
    )
    .await;
    set_objective_status(&saver, thread, OBJECTIVE, "blocked").await;
    let unreviewed = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "finalize blocked before reviewing the second return",
        vec![finalize_disposition_call(
            DOCUMENT_UUID,
            1,
            "The reviewed objective is blocked by missing infrastructure",
            "blocked",
            "finalize-blocked-unreviewed",
        )],
    )
    .await;
    assert_eq!(
        tool_body(&unreviewed, "finalize-blocked-unreviewed"),
        "New specialist results require search review"
    );
    assert_no_receipt(&unreviewed);

    let thread = "blocked-empty-reason";
    let (root, backend) = filesystem_workspace();
    let (_prepared, report_uuid, _) =
        prepare_blocked_close(&saver, thread, backend.clone(), Some(root.path())).await;
    let empty = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "finalize blocked with an empty reason",
        vec![finalize_disposition_call(
            &report_uuid,
            1,
            "   ",
            "blocked",
            "finalize-blocked-empty",
        )],
    )
    .await;
    assert_eq!(
        tool_body(&empty, "finalize-blocked-empty"),
        "An evidence-based stopping reason is required"
    );
    assert_no_receipt(&empty);

    let thread = "blocked-unpublished";
    let (root, backend) = filesystem_workspace();
    let (prepared, report_uuid, _) =
        prepare_blocked_close(&saver, thread, backend.clone(), Some(root.path())).await;
    let mut registry: Value =
        serde_json::from_str(prepared["artifact_registry"].as_str().unwrap()).unwrap();
    registry["materialized"] = json!(false);
    let seed = Arc::new(seed_graph());
    update_state(
        &seed,
        &saver,
        thread,
        None,
        Some(NodeOut::Update(vec![(
            "artifact_registry".into(),
            CVal::json(json!(serde_json::to_string(&registry).unwrap())),
        )])),
        None,
    )
    .await
    .unwrap();
    let unpublished = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "finalize blocked before publication",
        vec![finalize_disposition_call(
            &report_uuid,
            1,
            "The reviewed objective is blocked by missing infrastructure",
            "blocked",
            "finalize-blocked-unpublished",
        )],
    )
    .await;
    assert_eq!(
        tool_body(&unpublished, "finalize-blocked-unpublished"),
        "Publish pending document writes before finalizing"
    );
    assert_no_receipt(&unpublished);

    let thread = "blocked-uncommitted-report";
    let (root, backend) = filesystem_workspace();
    let (_prepared, report_uuid, _) =
        prepare_blocked_close(&saver, thread, backend.clone(), Some(root.path())).await;
    invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "edit the committed report without recommitting",
        vec![
            quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                "edit_artifact",
                json!({
                    "document_uuid": report_uuid,
                    "expected_draft_version": 1,
                    "draft": {
                        "kind": "assessment_report",
                        "title": "Assessment",
                        "slug": "security-assessment-report",
                        "body": "Draft edits after the committed assessment."
                    }
                }),
                "edit-blocked-report",
            ),
        ],
    )
    .await;
    let uncommitted = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "finalize blocked with uncommitted report edits",
        vec![finalize_disposition_call(
            &report_uuid,
            1,
            "The reviewed objective is blocked by missing infrastructure",
            "blocked",
            "finalize-blocked-uncommitted",
        )],
    )
    .await;
    assert_eq!(
        tool_body(&uncommitted, "finalize-blocked-uncommitted"),
        "Report has uncommitted draft edits"
    );
    assert_no_receipt(&uncommitted);

    let thread = "blocked-unpinned-report";
    let (root, backend) = filesystem_workspace();
    let (_prepared, report_uuid, hypothesis_uuid) =
        prepare_blocked_close(&saver, thread, backend.clone(), Some(root.path())).await;
    invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "unpin the report links",
        vec![
            quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                "edit_artifact",
                json!({
                    "document_uuid": report_uuid,
                    "expected_draft_version": 1,
                    "draft": {
                        "kind": "assessment_report",
                        "title": "Assessment",
                        "slug": "security-assessment-report",
                        "body": "No verified goal; the reviewed alternative was refuted.",
                        "links": [{
                            "relation": "reports",
                            "document_uuid": hypothesis_uuid
                        }]
                    }
                }),
                "edit-blocked-unpinned",
            ),
        ],
    )
    .await;
    invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "commit the unpinned report",
        vec![
            quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                "commit_artifact",
                json!({
                    "document_uuid": report_uuid,
                    "expected_revision": 1,
                    "operation_key": "commit-blocked-unpinned",
                    "reason": "unpin links"
                }),
                "commit-blocked-unpinned",
            ),
        ],
    )
    .await;
    let unpinned = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "finalize blocked with an unpinned report",
        vec![finalize_disposition_call(
            &report_uuid,
            1,
            "The reviewed objective is blocked by missing infrastructure",
            "blocked",
            "finalize-blocked-unpinned",
        )],
    )
    .await;
    assert_eq!(
        tool_body(&unpinned, "finalize-blocked-unpinned"),
        "Final report references must pin UUID, revision and hash"
    );
    assert_no_receipt(&unpinned);

    let thread = "blocked-other-dispositions";
    let (root, backend) = filesystem_workspace();
    let (_prepared, report_uuid, _) =
        prepare_blocked_close(&saver, thread, backend.clone(), Some(root.path())).await;
    let goal = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "finalize goal_met on a blocked search",
        vec![finalize_disposition_call(
            &report_uuid,
            1,
            "The reviewed objective is blocked by missing infrastructure",
            "goal_met",
            "finalize-blocked-goal-met",
        )],
    )
    .await;
    assert_eq!(
        tool_body(&goal, "finalize-blocked-goal-met"),
        "Goal requires verified High/Critical and completed mandatory coverage; unresolved work is not success (no qualifying verified High/Critical finding; OPPLAN still has blocked objective(s))"
    );
    assert_no_receipt(&goal);
    let unavailable = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "finalize with operator_stopped on a blocked search",
        vec![finalize_disposition_call(
            &report_uuid,
            1,
            "The reviewed objective is blocked by missing infrastructure",
            "operator_stopped",
            "finalize-blocked-operator_stopped",
        )],
    )
    .await;
    assert_eq!(
        tool_body(&unavailable, "finalize-blocked-operator_stopped"),
        "Operator stop is a runtime control, not an agent-declared disposition"
    );
    assert_no_receipt(&unavailable);
}

fn qualifying_finding_markdown() -> String {
    format!(
        "---\n\
\"cvss_score\": 7.5\n\
\"cvss_vector\": \"CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:N/A:N\"\n\
\"cvss_version\": \"3.1\"\n\
\"verification_status\": \"verified\"\n\
\"verification_rationale\": \"Positive and matched negative control reproduced\"\n\
\"result_kind\": \"vulnerability\"\n\
\"report_status\": \"complete\"\n\
\"affected_target\": \"fixture.invalid\"\n\
\"evidence_pointer\": \"{EVIDENCE_PATH}\"\n\
\"schema_version\": 2\n\
\"document_type\": \"finding\"\n\
\"document_uuid\": \"{DOCUMENT_UUID}\"\n\
\"id\": \"FIND-01\"\n\
\"title\": \"Tenant Ω read\"\n\
\"slug\": \"tenant-read\"\n\
\"links\": []\n\
\"severity\": \"high\"\n\
---\n\n\
## Summary\n\
Cross-tenant read.\n\
## Verification\n\
Positive and matched negative control reproduced.\n\
## Impact\n\
Private document disclosed.\n\
## Remediation\n\
Enforce tenant scope.\n"
    )
}

fn write_qualifying_evidence(root: &std::path::Path) {
    let evidence = root.join("workspace/run-a").join(EVIDENCE_PATH);
    std::fs::create_dir_all(evidence.parent().unwrap()).unwrap();
    std::fs::write(&evidence, "HTTP/1.1 200 OK\nOther test tenant document").unwrap();
}

async fn invoke_scoped_turn(
    saver: &Saver,
    thread: &str,
    backend: BackendRef,
    specialist: CompiledSubAgent,
    content: &str,
    calls: Vec<quantum_agent_harness::quantum_agent_llm::messages::ToolCall>,
    scope: Option<&str>,
) -> Value {
    let graph = Arc::new(coordinator_graph(
        Arc::new(SequenceModel {
            calls: AtomicUsize::new(0),
            turns: vec![calls],
        }),
        backend,
        specialist,
    ));
    observe_search(
        &graph,
        saver,
        thread,
        json!({
            "messages":[{"role":"user","content": content}],
            "workspace_path": WORKSPACE
        }),
        &search_opts_with_scope(scope),
    )
    .await
}

async fn prepare_verified_close(
    saver: &Saver,
    thread: &str,
    backend: BackendRef,
    root: &std::path::Path,
    max_dispatches: Option<u64>,
    refute_hypothesis: bool,
) -> (Value, String) {
    seed_search_with_opts(
        saver,
        thread,
        &created_registry(),
        "finding_verifier",
        &search_opts_configured(Some(SCOPE), max_dispatches),
    )
    .await;
    write_prerequisite_artifacts(root);
    write_qualifying_evidence(root);
    commit_finding(saver, thread, backend.clone()).await;
    let returned = invoke_scoped_turn(
        saver,
        thread,
        backend.clone(),
        specialist_graph_for(
            "finding_verifier",
            crate::roles::graph_role("finding_verifier"),
            Arc::new(WriteFindingModel {
                calls: AtomicUsize::new(0),
                path: format!("/workspace/{FINDING_PATH}"),
                content: Mutex::new(qualifying_finding_markdown()),
            }),
            backend.clone(),
        ),
        "dispatch the verifier",
        vec![task_call_for("task-verify-close", "finding_verifier")],
        Some(SCOPE),
    )
    .await;
    assert_eq!(
        tool_response(&returned, "task-verify-close")["status"],
        "success"
    );
    set_objective_status(saver, thread, "VERIFY", "completed").await;
    complete_report_objective(saver, thread).await;
    let reviewed = invoke_scoped_turn(
        saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "review the verifier return",
        vec![
            quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                "review_search",
                json!({"request":{
                    "plan_revision": 1,
                    "rationale": "Imported the independent verification."
                }}),
                "review-verified-close",
            ),
        ],
        Some(SCOPE),
    )
    .await;
    assert_eq!(
        tool_response(&reviewed, "review-verified-close")["status"],
        "success"
    );
    let status = if refute_hypothesis { "refuted" } else { "open" };
    let created = invoke_scoped_turn(
        saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "record the hypothesis",
        vec![
            quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                "create_artifact",
                json!({
                    "operation_key": "create-hyp-verified-close",
                    "draft": {
                        "kind": "hypothesis",
                        "title": "Alternate path",
                        "slug": "alternate-path",
                        "body": "The reviewed experiment examined this path.",
                        "metadata": {"status": status}
                    }
                }),
                "create-hyp-verified-close",
            ),
        ],
        Some(SCOPE),
    )
    .await;
    assert_eq!(
        tool_response(&created, "create-hyp-verified-close")["status"],
        "success"
    );
    let registry: Value =
        serde_json::from_str(created["artifact_registry"].as_str().unwrap()).unwrap();
    let hypothesis = artifact_by_kind(&registry, "hypothesis");
    let hypothesis_uuid = hypothesis["document_uuid"].as_str().unwrap().to_string();
    let committed = invoke_scoped_turn(
        saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "commit the hypothesis",
        vec![
            quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                "commit_artifact",
                json!({
                    "document_uuid": hypothesis_uuid,
                    "expected_revision": 0,
                    "operation_key": "commit-hyp-verified-close",
                    "reason": status
                }),
                "commit-hyp-verified-close",
            ),
        ],
        Some(SCOPE),
    )
    .await;
    assert_eq!(
        tool_response(&committed, "commit-hyp-verified-close")["status"],
        "success"
    );
    let registry: Value =
        serde_json::from_str(committed["artifact_registry"].as_str().unwrap()).unwrap();
    let hypothesis = artifact_by_kind(&registry, "hypothesis");
    let revision = hypothesis["revisions"].as_array().unwrap().len() as u64;
    let content_hash = hypothesis["revisions"].as_array().unwrap().last().unwrap()["content_hash"]
        .as_str()
        .unwrap()
        .to_string();
    let created_report = invoke_scoped_turn(
        saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "write the assessment report",
        vec![
            quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                "create_artifact",
                json!({
                    "operation_key": "create-report-verified-close",
                    "draft": {
                        "kind": "assessment_report",
                        "title": "Assessment",
                        "slug": "security-assessment-report",
                        "body": "Independent High finding and remaining reviewed work.",
                        "links": [{
                            "relation": "reports",
                            "document_uuid": hypothesis_uuid,
                            "revision": revision,
                            "content_hash": content_hash
                        }]
                    }
                }),
                "create-report-verified-close",
            ),
        ],
        Some(SCOPE),
    )
    .await;
    assert_eq!(
        tool_response(&created_report, "create-report-verified-close")["status"],
        "success"
    );
    let registry: Value =
        serde_json::from_str(created_report["artifact_registry"].as_str().unwrap()).unwrap();
    let report = artifact_by_kind(&registry, "assessment_report");
    let report_uuid = report["document_uuid"].as_str().unwrap().to_string();
    let committed_report = invoke_scoped_turn(
        saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "commit the assessment report",
        vec![
            quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                "commit_artifact",
                json!({
                    "document_uuid": report_uuid,
                    "expected_revision": 0,
                    "operation_key": "commit-report-verified-close",
                    "reason": "verified assessment"
                }),
                "commit-report-verified-close",
            ),
        ],
        Some(SCOPE),
    )
    .await;
    assert_eq!(
        tool_response(&committed_report, "commit-report-verified-close")["status"],
        "success"
    );
    let published = invoke_scoped_turn(
        saver,
        thread,
        backend.clone(),
        idle_specialist(backend),
        "publish the registry",
        vec![
            quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                "publish_artifacts",
                json!({}),
                "publish-verified-close",
            ),
        ],
        Some(SCOPE),
    )
    .await;
    assert_eq!(
        tool_response(&published, "publish-verified-close")["status"],
        "success"
    );
    (published, report_uuid)
}

fn assert_qualifying_receipt(
    closed: &Value,
    call_id: &str,
    disposition: &str,
    reason: &str,
    report_uuid: &str,
) {
    let response = tool_response(closed, call_id);
    assert_eq!(response["status"], "success");
    let receipt: Value = serde_json::from_str(response["content"].as_str().unwrap()).unwrap();
    assert_eq!(receipt["schema_version"], 2);
    assert_eq!(receipt["disposition"], disposition);
    assert_eq!(receipt["reason"], reason);
    assert_eq!(receipt["goal_finding_uuids"], json!([DOCUMENT_UUID]));
    assert_eq!(receipt["report_document_uuid"], report_uuid);
    assert_eq!(closed["search_receipt"], response["content"]);
    let session: Value = serde_json::from_str(closed["search_state"].as_str().unwrap()).unwrap();
    assert_eq!(session["status"], "terminal");
    assert_eq!(session["disposition"], disposition);
}

#[tokio::test]
async fn verified_finding_fills_search_exhausted_goal_uuids() {
    let root = tempfile::tempdir().unwrap();
    let backend: BackendRef = Arc::new(EngagementBackend::new(
        Arc::new(FilesystemBackend::new(root.path(), true)),
        false,
    ));
    let thread = "receipt-qualifying-exhausted";
    let saver = Saver::memory();
    let (prepared, report_uuid) =
        prepare_verified_close(&saver, thread, backend.clone(), root.path(), None, true).await;
    let files_before = prepared.get("files").cloned();
    let closed = invoke_scoped_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "close the exhausted search",
        vec![finalize_call(
            &report_uuid,
            1,
            "The reviewed alternative was refuted",
        )],
        Some(SCOPE),
    )
    .await;
    assert_qualifying_receipt(
        &closed,
        "finalize-close",
        "search_exhausted",
        "The reviewed alternative was refuted",
        &report_uuid,
    );
    assert_eq!(closed.get("files"), files_before.as_ref());
    let later = invoke_scoped_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend),
        "dispatch after close",
        vec![task_call("task-after-qualifying-close")],
        Some(SCOPE),
    )
    .await;
    assert!(
        tool_response(&later, "task-after-qualifying-close")["content"]
            .as_str()
            .unwrap()
            .contains("[SEARCH_GUARD:terminal]")
    );
}

#[tokio::test]
async fn verified_finding_fills_budget_exhausted_goal_uuids() {
    let root = tempfile::tempdir().unwrap();
    let backend: BackendRef = Arc::new(EngagementBackend::new(
        Arc::new(FilesystemBackend::new(root.path(), true)),
        false,
    ));
    let thread = "receipt-qualifying-budget";
    let saver = Saver::memory();
    let (prepared, report_uuid) =
        prepare_verified_close(&saver, thread, backend.clone(), root.path(), Some(1), true).await;
    let files_before = prepared.get("files").cloned();
    let closed = invoke_scoped_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend),
        "close the budget-exhausted search",
        vec![finalize_disposition_call(
            &report_uuid,
            1,
            "Runtime dispatch limit reached without a High finding",
            "budget_exhausted",
            "finalize-qualifying-budget",
        )],
        Some(SCOPE),
    )
    .await;
    assert_qualifying_receipt(
        &closed,
        "finalize-qualifying-budget",
        "budget_exhausted",
        "Runtime dispatch limit reached without a High finding",
        &report_uuid,
    );
    assert_eq!(closed.get("files"), files_before.as_ref());
}

#[tokio::test]
async fn verified_finding_fills_blocked_goal_uuids() {
    let root = tempfile::tempdir().unwrap();
    let backend: BackendRef = Arc::new(EngagementBackend::new(
        Arc::new(FilesystemBackend::new(root.path(), true)),
        false,
    ));
    let thread = "receipt-qualifying-blocked";
    let saver = Saver::memory();
    let (prepared, report_uuid) =
        prepare_verified_close(&saver, thread, backend.clone(), root.path(), None, true).await;
    let files_before = prepared.get("files").cloned();
    set_objective_status(&saver, thread, OBJECTIVE, "blocked").await;
    let closed = invoke_scoped_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend),
        "close the blocked search",
        vec![finalize_disposition_call(
            &report_uuid,
            1,
            "The reviewed objective is blocked by missing infrastructure",
            "blocked",
            "finalize-qualifying-blocked",
        )],
        Some(SCOPE),
    )
    .await;
    assert_qualifying_receipt(
        &closed,
        "finalize-qualifying-blocked",
        "blocked",
        "The reviewed objective is blocked by missing infrastructure",
        &report_uuid,
    );
    assert_eq!(closed.get("files"), files_before.as_ref());
}

#[tokio::test]
async fn missing_verified_evidence_writes_no_receipt() {
    let root = tempfile::tempdir().unwrap();
    let backend: BackendRef = Arc::new(EngagementBackend::new(
        Arc::new(FilesystemBackend::new(root.path(), true)),
        false,
    ));
    let thread = "receipt-qualifying-missing-bytes";
    let saver = Saver::memory();
    let (_prepared, report_uuid) =
        prepare_verified_close(&saver, thread, backend.clone(), root.path(), None, true).await;
    std::fs::remove_file(root.path().join("workspace/run-a").join(EVIDENCE_PATH)).unwrap();
    let closed = invoke_scoped_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend),
        "close after deleting evidence",
        vec![finalize_call(
            &report_uuid,
            1,
            "The reviewed alternative was refuted",
        )],
        Some(SCOPE),
    )
    .await;
    assert_eq!(
        tool_body(&closed, "finalize-close"),
        format!("Missing exact evidence bytes: {EVIDENCE_PATH}")
    );
    assert_no_receipt(&closed);
}

#[tokio::test]
async fn changed_evidence_omits_uuid_and_still_closes() {
    let root = tempfile::tempdir().unwrap();
    let backend: BackendRef = Arc::new(EngagementBackend::new(
        Arc::new(FilesystemBackend::new(root.path(), true)),
        false,
    ));
    let thread = "receipt-qualifying-changed-bytes";
    let saver = Saver::memory();
    let (_prepared, report_uuid) =
        prepare_verified_close(&saver, thread, backend.clone(), root.path(), None, true).await;
    std::fs::write(
        root.path().join("workspace/run-a").join(EVIDENCE_PATH),
        "New response without proof",
    )
    .unwrap();
    let closed = invoke_scoped_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend),
        "close after evidence changed",
        vec![finalize_call(
            &report_uuid,
            1,
            "The reviewed alternative was refuted",
        )],
        Some(SCOPE),
    )
    .await;
    let response = tool_response(&closed, "finalize-close");
    assert_eq!(response["status"], "success");
    let receipt: Value = serde_json::from_str(response["content"].as_str().unwrap()).unwrap();
    assert_eq!(receipt["goal_finding_uuids"], json!([]));
}

#[tokio::test]
async fn missing_scope_omits_uuid_and_still_closes() {
    let root = tempfile::tempdir().unwrap();
    let backend: BackendRef = Arc::new(EngagementBackend::new(
        Arc::new(FilesystemBackend::new(root.path(), true)),
        false,
    ));
    let thread = "receipt-qualifying-missing-scope";
    let saver = Saver::memory();
    let (_prepared, report_uuid) =
        prepare_verified_close(&saver, thread, backend.clone(), root.path(), None, true).await;
    let closed = invoke_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend),
        "close without the research scope digest",
        vec![finalize_call(
            &report_uuid,
            1,
            "The reviewed alternative was refuted",
        )],
    )
    .await;
    let response = tool_response(&closed, "finalize-close");
    assert_eq!(response["status"], "success");
    let receipt: Value = serde_json::from_str(response["content"].as_str().unwrap()).unwrap();
    assert_eq!(receipt["goal_finding_uuids"], json!([]));
}

#[tokio::test]
async fn stale_revision_wins_over_qualifying_finding() {
    let root = tempfile::tempdir().unwrap();
    let backend: BackendRef = Arc::new(EngagementBackend::new(
        Arc::new(FilesystemBackend::new(root.path(), true)),
        false,
    ));
    let thread = "receipt-qualifying-stale-revision";
    let saver = Saver::memory();
    let (_prepared, report_uuid) =
        prepare_verified_close(&saver, thread, backend.clone(), root.path(), None, true).await;
    let closed = invoke_scoped_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend),
        "finalize with a stale revision",
        vec![finalize_call(
            &report_uuid,
            0,
            "The reviewed alternative was refuted",
        )],
        Some(SCOPE),
    )
    .await;
    assert_eq!(
        tool_body(&closed, "finalize-close"),
        "Review current OPPLAN before finalization"
    );
    assert_no_receipt(&closed);
}

#[tokio::test]
async fn missing_evidence_wins_over_unresolved_candidate() {
    let root = tempfile::tempdir().unwrap();
    let backend: BackendRef = Arc::new(EngagementBackend::new(
        Arc::new(FilesystemBackend::new(root.path(), true)),
        false,
    ));
    let thread = "receipt-qualifying-scan-order";
    let saver = Saver::memory();
    let (_prepared, report_uuid) =
        prepare_verified_close(&saver, thread, backend.clone(), root.path(), None, false).await;
    std::fs::remove_file(root.path().join("workspace/run-a").join(EVIDENCE_PATH)).unwrap();
    let closed = invoke_scoped_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend),
        "close with missing evidence and an open hypothesis",
        vec![finalize_call(
            &report_uuid,
            1,
            "The reviewed alternative was refuted",
        )],
        Some(SCOPE),
    )
    .await;
    assert_eq!(
        tool_body(&closed, "finalize-close"),
        format!("Missing exact evidence bytes: {EVIDENCE_PATH}")
    );
    assert_no_receipt(&closed);
}

#[tokio::test]
async fn verified_search_keeps_goal_met_and_operator_stopped_fail_closed() {
    let root = tempfile::tempdir().unwrap();
    let backend: BackendRef = Arc::new(EngagementBackend::new(
        Arc::new(FilesystemBackend::new(root.path(), true)),
        false,
    ));
    let thread = "receipt-qualifying-unavailable";
    let saver = Saver::memory();
    let (_prepared, report_uuid) =
        prepare_verified_close(&saver, thread, backend.clone(), root.path(), None, true).await;
    let goal = invoke_scoped_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "finalize goal_met without pinning the qualifying finding",
        vec![finalize_disposition_call(
            &report_uuid,
            1,
            "The reviewed alternative was refuted",
            "goal_met",
            "finalize-qualifying-goal_met",
        )],
        Some(SCOPE),
    )
    .await;
    assert_eq!(
        tool_body(&goal, "finalize-qualifying-goal_met"),
        format!(
            "Goal requires verified High/Critical and completed mandatory coverage; unresolved work is not success (assessment report does not pin latest revision of qualifying finding(s): {DOCUMENT_UUID})"
        )
    );
    assert_no_receipt(&goal);
    let stopped = invoke_scoped_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "finalize with operator_stopped after a verified finding",
        vec![finalize_disposition_call(
            &report_uuid,
            1,
            "The reviewed alternative was refuted",
            "operator_stopped",
            "finalize-qualifying-operator_stopped",
        )],
        Some(SCOPE),
    )
    .await;
    assert_eq!(
        tool_body(&stopped, "finalize-qualifying-operator_stopped"),
        "Operator stop is a runtime control, not an agent-declared disposition"
    );
    assert_no_receipt(&stopped);
    let session: Value = serde_json::from_str(stopped["search_state"].as_str().unwrap()).unwrap();
    assert_eq!(session["status"], "searching");
}

#[tokio::test]
async fn other_run_verifier_omits_uuid_and_still_closes() {
    let root = tempfile::tempdir().unwrap();
    let backend: BackendRef = Arc::new(EngagementBackend::new(
        Arc::new(FilesystemBackend::new(root.path(), true)),
        false,
    ));
    let thread = "receipt-qualifying-other-run";
    let saver = Saver::memory();
    let (prepared, report_uuid) =
        prepare_verified_close(&saver, thread, backend.clone(), root.path(), None, true).await;
    let mut registry: Value =
        serde_json::from_str(prepared["artifact_registry"].as_str().unwrap()).unwrap();
    let finding = registry["artifacts"]
        .as_object_mut()
        .unwrap()
        .get_mut(DOCUMENT_UUID)
        .unwrap();
    let revisions = finding["revisions"].as_array_mut().unwrap();
    revisions.last_mut().unwrap()["author"]["actor"] = json!("other-run:task-verify-close");
    let seed = Arc::new(seed_graph());
    update_state(
        &seed,
        &saver,
        thread,
        None,
        Some(NodeOut::Update(vec![(
            "artifact_registry".into(),
            CVal::json(json!(serde_json::to_string(&registry).unwrap())),
        )])),
        None,
    )
    .await
    .unwrap();
    let closed = invoke_scoped_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend),
        "close after rewriting the verifier actor",
        vec![finalize_call(
            &report_uuid,
            1,
            "The reviewed alternative was refuted",
        )],
        Some(SCOPE),
    )
    .await;
    let response = tool_response(&closed, "finalize-close");
    assert_eq!(response["status"], "success");
    let receipt: Value = serde_json::from_str(response["content"].as_str().unwrap()).unwrap();
    assert_eq!(receipt["goal_finding_uuids"], json!([]));
}

async fn pin_finding_in_report(
    saver: &Saver,
    thread: &str,
    backend: BackendRef,
    prepared: &Value,
    report_uuid: &str,
) -> Value {
    let registry: Value =
        serde_json::from_str(prepared["artifact_registry"].as_str().unwrap()).unwrap();
    let finding = &registry["artifacts"][DOCUMENT_UUID];
    let revision = finding["revisions"].as_array().unwrap().len() as u64;
    let content_hash = finding["revisions"].as_array().unwrap().last().unwrap()["content_hash"]
        .as_str()
        .unwrap()
        .to_string();
    let report = &registry["artifacts"][report_uuid];
    let draft_version = report["draft_version"].as_u64().unwrap();
    let expected_revision = report["revisions"].as_array().unwrap().len() as u64;
    let mut links = report["draft"]["links"].as_array().cloned().unwrap();
    links.push(json!({
        "relation": "reports",
        "document_uuid": DOCUMENT_UUID,
        "revision": revision,
        "content_hash": content_hash
    }));
    let edited = invoke_scoped_turn(
        saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "pin the qualifying finding in the report",
        vec![
            quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                "edit_artifact",
                json!({
                    "document_uuid": report_uuid,
                    "expected_draft_version": draft_version,
                    "draft": {
                        "kind": "assessment_report",
                        "title": "Assessment",
                        "slug": "security-assessment-report",
                        "body": "Independent High finding and remaining reviewed work.",
                        "links": links
                    }
                }),
                "edit-goal-report",
            ),
        ],
        Some(SCOPE),
    )
    .await;
    assert_eq!(
        tool_response(&edited, "edit-goal-report")["status"],
        "success"
    );
    let committed = invoke_scoped_turn(
        saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "commit the pinned assessment report",
        vec![
            quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                "commit_artifact",
                json!({
                    "document_uuid": report_uuid,
                    "expected_revision": expected_revision,
                    "operation_key": "commit-goal-report",
                    "reason": "pin qualifying finding"
                }),
                "commit-goal-report",
            ),
        ],
        Some(SCOPE),
    )
    .await;
    assert_eq!(
        tool_response(&committed, "commit-goal-report")["status"],
        "success"
    );
    let published = invoke_scoped_turn(
        saver,
        thread,
        backend.clone(),
        idle_specialist(backend),
        "publish the pinned report",
        vec![
            quantum_agent_harness::quantum_agent_llm::messages::ToolCall::new(
                "publish_artifacts",
                json!({}),
                "publish-goal-report",
            ),
        ],
        Some(SCOPE),
    )
    .await;
    assert_eq!(
        tool_response(&published, "publish-goal-report")["status"],
        "success"
    );
    published
}

async fn clear_objectives(saver: &Saver, thread: &str) {
    let seed = Arc::new(seed_graph());
    update_state(
        &seed,
        saver,
        thread,
        None,
        Some(NodeOut::Update(vec![(
            "objectives".into(),
            CVal::json(json!([])),
        )])),
        None,
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn verified_finding_closes_goal_met() {
    let root = tempfile::tempdir().unwrap();
    let backend: BackendRef = Arc::new(EngagementBackend::new(
        Arc::new(FilesystemBackend::new(root.path(), true)),
        false,
    ));
    let thread = "receipt-goal-met";
    let saver = Saver::memory();
    let (prepared, report_uuid) =
        prepare_verified_close(&saver, thread, backend.clone(), root.path(), None, true).await;
    let published =
        pin_finding_in_report(&saver, thread, backend.clone(), &prepared, &report_uuid).await;
    let files_before = published.get("files").cloned();
    let closed = invoke_scoped_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend),
        "close the search as goal_met",
        vec![finalize_disposition_call(
            &report_uuid,
            1,
            "Independent High finding and completed mandatory work",
            "goal_met",
            "finalize-goal-met",
        )],
        Some(SCOPE),
    )
    .await;
    assert_qualifying_receipt(
        &closed,
        "finalize-goal-met",
        "goal_met",
        "Independent High finding and completed mandatory work",
        &report_uuid,
    );
    assert_eq!(closed.get("files"), files_before.as_ref());
}

#[tokio::test]
async fn goal_met_runs_shared_gates_before_disposition_checks() {
    let root = tempfile::tempdir().unwrap();
    let backend: BackendRef = Arc::new(EngagementBackend::new(
        Arc::new(FilesystemBackend::new(root.path(), true)),
        false,
    ));
    let thread = "receipt-goal-met-stale-revision";
    let saver = Saver::memory();
    let (_prepared, report_uuid) =
        prepare_verified_close(&saver, thread, backend.clone(), root.path(), None, true).await;
    let closed = invoke_scoped_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend),
        "finalize goal_met with a stale plan revision",
        vec![finalize_disposition_call(
            &report_uuid,
            0,
            "Independent High finding and completed mandatory work",
            "goal_met",
            "finalize-goal-met-stale",
        )],
        Some(SCOPE),
    )
    .await;
    assert_eq!(
        tool_body(&closed, "finalize-goal-met-stale"),
        "Review current OPPLAN before finalization"
    );
    assert_no_receipt(&closed);
}

// Independent failure cases start with fresh checkpoints. Sharing their
// directory would exercise stale-registry protection during fixture setup.
fn isolated_receipt_workspace() -> (tempfile::TempDir, BackendRef) {
    let root = tempfile::tempdir().unwrap();
    let backend: BackendRef = Arc::new(EngagementBackend::new(
        Arc::new(FilesystemBackend::new(root.path(), true)),
        false,
    ));
    (root, backend)
}

#[tokio::test]
async fn goal_met_fail_closed_paths_write_no_receipt() {
    let (root, backend) = isolated_receipt_workspace();
    let thread = "receipt-goal-met-empty-opplan";
    let saver = Saver::memory();
    let (prepared, report_uuid) =
        prepare_verified_close(&saver, thread, backend.clone(), root.path(), None, true).await;
    pin_finding_in_report(&saver, thread, backend.clone(), &prepared, &report_uuid).await;
    clear_objectives(&saver, thread).await;
    let empty = invoke_scoped_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "close goal_met with no OPPLAN objectives",
        vec![finalize_disposition_call(
            &report_uuid,
            1,
            "Independent High finding and completed mandatory work",
            "goal_met",
            "finalize-goal-empty",
        )],
        Some(SCOPE),
    )
    .await;
    assert_eq!(
        tool_body(&empty, "finalize-goal-empty"),
        "Goal requires verified High/Critical and completed mandatory coverage; unresolved work is not success (OPPLAN has no objectives)"
    );
    assert_no_receipt(&empty);

    let (root, backend) = isolated_receipt_workspace();
    let thread = "receipt-goal-met-blocked";
    let (prepared, report_uuid) =
        prepare_verified_close(&saver, thread, backend.clone(), root.path(), None, true).await;
    pin_finding_in_report(&saver, thread, backend.clone(), &prepared, &report_uuid).await;
    set_objective_status(&saver, thread, OBJECTIVE, "blocked").await;
    let blocked = invoke_scoped_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "close goal_met with a blocked objective",
        vec![finalize_disposition_call(
            &report_uuid,
            1,
            "Independent High finding and completed mandatory work",
            "goal_met",
            "finalize-goal-blocked",
        )],
        Some(SCOPE),
    )
    .await;
    assert_eq!(
        tool_body(&blocked, "finalize-goal-blocked"),
        "Goal requires verified High/Critical and completed mandatory coverage; unresolved work is not success (OPPLAN still has blocked objective(s))"
    );
    assert_no_receipt(&blocked);

    let (root, backend) = isolated_receipt_workspace();
    let thread = "receipt-goal-met-missing-bytes";
    let (prepared, report_uuid) =
        prepare_verified_close(&saver, thread, backend.clone(), root.path(), None, true).await;
    pin_finding_in_report(&saver, thread, backend.clone(), &prepared, &report_uuid).await;
    std::fs::remove_file(root.path().join("workspace/run-a").join(EVIDENCE_PATH)).unwrap();
    let missing = invoke_scoped_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend),
        "close goal_met after deleting evidence",
        vec![finalize_disposition_call(
            &report_uuid,
            1,
            "Independent High finding and completed mandatory work",
            "goal_met",
            "finalize-goal-missing",
        )],
        Some(SCOPE),
    )
    .await;
    assert_eq!(
        tool_body(&missing, "finalize-goal-missing"),
        format!("Missing exact evidence bytes: {EVIDENCE_PATH}")
    );
    assert_no_receipt(&missing);
}

#[tokio::test]
async fn operator_stopped_runs_shared_gates_and_evidence_scan_first() {
    let (root, backend) = isolated_receipt_workspace();
    let saver = Saver::memory();

    let thread = "receipt-operator-stopped-stale";
    let (_prepared, report_uuid) =
        prepare_verified_close(&saver, thread, backend.clone(), root.path(), None, true).await;
    let stale = invoke_scoped_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "finalize operator_stopped with a stale plan revision",
        vec![finalize_disposition_call(
            &report_uuid,
            0,
            "The reviewed alternative was refuted",
            "operator_stopped",
            "finalize-operator-stopped-stale",
        )],
        Some(SCOPE),
    )
    .await;
    assert_eq!(
        tool_body(&stale, "finalize-operator-stopped-stale"),
        "Review current OPPLAN before finalization"
    );
    assert_no_receipt(&stale);

    let (root, backend) = isolated_receipt_workspace();
    let thread = "receipt-operator-stopped-unpublished";
    let (prepared, report_uuid) =
        prepare_verified_close(&saver, thread, backend.clone(), root.path(), None, true).await;
    let mut registry: Value =
        serde_json::from_str(prepared["artifact_registry"].as_str().unwrap()).unwrap();
    registry["materialized"] = json!(false);
    let seed = Arc::new(seed_graph());
    update_state(
        &seed,
        &saver,
        thread,
        None,
        Some(NodeOut::Update(vec![(
            "artifact_registry".into(),
            CVal::json(json!(serde_json::to_string(&registry).unwrap())),
        )])),
        None,
    )
    .await
    .unwrap();
    let unpublished = invoke_scoped_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend.clone()),
        "finalize operator_stopped before publication",
        vec![finalize_disposition_call(
            &report_uuid,
            1,
            "The reviewed alternative was refuted",
            "operator_stopped",
            "finalize-operator-stopped-unpublished",
        )],
        Some(SCOPE),
    )
    .await;
    assert_eq!(
        tool_body(&unpublished, "finalize-operator-stopped-unpublished"),
        "Publish pending document writes before finalizing"
    );
    assert_no_receipt(&unpublished);

    let (root, backend) = isolated_receipt_workspace();
    let thread = "receipt-operator-stopped-missing-bytes";
    let (_prepared, report_uuid) =
        prepare_verified_close(&saver, thread, backend.clone(), root.path(), None, true).await;
    std::fs::remove_file(root.path().join("workspace/run-a").join(EVIDENCE_PATH)).unwrap();
    let missing = invoke_scoped_turn(
        &saver,
        thread,
        backend.clone(),
        idle_specialist(backend),
        "finalize operator_stopped after deleting evidence",
        vec![finalize_disposition_call(
            &report_uuid,
            1,
            "The reviewed alternative was refuted",
            "operator_stopped",
            "finalize-operator-stopped-missing",
        )],
        Some(SCOPE),
    )
    .await;
    assert_eq!(
        tool_body(&missing, "finalize-operator-stopped-missing"),
        format!("Missing exact evidence bytes: {EVIDENCE_PATH}")
    );
    assert_no_receipt(&missing);
}
