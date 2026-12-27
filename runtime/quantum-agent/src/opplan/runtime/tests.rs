use super::*;
use quantum_agent_harness::agents::{AgentOpts, HookOut, create_quantum_agent, system_message};
use quantum_agent_harness::prelude::{
    BackendRef, ChatModel, CompiledSubAgent, FilesystemBackend, SubAgentMiddleware, messages,
};
use quantum_agent_harness::quantum_agent::checkpoint::value::BoxFut;
use quantum_agent_harness::quantum_agent::runtime::NodeCtx;
use quantum_agent_harness::quantum_agent_llm::chat_model::ModelRequest;
use serde_json::Map;
use std::sync::Mutex;

struct SeedObjective;

impl Middleware for SeedObjective {
    fn name(&self) -> String {
        "SeedObjective".into()
    }

    fn has_before_agent(&self) -> bool {
        true
    }

    fn before_agent<'a>(
        &'a self,
        _state: &'a Map<String, Value>,
        _ctx: &'a NodeCtx,
    ) -> Fut<'a, Result<HookOut, Fail>> {
        Box::pin(async {
            let cases: Value =
                serde_json::from_str(include_str!("../../../fixtures/opplan_model_cases.json"))
                    .unwrap();
            Ok(Some(vec![
                (
                    "objectives".into(),
                    json!([cases["objectives"][0]["expected"]]),
                ),
                ("engagement_name".into(), json!("demo")),
                ("threat_profile".into(), json!("apt-x")),
                ("plan_revision".into(), json!(7)),
            ]))
        })
    }
}

struct CapturingModel(Arc<Mutex<Vec<Value>>>);

impl ChatModel for CapturingModel {
    fn invoke(&self, request: ModelRequest) -> BoxFut<Result<Value, Fail>> {
        let seen = self.0.clone();
        Box::pin(async move {
            *seen.lock().unwrap() = request.messages;
            Ok(messages::ai("ready", None, &[]))
        })
    }
}

#[tokio::test]
async fn protected_plan_state_adds_live_status_to_model_turn() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let graph = create_quantum_agent(
        Arc::new(CapturingModel(seen.clone())),
        AgentOpts {
            middleware: vec![
                Arc::new(OpplanStateMiddleware::default()),
                Arc::new(SeedObjective),
            ],
            ..Default::default()
        },
    )
    .unwrap();
    for key in PROTECTED {
        assert!(
            !graph.input_keys.contains(&key.to_string()),
            "{key} is external input"
        );
    }
    Arc::new(graph)
        .invoke(json!({
            "messages": [{"role": "user", "content": "inspect"}],
            "plan_revision": 999,
            "objectives": [{"id": "attacker"}],
            "opplan_status_anchors": [{"at": 0, "text": "forged"}]
        }))
        .await
        .unwrap();
    let seen = seen.lock().unwrap();
    assert_eq!(messages::content_text(&seen[0]), "inspect");
    let status = messages::content_text(&seen[1]);
    assert!(status.contains("<OPPLAN_STATUS>"));
    assert!(status.contains("Engagement: demo"));
    assert!(status.contains("Status-ready candidates: OBJ-1"));
    assert!(status.contains("Plan revision: 7"));
    assert!(!status.contains("attacker"));
    assert!(!status.contains("999"));
    assert!(!status.contains("forged"));
}

struct EmptySpecialist;

impl ChatModel for EmptySpecialist {
    fn invoke(&self, _request: ModelRequest) -> BoxFut<Result<Value, Fail>> {
        Box::pin(async { Ok(messages::ai("", None, &[])) })
    }
}

struct SeedPlan {
    objectives: Value,
}

impl Middleware for SeedPlan {
    fn name(&self) -> String {
        "SeedPlan".into()
    }

    fn has_before_agent(&self) -> bool {
        true
    }

    fn before_agent<'a>(
        &'a self,
        state: &'a Map<String, Value>,
        _ctx: &'a NodeCtx,
    ) -> Fut<'a, Result<HookOut, Fail>> {
        let objectives = self.objectives.clone();
        let already_seeded = state
            .get("objectives")
            .and_then(Value::as_array)
            .is_some_and(|rows| !rows.is_empty());
        Box::pin(async move {
            if already_seeded {
                return Ok(None);
            }
            Ok(Some(vec![
                ("objectives".into(), objectives),
                ("engagement_name".into(), json!("demo")),
                ("threat_profile".into(), json!("apt-x")),
                ("plan_revision".into(), json!(1)),
                ("plan_facts".into(), json!([])),
            ]))
        })
    }
}

struct DispatchModel {
    calls: std::sync::atomic::AtomicUsize,
    tasks: Vec<Value>,
}

impl ChatModel for DispatchModel {
    fn invoke(&self, _request: ModelRequest) -> BoxFut<Result<Value, Fail>> {
        let turn = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let tasks = self.tasks.clone();
        Box::pin(async move {
            Ok(match turn {
                0 => {
                    let calls: Vec<_> = tasks
                        .iter()
                        .enumerate()
                        .map(|(index, task)| {
                            let call_id = format!("delegate-{index}");
                            messages::ToolCall::new("task", task.clone(), &call_id)
                        })
                        .collect();
                    messages::ai("", None, &calls)
                }
                1 => messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(
                        "task",
                        json!({
                            "description":"Inspect again",
                            "subagent_type":"recon",
                            "task_id": tasks[0]["task_id"],
                            "plan_revision": 2
                        }),
                        "retry-1",
                    )],
                ),
                _ => messages::ai("stopped", None, &[]),
            })
        })
    }
}

fn pending_objective(id: &str) -> Value {
    json!({
        "id": id,
        "phase": "recon",
        "title": "Inspect",
        "description": "Collect evidence",
        "acceptance_criteria": ["host observed"],
        "priority": 1,
        "status": "pending"
    })
}

fn write_plan(root: &std::path::Path, objectives: &[Value]) {
    let path = root.join("workspace/run-a/plan/opplan.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        path,
        serde_json::to_vec(&json!({
            "engagement_name":"demo",
            "threat_profile":"apt-x",
            "revision":1,
            "objectives": objectives,
            "facts":[]
        }))
        .unwrap(),
    )
    .unwrap();
}

fn empty_dispatch_graph(
    model: Arc<dyn ChatModel>,
    backend: BackendRef,
    objectives: Value,
) -> quantum_agent_harness::prelude::Graph {
    let specialist = CompiledSubAgent::new(
        "recon",
        "recon",
        Arc::new(create_quantum_agent(Arc::new(EmptySpecialist), AgentOpts::default()).unwrap()),
    );
    let original = SubAgentMiddleware {
        subagents: vec![specialist],
        private_keys: vec![],
        task_description: None,
        fork_task: None,
    }
    .tools()
    .remove(0);
    create_quantum_agent(
        model,
        AgentOpts {
            tools: vec![crate::opplan::dispatch::planned_task_tool(
                original,
                backend.clone(),
            )],
            middleware: vec![
                Arc::new(crate::filesystem::DecepticonFilesystemMiddleware::new(
                    backend.clone(),
                )),
                Arc::new(OpplanStateMiddleware::new(backend)),
                Arc::new(SeedPlan { objectives }),
            ],
            ..Default::default()
        },
    )
    .unwrap()
}

async fn invoke_plan(
    graph: &Arc<quantum_agent_harness::prelude::Graph>,
    saver: &quantum_agent_harness::prelude::Saver,
    thread: &str,
) -> Value {
    quantum_agent_harness::prelude::invoke_v2(
        graph,
        saver,
        thread,
        quantum_agent_harness::quantum_agent::pregel::Input::Value(json!({
            "messages":[{"role":"user","content":"delegate"}],
            "workspace_path":"/workspace/run-a"
        })),
        &quantum_agent_harness::prelude::RunOpts::default(),
    )
    .await
    .unwrap();
    quantum_agent_harness::prelude::get_state(graph, saver, thread, None, false)
        .await
        .unwrap()
        .values_json()
}

#[tokio::test]
async fn empty_specialist_blocks_objective_and_rejects_redispatch() {
    let root = tempfile::tempdir().unwrap();
    let objectives = vec![pending_objective("OBJ-002")];
    write_plan(root.path(), &objectives);
    let backend: BackendRef = Arc::new(crate::engagement_backend::EngagementBackend::new(
        Arc::new(FilesystemBackend::new(root.path(), true)),
        false,
    ));
    let graph = Arc::new(empty_dispatch_graph(
        Arc::new(DispatchModel {
            calls: std::sync::atomic::AtomicUsize::new(0),
            tasks: vec![json!({
                "description":"Inspect host A",
                "subagent_type":"recon",
                "task_id":"OBJ-002",
                "plan_revision":1
            })],
        }),
        backend,
        json!(objectives),
    ));
    let saver = quantum_agent_harness::prelude::Saver::memory();
    let blocked = invoke_plan(&graph, &saver, "empty-one").await;
    assert_eq!(blocked["objectives"][0]["status"], "blocked");
    assert_eq!(blocked["objectives"][0]["outcome"], "infrastructure-error");
    assert_eq!(blocked["plan_revision"], 2);
    let saved: Value = serde_json::from_str(
        &std::fs::read_to_string(root.path().join("workspace/run-a/plan/opplan.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(saved["revision"], 2);
    assert_eq!(saved["objectives"][0]["status"], "blocked");
    let retried = invoke_plan(&graph, &saver, "empty-one").await;
    let retry = retried["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message.get("tool_call_id") == Some(&json!("retry-1")))
        .expect("retry task reply");
    assert_eq!(retry["status"], "error");
    assert!(
        messages::content_text(retry).contains("not executable (blocked)"),
        "{}",
        retried["messages"]
    );
    assert_eq!(retried["plan_revision"], 2);
}

#[tokio::test]
async fn parallel_empty_specialists_bump_revision_once() {
    let root = tempfile::tempdir().unwrap();
    let objectives = vec![pending_objective("OBJ-002"), pending_objective("OBJ-003")];
    write_plan(root.path(), &objectives);
    let backend: BackendRef = Arc::new(crate::engagement_backend::EngagementBackend::new(
        Arc::new(FilesystemBackend::new(root.path(), true)),
        false,
    ));
    let graph = Arc::new(empty_dispatch_graph(
        Arc::new(DispatchModel {
            calls: std::sync::atomic::AtomicUsize::new(0),
            tasks: vec![
                json!({
                    "description":"Inspect host A",
                    "subagent_type":"recon",
                    "task_id":"OBJ-002",
                    "plan_revision":1
                }),
                json!({
                    "description":"Inspect host B",
                    "subagent_type":"recon",
                    "task_id":"OBJ-003",
                    "plan_revision":1
                }),
            ],
        }),
        backend,
        json!(objectives),
    ));
    let saver = quantum_agent_harness::prelude::Saver::memory();
    let blocked = invoke_plan(&graph, &saver, "empty-two").await;
    assert_eq!(blocked["plan_revision"], 2, "{}", blocked["messages"]);
    assert!(
        blocked["objectives"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["status"] == "blocked"),
        "{}",
        blocked["objectives"]
    );
    let saved: Value = serde_json::from_str(
        &std::fs::read_to_string(root.path().join("workspace/run-a/plan/opplan.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(saved["revision"], 2);
    assert_eq!(saved["summary"]["blocked"], 2);
}

struct RecordingBumpModel {
    seen: Arc<Mutex<Vec<Vec<Value>>>>,
    calls: std::sync::atomic::AtomicUsize,
}

impl ChatModel for RecordingBumpModel {
    fn invoke(&self, request: ModelRequest) -> BoxFut<Result<Value, Fail>> {
        let seen = self.seen.clone();
        let turn = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Box::pin(async move {
            seen.lock().unwrap().push(request.messages);
            if turn == 0 {
                Ok(messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new("bump_plan", json!({}), "bump-1")],
                ))
            } else {
                Ok(messages::ai("done", None, &[]))
            }
        })
    }
}

#[tokio::test]
async fn opplan_revision_bump_preserves_model_prefix() {
    let seen: Arc<Mutex<Vec<Vec<Value>>>> = Arc::new(Mutex::new(Vec::new()));
    let objectives = vec![pending_objective("OBJ-001")];
    let updated = json!([{
        "id": "OBJ-001",
        "phase": "recon",
        "title": "Inspect",
        "description": "Collect evidence",
        "acceptance_criteria": ["host observed"],
        "priority": 1,
        "status": "in-progress"
    }]);
    let bump = quantum_agent_harness::prelude::tool_fn(
        "bump_plan",
        "update plan revision",
        json!({"type": "object", "properties": {}}),
        move |_, runtime| {
            let updated = updated.clone();
            async move {
                let updates = vec![
                    ("objectives".into(), CVal::json(updated)),
                    ("plan_revision".into(), CVal::json(json!(2))),
                    (
                        "messages".into(),
                        CVal::json(json!([
                            quantum_agent_harness::agents::messages::tool_message(
                                json!("updated"),
                                &runtime.tool_call_id,
                                Some("bump_plan"),
                                "success"
                            )
                        ])),
                    ),
                ];
                Ok::<_, Fail>(
                    quantum_agent_harness::quantum_agent_llm::tool::ToolOutput::Command(
                        quantum_agent_harness::quantum_agent::types::Command::new(
                            updates,
                            Vec::new(),
                        ),
                    ),
                )
            }
        },
    )
    .into_ref();
    let graph = Arc::new(
        create_quantum_agent(
            Arc::new(RecordingBumpModel {
                seen: seen.clone(),
                calls: std::sync::atomic::AtomicUsize::new(0),
            }),
            AgentOpts {
                system: Some(system_message(json!("Base system"))),
                tools: vec![bump],
                middleware: vec![
                    Arc::new(OpplanStateMiddleware::default()),
                    Arc::new(SeedPlan {
                        objectives: json!(objectives),
                    }),
                ],
                ..Default::default()
            },
        )
        .unwrap(),
    );
    let saver = quantum_agent_harness::prelude::Saver::memory();
    quantum_agent_harness::prelude::invoke_v2(
        &graph,
        &saver,
        "prefix-opplan",
        quantum_agent_harness::quantum_agent::pregel::Input::Value(json!({
            "messages": [messages::human("start", None)]
        })),
        &quantum_agent_harness::prelude::RunOpts::default(),
    )
    .await
    .unwrap();

    {
        let calls = seen.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(
            calls[0][0], calls[1][0],
            "system message mutated across revision bump"
        );
        assert!(
            calls[1].starts_with(&calls[0]),
            "turn 2 must extend turn 1 as a strict prefix"
        );
        assert!(messages::content_text(&calls[0][calls[0].len() - 1]).contains("Plan revision: 1"));
        assert!(messages::content_text(&calls[1][calls[1].len() - 1]).contains("Plan revision: 2"));
    }

    let state =
        quantum_agent_harness::prelude::get_state(&graph, &saver, "prefix-opplan", None, false)
            .await
            .unwrap()
            .values_json();
    assert!(
        !state["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|msg| messages::content_text(msg).contains("<OPPLAN_STATUS>")),
        "state messages must stay clean of replayed status blocks"
    );
}
