#[cfg(test)]
mod tests {
    use std::{
        collections::VecDeque,
        str::FromStr,
        sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        },
        time::Duration,
    };

    use axum::{
        Router,
        body::{Body, to_bytes},
        http::{Request, StatusCode},
    };
    use chrono::{Duration as ChronoDuration, Utc};
    use futures::future::{BoxFuture, FutureExt};
    use quantum_agent_harness::{
        prelude::{BackendRef, ChatModel, Fail, Graph, ModelInfo, StateBackend},
        quantum_agent::checkpoint::value::BoxFut,
        quantum_agent_llm::chat_model::ModelRequest,
    };
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use super::{SupportedWorkGraph, WorkGraphManifest, WorkQuantumRuntime};
    use crate::{
        agent::{AgentBuild, GraphObservationPolicy, build_agent_with_kg_observed},
        quantum_invocation::{QuantumInvocationError, QuantumInvoker, QuantumRuntimeBackend},
        sandbox::work_runtime::WorkRuntimeKey,
        work_service::{
            WorkExecutionRuntime, WorkServiceShutdown, local_router, router_with_execution_runtime,
        },
        work_store::{
            ApprovalPreview, ExpectedTurn, PinnedSandboxImage, ProcessInstanceId, QuantumEventKind,
            QuantumRunId, QuantumRunState, SandboxBindingInput, SandboxReconciliationClaimOutcome,
            ScopeDraft, StartExecution, StoredGraphPin, WorkId, WorkStore,
        },
    };

    const SECRET: [u8; 32] = [0x42; 32];
    const IMAGE: &str = "registry.example/decepticon@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const EXPECTED_WORK_V1_REVISION: &str =
        "f5a6e8229c609468dca54703fa5e79b2c5d6bd9a6a83f85504bd8486190244b4";

    struct CountingModel(Arc<AtomicUsize>);

    impl ChatModel for CountingModel {
        fn invoke(&self, _request: ModelRequest) -> BoxFut<std::result::Result<Value, Fail>> {
            self.0.fetch_add(1, Ordering::SeqCst);
            async { Ok(json!("ready")) }.boxed()
        }
    }

    struct ScriptedRuntimeBackend {
        keys: Mutex<VecDeque<WorkRuntimeKey>>,
        graph: Arc<Graph>,
        resolve_calls: Arc<AtomicUsize>,
    }

    impl QuantumRuntimeBackend for ScriptedRuntimeBackend {
        fn authorize<'a>(
            &'a self,
            _work_id: &'a WorkId,
            _intent_id: &'a str,
        ) -> BoxFuture<'a, Result<WorkRuntimeKey, QuantumInvocationError>> {
            async move {
                self.keys
                    .lock()
                    .expect("runtime key script")
                    .pop_front()
                    .ok_or(QuantumInvocationError::RuntimeAuthorization)
            }
            .boxed()
        }

        fn resolve<'a>(
            &'a self,
            pin: &'a StoredGraphPin,
            expected: &'a WorkRuntimeKey,
            _work_id: &'a WorkId,
            _intent_id: &'a str,
        ) -> BoxFuture<'a, Result<(WorkRuntimeKey, Arc<Graph>), QuantumInvocationError>> {
            async move {
                let key = self
                    .keys
                    .lock()
                    .expect("runtime key script")
                    .pop_front()
                    .ok_or(QuantumInvocationError::RuntimeAuthorization)?;
                if &key != expected {
                    return Err(QuantumInvocationError::RuntimeAuthorization);
                }
                self.resolve_calls.fetch_add(1, Ordering::SeqCst);
                SupportedWorkGraph::resolve(pin)?;
                Ok((key, self.graph.clone()))
            }
            .boxed()
        }
    }

    struct Fixture {
        _home: tempfile::TempDir,
        store: WorkStore,
        work_id: WorkId,
        intent_id: String,
        key: WorkRuntimeKey,
    }

    async fn fixture() -> Fixture {
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        let work = store
            .create_from_first_message("work-quantum-route", "Assess execution.test")
            .await
            .unwrap();
        store.provision(&work.id).await.unwrap();
        let turn = store
            .claim_intake_turn(&work.id, "test-model")
            .await
            .unwrap()
            .unwrap();
        store
            .complete_intake_turn(&turn, "Review the approved execution scope")
            .await
            .unwrap();
        let now = Utc::now();
        let candidate = store
            .propose_roe_draft(
                &work.id,
                &ScopeDraft {
                    client: "Synthetic client".into(),
                    authorization_reference: "AUTH-WORK-QUANTUM-1".into(),
                    start_date: (now - ChronoDuration::days(1)).date_naive().to_string(),
                    end_date: (now + ChronoDuration::days(1)).date_naive().to_string(),
                    testing_window: "UTC".into(),
                    engagement_type: "external".into(),
                    in_scope: vec!["execution.test".into()],
                    out_of_scope: vec![],
                    authorized_windows: vec![[
                        (now - ChronoDuration::hours(1)).to_rfc3339(),
                        (now + ChronoDuration::hours(1)).to_rfc3339(),
                    ]],
                    prohibited_actions: vec![],
                    permitted_actions: vec![],
                },
                &ExpectedTurn {
                    id: turn.id,
                    sequence: turn.sequence,
                },
                None,
            )
            .await
            .unwrap();
        let approval = store
            .approve_roe(
                &work.id,
                &ApprovalPreview {
                    candidate_id: candidate.id.clone(),
                    candidate_version: candidate.version,
                    turn_id: candidate.turn_id.clone(),
                    turn_sequence: candidate.turn_sequence,
                    document_sha256: candidate.document_sha256.clone(),
                    policy_sha256: candidate.policy_sha256.clone(),
                },
                "00000000-0000-4000-8000-000000000111",
            )
            .await
            .unwrap();
        let intent = store
            .claim_execution_intent(
                &work.id,
                &StartExecution {
                    client_request_id: "work-quantum-execution".into(),
                    expected_candidate_id: candidate.id,
                    expected_candidate_version: candidate.version,
                    expected_turn_id: candidate.turn_id,
                    expected_turn_sequence: candidate.turn_sequence,
                    expected_operator_action_id: approval.operator_action_id,
                    expected_roe_sha256: candidate.document_sha256,
                    expected_policy_sha256: candidate.policy_sha256,
                },
                &PinnedSandboxImage::parse(IMAGE).unwrap(),
            )
            .await
            .unwrap();
        let claim = match store.claim_sandbox_reconciliation(&work.id).await.unwrap() {
            SandboxReconciliationClaimOutcome::Claimed(claim) => claim,
            SandboxReconciliationClaimOutcome::Admitted(_) => panic!("unexpected binding"),
        };
        let (workspace_name, sandbox_name) = claim.resource_names();
        let binding = store
            .commit_sandbox_binding(
                &claim,
                &SandboxBindingInput {
                    workspace_id: "workspace-work-quantum".into(),
                    workspace_name,
                    sandbox_id: "sandbox-work-quantum".into(),
                    sandbox_name,
                    runtime_generation: "generation-work-quantum".into(),
                    effective_policy_version: 1,
                    effective_policy_sha256: intent.policy_sha256.clone(),
                    image_evidence: Some(intent.sandbox_image.as_str().into()),
                },
            )
            .await
            .unwrap();
        store
            .bound_sandbox_authorization(&work.id, &intent.id)
            .await
            .unwrap();
        let key = WorkRuntimeKey {
            work_id: work.id.clone(),
            intent_id: intent.id.clone(),
            binding_digest: binding.binding_digest,
            runtime_generation: binding.runtime_generation,
        };
        Fixture {
            _home: home,
            store,
            work_id: work.id,
            intent_id: intent.id,
            key,
        }
    }

    fn runtime(
        fixture: &Fixture,
        keys: Vec<WorkRuntimeKey>,
        model_effects: Arc<AtomicUsize>,
        resolve_calls: Arc<AtomicUsize>,
    ) -> Arc<WorkQuantumRuntime> {
        let graph = build_agent_with_kg_observed(
            AgentBuild {
                model: Arc::new(CountingModel(model_effects)),
                role: "decepticon".into(),
                system_prompt: "Production route observation test".into(),
                backend: Arc::new(StateBackend) as BackendRef,
                subagents: vec![],
                tools: vec![],
                model_info: ModelInfo::default(),
                step_budget: None,
                budget: None,
                sandbox_notification: None,
                model_override: None,
                run_controls: None,
            },
            None,
            GraphObservationPolicy::RuntimeEventsOnly,
        )
        .unwrap();
        let backend = Arc::new(ScriptedRuntimeBackend {
            keys: Mutex::new(keys.into()),
            graph: Arc::new(graph),
            resolve_calls,
        });
        let invoker = QuantumInvoker::new(
            fixture.store.clone(),
            ProcessInstanceId::new(),
            backend,
            WorkServiceShutdown::new(),
        )
        .unwrap();
        Arc::new(WorkQuantumRuntime::new(
            fixture.store.clone(),
            SupportedWorkGraph::WorkV1.pin(),
            invoker,
        ))
    }

    fn invocation_uri(fixture: &Fixture) -> String {
        format!(
            "/v1/works/{}/execution-intents/{}/quantum-invocations",
            fixture.work_id.as_str(),
            fixture.intent_id
        )
    }

    fn post(uri: &str, body: Value, authenticated: bool) -> Request<Body> {
        let mut request = Request::builder()
            .method("POST")
            .uri(uri)
            .header("content-type", "application/json");
        if authenticated {
            request = request.header("x-decepticon-work-auth", "42".repeat(32));
        }
        request.body(Body::from(body.to_string())).unwrap()
    }

    async fn json(router: Router, request: Request<Body>) -> (StatusCode, Value) {
        let response = router.oneshot(request).await.unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), 1_048_576).await.unwrap();
        (status, serde_json::from_slice(&body).unwrap())
    }

    async fn terminal(store: &WorkStore, id: &QuantumRunId) {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let state = store.quantum_run(id).await.unwrap().unwrap().state;
                if matches!(
                    state,
                    QuantumRunState::Completed
                        | QuantumRunState::Retryable
                        | QuantumRunState::Failed
                        | QuantumRunState::Cancelled
                        | QuantumRunState::OutcomeUnknown
                ) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn configured_production_router_runs_pinned_graph_and_redacts_durable_events() {
        let fixture = fixture().await;
        let model_effects = Arc::new(AtomicUsize::new(0));
        let resolves = Arc::new(AtomicUsize::new(0));
        let quantum = runtime(
            &fixture,
            vec![fixture.key.clone(), fixture.key.clone()],
            model_effects.clone(),
            resolves.clone(),
        );
        let router = router_with_execution_runtime(
            fixture.store.clone(),
            SECRET,
            WorkExecutionRuntime::default().with_quantum_runtime(quantum),
        );
        let (status, started) = json(
            router.clone(),
            post(
                &invocation_uri(&fixture),
                json!({"request_id":"00000000-0000-4000-8000-000000000121","operation":"start"}),
                true,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{started}");
        let id = QuantumRunId::from_str(started["run_id"].as_str().unwrap()).unwrap();
        terminal(&fixture.store, &id).await;
        let run = fixture.store.quantum_run(&id).await.unwrap().unwrap();
        assert_eq!(
            run.graph,
            StoredGraphPin::from(&SupportedWorkGraph::WorkV1.pin())
        );
        assert_eq!(model_effects.load(Ordering::SeqCst), 1);
        assert_eq!(resolves.load(Ordering::SeqCst), 1);

        let response = router
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "/v1/works/{}/execution-intents/{}/quantum-run?page_size=100",
                        fixture.work_id.as_str(),
                        fixture.intent_id
                    ))
                    .header("x-decepticon-work-auth", "42".repeat(32))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), 1_048_576).await.unwrap();
        let text = String::from_utf8(body.to_vec()).unwrap();
        let readback: Value = serde_json::from_slice(&body).unwrap();
        assert!(!text.contains("payload"));
        assert!(!text.contains("sha256"));
        assert!(
            readback["events"]
                .as_array()
                .is_some_and(|events| !events.is_empty())
        );
        assert!(!fixture._home.path().join("workspace/events.jsonl").exists());
    }

    #[tokio::test]
    async fn production_endpoint_rejects_client_authority_fields() {
        let fixture = fixture().await;
        let quantum = runtime(
            &fixture,
            vec![],
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        );
        let router = router_with_execution_runtime(
            fixture.store.clone(),
            SECRET,
            WorkExecutionRuntime::default().with_quantum_runtime(quantum),
        );
        for forbidden in ["graph", "binding", "workspace_path", "run_opts"] {
            let mut body =
                json!({"request_id":"00000000-0000-4000-8000-000000000122","operation":"start"});
            body[forbidden] = json!("client-controlled");
            let (status, response) =
                json(router.clone(), post(&invocation_uri(&fixture), body, true)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{forbidden}: {response}");
            assert_eq!(response, json!({"code":"invalid_input"}));
        }
    }

    #[tokio::test]
    async fn canonical_manifest_pin_is_known_and_unsupported_stored_pin_is_not_dispatched() {
        let fixture = fixture().await;
        let supported = SupportedWorkGraph::WorkV1.manifest();
        assert_eq!(
            supported.observation_policy_revision,
            GraphObservationPolicy::RuntimeEventsOnly.revision()
        );
        assert_eq!(
            supported.pin().unwrap().revision_sha256().as_str(),
            EXPECTED_WORK_V1_REVISION
        );
        let changed = WorkGraphManifest {
            tool_contract_revision: "work-binding-tools-v2".into(),
            ..supported.clone()
        };
        assert_ne!(supported.pin().unwrap(), changed.pin().unwrap());
        let authorization = fixture
            .store
            .bound_sandbox_authorization(&fixture.work_id, &fixture.intent_id)
            .await
            .unwrap();
        let run = fixture
            .store
            .ensure_quantum_run(&authorization, &changed.pin().unwrap())
            .await
            .unwrap();
        let reopened = fixture.store.quantum_run(&run.id).await.unwrap().unwrap();
        assert_eq!(
            reopened.graph,
            StoredGraphPin::from(&changed.pin().unwrap())
        );
        let model_effects = Arc::new(AtomicUsize::new(0));
        let resolves = Arc::new(AtomicUsize::new(0));
        let quantum = runtime(
            &fixture,
            vec![fixture.key.clone(), fixture.key.clone()],
            model_effects.clone(),
            resolves.clone(),
        );
        let router = router_with_execution_runtime(
            fixture.store.clone(),
            SECRET,
            WorkExecutionRuntime::default().with_quantum_runtime(quantum),
        );
        let (status, started) = json(
            router,
            post(
                &invocation_uri(&fixture),
                json!({"request_id":"00000000-0000-4000-8000-000000000125","operation":"start"}),
                true,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{started}");
        assert_eq!(started["run_id"], run.id.to_string());
        terminal(&fixture.store, &run.id).await;
        let rejected = fixture.store.quantum_run(&run.id).await.unwrap().unwrap();
        assert_eq!(rejected.state, QuantumRunState::Retryable);
        assert_eq!(rejected.graph, reopened.graph);
        assert_eq!(model_effects.load(Ordering::SeqCst), 0);
        assert_eq!(resolves.load(Ordering::SeqCst), 1);
        let events = fixture
            .store
            .quantum_run_events(&run.id, 0, std::num::NonZeroU16::new(100).unwrap())
            .await
            .unwrap();
        assert_eq!(
            events.events.last().map(|event| event.kind),
            Some(QuantumEventKind::FailedBeforeDispatch)
        );
        assert_eq!(
            events.events.last().unwrap().payload["reason"],
            "graph_resolution_failed"
        );
    }

    #[tokio::test]
    async fn second_attach_binding_change_closes_claim_before_graph_resolution() {
        let fixture = fixture().await;
        let model_effects = Arc::new(AtomicUsize::new(0));
        let resolves = Arc::new(AtomicUsize::new(0));
        let mut changed = fixture.key.clone();
        changed.runtime_generation = "generation-revoked".into();
        let quantum = runtime(
            &fixture,
            vec![fixture.key.clone(), changed],
            model_effects.clone(),
            resolves.clone(),
        );
        let router = router_with_execution_runtime(
            fixture.store.clone(),
            SECRET,
            WorkExecutionRuntime::default().with_quantum_runtime(quantum),
        );
        let (status, started) = json(
            router,
            post(
                &invocation_uri(&fixture),
                json!({"request_id":"00000000-0000-4000-8000-000000000123","operation":"start"}),
                true,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{started}");
        let id = QuantumRunId::from_str(started["run_id"].as_str().unwrap()).unwrap();
        terminal(&fixture.store, &id).await;
        let run = fixture.store.quantum_run(&id).await.unwrap().unwrap();
        assert_eq!(run.state, QuantumRunState::Retryable);
        assert_eq!(model_effects.load(Ordering::SeqCst), 0);
        assert_eq!(resolves.load(Ordering::SeqCst), 0);
        let events = fixture
            .store
            .quantum_run_events(&id, 0, std::num::NonZeroU16::new(100).unwrap())
            .await
            .unwrap();
        assert_eq!(
            events.events.last().map(|event| event.kind),
            Some(QuantumEventKind::FailedBeforeDispatch)
        );
    }

    #[tokio::test]
    async fn http_and_local_routes_share_runtime_and_idempotent_request() {
        let fixture = fixture().await;
        let model_effects = Arc::new(AtomicUsize::new(0));
        let quantum = runtime(
            &fixture,
            vec![fixture.key.clone(), fixture.key.clone()],
            model_effects.clone(),
            Arc::new(AtomicUsize::new(0)),
        );
        let execution = WorkExecutionRuntime::default().with_quantum_runtime(quantum);
        let http = router_with_execution_runtime(fixture.store.clone(), SECRET, execution.clone());
        let local = local_router(fixture.store.clone(), None, execution);
        let body = json!({"request_id":"00000000-0000-4000-8000-000000000124","operation":"start"});
        let (http_status, http_view) =
            json(http, post(&invocation_uri(&fixture), body.clone(), true)).await;
        assert_eq!(http_status, StatusCode::OK, "{http_view}");
        let id = QuantumRunId::from_str(http_view["run_id"].as_str().unwrap()).unwrap();
        terminal(&fixture.store, &id).await;
        let (local_status, local_view) =
            json(local, post(&invocation_uri(&fixture), body, false)).await;
        assert_eq!(local_status, StatusCode::OK, "{local_view}");
        assert_eq!(http_view["run_id"], local_view["run_id"]);
        assert_eq!(model_effects.load(Ordering::SeqCst), 1);
    }
}
