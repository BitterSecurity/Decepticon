use super::*;
use quantum_agent_harness::agents::{AgentOpts, create_quantum_agent};
use quantum_agent_harness::prelude::{
    ChatModel, GenericFakeChatModel, RunOpts, Saver, SubAgentMiddleware, invoke_v2, messages,
    tool_fn,
};
use quantum_agent_harness::quantum_agent::checkpoint::value::BoxFut;
use quantum_agent_harness::quantum_agent::pregel::Input;
use quantum_agent_harness::quantum_agent_llm::chat_model::ModelRequest;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

struct CapturingModel(Arc<Mutex<Vec<Value>>>);
struct ParentModel(AtomicUsize);

struct LegacySeed;
struct LaterUnboundPlan(AtomicUsize);

impl Middleware for LegacySeed {
    fn name(&self) -> String {
        "LegacySeed".into()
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
            Ok(Some(vec![(
                "objectives".into(),
                json!([{"id":"OBJ-1","workflow_stage":null}]),
            )]))
        })
    }
}

impl Middleware for LaterUnboundPlan {
    fn name(&self) -> String {
        "LaterUnboundPlan".into()
    }
    fn has_before_agent(&self) -> bool {
        true
    }
    fn before_agent<'a>(
        &'a self,
        _state: &'a Map<String, Value>,
        _ctx: &'a NodeCtx,
    ) -> Fut<'a, Result<HookOut, Fail>> {
        let turn = self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            Ok((turn > 0).then(|| {
                vec![(
                    "objectives".into(),
                    json!([{"id":"OBJ-1","workflow_stage":null}]),
                )]
            }))
        })
    }
}

impl ChatModel for ParentModel {
    fn invoke(&self, _request: ModelRequest) -> BoxFut<Result<Value, Fail>> {
        let call = self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            if call == 1 {
                Ok(messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(
                        "task",
                        json!({"description":"inspect","subagent_type":"recon"}),
                        "task-1",
                    )],
                ))
            } else {
                Ok(messages::ai("ready", None, &[]))
            }
        })
    }
}

impl ChatModel for CapturingModel {
    fn invoke(&self, request: ModelRequest) -> BoxFut<Result<Value, Fail>> {
        let seen = self.0.clone();
        Box::pin(async move {
            *seen.lock().expect("capture lock") = request.messages;
            Ok(messages::ai("ready", None, &[]))
        })
    }
}

#[tokio::test]
async fn model_receives_role_scoped_workflow_contract() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let graph = create_quantum_agent(
        Arc::new(CapturingModel(seen.clone())),
        AgentOpts {
            middleware: vec![Arc::new(WorkflowMiddleware::bundled("recon").unwrap())],
            ..Default::default()
        },
    )
    .unwrap();
    let graph = Arc::new(graph);
    invoke_v2(
        &graph,
        &Saver::memory(),
        "scoped-contract",
        Input::Value(json!({"messages": [{"role":"user","content":"inspect"}]})),
        &RunOpts {
            context: Some(json!({"workflow_id":"red-team"})),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let expected = WorkflowCatalog::bundled()
        .unwrap()
        .resolve("red-team", None)
        .unwrap()
        .validate()
        .unwrap()
        .compile("recon")
        .unwrap();
    let seen = seen.lock().unwrap();
    let system = messages::content_text(&seen[0]);
    assert!(system.contains(&expected));
}

#[tokio::test]
async fn new_unselected_conversation_has_no_workflow_pin() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let graph = create_quantum_agent(
        Arc::new(CapturingModel(seen.clone())),
        AgentOpts {
            middleware: vec![Arc::new(WorkflowMiddleware::bundled("decepticon").unwrap())],
            ..Default::default()
        },
    )
    .unwrap();
    let result = Arc::new(graph)
        .invoke(json!({"messages": [{"role":"user","content":"hello"}]}))
        .await
        .unwrap();
    assert!(
        result
            .value
            .get("workflow_snapshot")
            .is_none_or(Value::is_null)
    );
    assert_eq!(result.value["workflow_unselected"], true);
    assert!(!messages::content_text(&seen.lock().unwrap()[0]).contains("<workflow-contract>"));
}

#[tokio::test]
async fn unselected_conversation_keeps_ordinary_tools_available() {
    let read = tool_fn(
        "read_status",
        "Read synthetic status",
        json!({"type":"object","properties":{}}),
        |_, _| async { Ok::<_, Fail>("status available") },
    )
    .into_ref();
    let model = Arc::new(GenericFakeChatModel::new([
        messages::ai(
            "",
            None,
            &[messages::ToolCall::new(
                "read_status",
                json!({}),
                "status-1",
            )],
        ),
        messages::ai("done", None, &[]),
    ]));
    let graph = create_quantum_agent(
        model,
        AgentOpts {
            tools: vec![read],
            middleware: vec![Arc::new(WorkflowMiddleware::bundled("decepticon").unwrap())],
            ..Default::default()
        },
    )
    .unwrap();
    let result = Arc::new(graph)
        .invoke(json!({"messages":[{"role":"user","content":"status"}]}))
        .await
        .unwrap();
    assert!(
        result
            .value
            .get("workflow_snapshot")
            .is_none_or(Value::is_null)
    );
    assert!(
        result.value["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| {
                message["tool_call_id"] == "status-1"
                    && messages::content_text(message).contains("status available")
            })
    );
}

#[tokio::test]
async fn unselected_resume_with_opplan_does_not_become_legacy_red_team() {
    let graph = Arc::new(
        create_quantum_agent(
            Arc::new(GenericFakeChatModel::new([json!("first"), json!("second")])),
            AgentOpts {
                middleware: vec![
                    Arc::new(LaterUnboundPlan(AtomicUsize::new(0))),
                    Arc::new(WorkflowMiddleware::bundled("decepticon").unwrap()),
                ],
                ..Default::default()
            },
        )
        .unwrap(),
    );
    let saver = Saver::memory();
    let input = Input::Value(json!({"messages":[{"role":"user","content":"continue"}]}));
    let first = invoke_v2(
        &graph,
        &saver,
        "unselected-plan",
        input.clone(),
        &RunOpts::default(),
    )
    .await
    .unwrap();
    assert_eq!(first.value["workflow_unselected"], true);
    let resumed = invoke_v2(
        &graph,
        &saver,
        "unselected-plan",
        input,
        &RunOpts::default(),
    )
    .await
    .unwrap();
    assert!(
        resumed
            .value
            .get("workflow_snapshot")
            .is_none_or(Value::is_null)
    );
    assert_eq!(resumed.value["objectives"][0]["id"], "OBJ-1");
}

#[tokio::test]
async fn later_trusted_selection_pins_an_unselected_conversation() {
    let graph = Arc::new(
        create_quantum_agent(
            Arc::new(GenericFakeChatModel::new([json!("first"), json!("second")])),
            AgentOpts {
                middleware: vec![Arc::new(WorkflowMiddleware::bundled("decepticon").unwrap())],
                ..Default::default()
            },
        )
        .unwrap(),
    );
    let saver = Saver::memory();
    let input = Input::Value(json!({"messages":[{"role":"user","content":"hello"}]}));
    let first = invoke_v2(
        &graph,
        &saver,
        "later-choice",
        input.clone(),
        &RunOpts::default(),
    )
    .await
    .unwrap();
    assert!(
        first
            .value
            .get("workflow_snapshot")
            .is_none_or(Value::is_null)
    );
    let selected = invoke_v2(
        &graph,
        &saver,
        "later-choice",
        input,
        &RunOpts {
            context: Some(json!({"workflow_id":"pentest"})),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let pin: WorkflowSnapshot =
        serde_json::from_str(selected.value["workflow_snapshot"].as_str().unwrap()).unwrap();
    assert_eq!(pin.id, "pentest");
}

#[tokio::test]
async fn graph_pins_selected_workflow_outside_external_input() {
    let model = Arc::new(GenericFakeChatModel::new([json!("ready"), json!("again")]));
    let graph = Arc::new(
        create_quantum_agent(
            model,
            AgentOpts {
                middleware: vec![Arc::new(WorkflowMiddleware::bundled("decepticon").unwrap())],
                ..Default::default()
            },
        )
        .unwrap(),
    );
    let saver = Saver::memory();
    let input = Input::Value(json!({
        "messages": [{"role":"user","content":"inspect"}],
        "workflow_snapshot":"attacker pin",
        "objectives":[{"id":"attacker objective"}]
    }));
    let opts = RunOpts {
        context: Some(json!({"workflow_id":"pentest"})),
        ..Default::default()
    };
    let first = invoke_v2(&graph, &saver, "pinned-workflow", input.clone(), &opts)
        .await
        .unwrap();
    let first_pin = first.value["workflow_snapshot"].as_str().unwrap();
    let snapshot: WorkflowSnapshot = serde_json::from_str(first_pin).unwrap();
    assert_eq!(snapshot.id, "pentest");
    assert!(snapshot.validate().is_ok());
    assert!(first.value.get("objectives").is_none_or(Value::is_null));

    let resumed = invoke_v2(&graph, &saver, "pinned-workflow", input.clone(), &opts)
        .await
        .unwrap();
    assert_eq!(
        resumed.value["workflow_snapshot"],
        first.value["workflow_snapshot"]
    );
    assert!(resumed.value.get("objectives").is_none_or(Value::is_null));

    let changed = RunOpts {
        context: Some(json!({"workflow_id":"red-team"})),
        ..Default::default()
    };
    assert!(
        invoke_v2(&graph, &saver, "pinned-workflow", input, &changed)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn legacy_opplan_checkpoint_receives_policy_only_pin() {
    let graph = Arc::new(
        create_quantum_agent(
            Arc::new(GenericFakeChatModel::new([json!("ready"), json!("again")])),
            AgentOpts {
                middleware: vec![
                    Arc::new(LegacySeed),
                    Arc::new(WorkflowMiddleware::bundled("decepticon").unwrap()),
                ],
                ..Default::default()
            },
        )
        .unwrap(),
    );
    let input = Input::Value(json!({"messages":[{"role":"user","content":"continue"}]}));
    let saver = Saver::memory();
    let result = invoke_v2(
        &graph,
        &saver,
        "legacy-plan",
        input.clone(),
        &RunOpts::default(),
    )
    .await
    .unwrap();
    let pin: WorkflowSnapshot =
        serde_json::from_str(result.value["workflow_snapshot"].as_str().unwrap()).unwrap();
    assert_eq!(pin.version, "2-legacy");
    assert!(pin.validate().unwrap().metadata.stages.is_empty());
    let resumed = invoke_v2(
        &graph,
        &saver,
        "legacy-plan",
        input.clone(),
        &RunOpts::default(),
    )
    .await
    .unwrap();
    assert_eq!(
        resumed.value["workflow_snapshot"],
        result.value["workflow_snapshot"]
    );

    let rejected = invoke_v2(
        &graph,
        &Saver::memory(),
        "legacy-explicit-version",
        input,
        &RunOpts {
            context: Some(json!({"workflow_id":"red-team","workflow_version":"2"})),
            ..Default::default()
        },
    )
    .await;
    assert!(rejected.is_err());
}

#[tokio::test]
async fn planning_pin_is_separate_and_rejects_execution_workflows() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let graph = Arc::new(
        create_quantum_agent(
            Arc::new(CapturingModel(seen.clone())),
            AgentOpts {
                middleware: vec![Arc::new(WorkflowMiddleware::bundled_planning().unwrap())],
                ..Default::default()
            },
        )
        .unwrap(),
    );
    let saver = Saver::memory();
    let input = Input::Value(json!({
        "messages":[{"role":"user","content":"draft"}],
        "planning_workflow_snapshot":"attacker pin"
    }));
    let first = invoke_v2(
        &graph,
        &saver,
        "planning-workflow",
        input.clone(),
        &RunOpts {
            context: Some(json!({"workflow_id":"pentest"})),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let pin = first.value["planning_workflow_snapshot"].as_str().unwrap();
    let snapshot: WorkflowSnapshot = serde_json::from_str(pin).unwrap();
    assert_eq!(snapshot.id, "planning");
    assert!(
        first
            .value
            .get("workflow_snapshot")
            .is_none_or(Value::is_null)
    );
    let system = messages::content_text(&seen.lock().unwrap()[0]);
    assert!(system.contains(&snapshot.validate().unwrap().compile("soundwave").unwrap()));
    let resumed = invoke_v2(
        &graph,
        &saver,
        "planning-workflow",
        input,
        &RunOpts::default(),
    )
    .await
    .unwrap();
    assert_eq!(
        resumed.value["planning_workflow_snapshot"],
        first.value["planning_workflow_snapshot"]
    );

    let execution_pin = serde_json::to_string(
        WorkflowCatalog::bundled()
            .unwrap()
            .resolve("pentest", None)
            .unwrap(),
    )
    .unwrap();
    let rejected = invoke_v2(
        &graph,
        &Saver::memory(),
        "wrong-purpose",
        Input::Value(json!({"messages":[{"role":"user","content":"draft"}]})),
        &RunOpts {
            context: Some(json!({"planning_workflow_snapshot":execution_pin})),
            ..Default::default()
        },
    )
    .await;
    assert!(rejected.is_err());
}

#[tokio::test]
async fn resumed_parent_passes_its_pinned_workflow_to_specialist() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let child = Arc::new(
        create_quantum_agent(
            Arc::new(CapturingModel(seen.clone())),
            AgentOpts {
                middleware: vec![Arc::new(WorkflowMiddleware::bundled("recon").unwrap())],
                ..Default::default()
            },
        )
        .unwrap(),
    );
    assert!(
        !child
            .input_keys
            .iter()
            .any(|key| key == "workflow_snapshot")
    );
    let specialist =
        inherit_protected_state(CompiledSubAgent::new("recon", "recon", child.clone()));
    assert!(
        specialist
            .graph
            .input_keys
            .iter()
            .any(|key| key == "workflow_snapshot")
    );
    assert!(
        !child
            .input_keys
            .iter()
            .any(|key| key == "workflow_snapshot")
    );
    let parent = Arc::new(
        create_quantum_agent(
            Arc::new(ParentModel(AtomicUsize::new(0))),
            AgentOpts {
                middleware: vec![
                    Arc::new(WorkflowMiddleware::bundled("decepticon").unwrap()),
                    Arc::new(SubAgentMiddleware {
                        subagents: vec![specialist],
                        private_keys: vec![],
                        task_description: None,
                        fork_task: None,
                    }),
                ],
                ..Default::default()
            },
        )
        .unwrap(),
    );
    let saver = Saver::memory();
    let input = Input::Value(json!({"messages":[{"role":"user","content":"inspect"}]}));
    let first = invoke_v2(
        &parent,
        &saver,
        "parent-workflow",
        input.clone(),
        &RunOpts {
            context: Some(json!({"workflow_id":"pentest"})),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let pin = first.value["workflow_snapshot"].as_str().unwrap();
    let selected: WorkflowSnapshot = serde_json::from_str(pin).unwrap();
    assert_eq!(selected.id, "pentest");
    invoke_v2(
        &parent,
        &saver,
        "parent-workflow",
        input,
        &RunOpts::default(),
    )
    .await
    .unwrap();
    let seen = seen.lock().unwrap();
    let system = messages::content_text(&seen[0]);
    assert!(system.contains(&selected.validate().unwrap().compile("recon").unwrap()));
}
