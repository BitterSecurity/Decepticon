use std::{
    io::{BufRead, BufReader, Read, Write},
    net::Ipv4Addr,
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::Duration,
};

use chrono::{Duration as ChronoDuration, Utc};
use decepticon_quantum_runtime::{
    sandbox::work_reconciliation::{ReconcileOutcome, ReconcileRetryReason},
    work_service::{
        self, ExecutionIntentView, FirstMessageView, IntakeStatusView, IntakeTurnView,
        ReconciliationRunner, RoeApprovalView, RoeCandidateView, SandboxAdmissionView,
        WorkDraftView, WorkExecutionRuntime, WorkView,
    },
    work_store::{
        ApprovalPreview, ExpectedTurn, PinnedSandboxImage, SandboxAttentionReason,
        SandboxBindingInput, ScopeDraft, StartExecution, WorkId, WorkStore, WorkStoreError,
    },
};
use futures::future::BoxFuture;
use reqwest::{Client, StatusCode};
use serde_json::json;
use tokio::task::JoinHandle;

#[cfg(unix)]
use std::os::unix::ffi::OsStringExt;

const SECRET: [u8; 32] = [0x42; 32];
const SANDBOX_IMAGE: &str = "ghcr.io/bittersecurity/decepticon-sandbox@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

async fn serve(home: &Path) -> (String, JoinHandle<()>) {
    let store = WorkStore::open(home).await.expect("open work store");
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("bind loopback");
    let url = format!("http://{}", listener.local_addr().expect("address"));
    let task = tokio::spawn(async move {
        axum::serve(listener, work_service::router(store, SECRET))
            .await
            .expect("serve work protocol");
    });
    (url, task)
}

async fn serve_with_execution_image(
    store: WorkStore,
    image: PinnedSandboxImage,
) -> (String, JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("bind loopback");
    let url = format!("http://{}", listener.local_addr().expect("address"));
    let task = tokio::spawn(async move {
        axum::serve(
            listener,
            work_service::router_with_execution_image(store, SECRET, image),
        )
        .await
        .expect("serve configured work protocol");
    });
    (url, task)
}

async fn serve_with_execution_runtime(
    store: WorkStore,
    execution: WorkExecutionRuntime,
) -> (String, JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("bind loopback");
    let url = format!("http://{}", listener.local_addr().expect("address"));
    let task = tokio::spawn(async move {
        axum::serve(
            listener,
            work_service::router_with_execution_runtime(store, SECRET, execution),
        )
        .await
        .expect("serve configured work protocol");
    });
    (url, task)
}

fn runner<F>(callback: F) -> ReconciliationRunner
where
    F: Fn(
            WorkStore,
            decepticon_quantum_runtime::work_store::SandboxReconciliationClaim,
        ) -> BoxFuture<'static, Result<ReconcileOutcome, WorkStoreError>>
        + Send
        + Sync
        + 'static,
{
    Arc::new(callback)
}

struct ApprovedExecution {
    store: WorkStore,
    work_id: WorkId,
    request: StartExecution,
}

async fn approved_execution(home: &Path, live: bool) -> ApprovedExecution {
    let store = WorkStore::open(home).await.unwrap();
    let work = store
        .create_from_first_message("execution-work", "Assess execution.test")
        .await
        .unwrap();
    store.provision(&work.id).await.unwrap();
    let turn = store
        .claim_intake_turn(&work.id, "test-model")
        .await
        .unwrap()
        .unwrap();
    store
        .complete_intake_turn(&turn, "Review execution scope")
        .await
        .unwrap();
    let now = Utc::now();
    let (window_start, window_end) = if live {
        (
            now - ChronoDuration::hours(1),
            now + ChronoDuration::hours(1),
        )
    } else {
        (
            now - ChronoDuration::hours(2),
            now - ChronoDuration::hours(1),
        )
    };
    let candidate = store
        .propose_roe_draft(
            &work.id,
            &ScopeDraft {
                client: "Synthetic client".into(),
                authorization_reference: "AUTH-HTTP-1".into(),
                start_date: (now - ChronoDuration::days(1)).date_naive().to_string(),
                end_date: (now + ChronoDuration::days(1)).date_naive().to_string(),
                testing_window: "UTC".into(),
                engagement_type: "external".into(),
                in_scope: vec!["execution.test".into()],
                out_of_scope: vec![],
                authorized_windows: vec![[window_start.to_rfc3339(), window_end.to_rfc3339()]],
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
            "00000000-0000-4000-8000-000000000061",
        )
        .await
        .unwrap();
    ApprovedExecution {
        store,
        work_id: work.id,
        request: StartExecution {
            client_request_id: "start-http-execution".into(),
            expected_candidate_id: candidate.id,
            expected_candidate_version: candidate.version,
            expected_turn_id: candidate.turn_id,
            expected_turn_sequence: candidate.turn_sequence,
            expected_operator_action_id: approval.operator_action_id,
            expected_roe_sha256: candidate.document_sha256,
            expected_policy_sha256: candidate.policy_sha256,
        },
    }
}

#[tokio::test]
async fn execution_intent_http_is_authenticated_configured_and_idempotent() {
    let home = tempfile::tempdir().unwrap();
    let ApprovedExecution {
        store,
        work_id,
        request,
    } = approved_execution(home.path(), true).await;
    let image = PinnedSandboxImage::parse(SANDBOX_IMAGE).unwrap();
    let (url, server) = serve_with_execution_image(store.clone(), image).await;
    let endpoint = format!("{url}/v1/works/{}/execution-intents", work_id.as_str());

    let denied = Client::new()
        .post(&endpoint)
        .json(&json!({"unexpected": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
    assert!(store.execution_intent(&work_id).await.unwrap().is_none());

    let unknown = client()
        .post(&endpoint)
        .json(&json!({
            "client_request_id": request.client_request_id,
            "expected_candidate_id": request.expected_candidate_id,
            "expected_candidate_version": request.expected_candidate_version,
            "expected_turn_id": request.expected_turn_id,
            "expected_turn_sequence": request.expected_turn_sequence,
            "expected_operator_action_id": request.expected_operator_action_id,
            "expected_roe_sha256": request.expected_roe_sha256,
            "expected_policy_sha256": request.expected_policy_sha256,
            "sandbox_image": SANDBOX_IMAGE
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(unknown.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        unknown.headers()[reqwest::header::CONTENT_TYPE],
        "application/json"
    );
    assert_eq!(
        unknown.json::<serde_json::Value>().await.unwrap(),
        json!({"code": "invalid_input"})
    );
    assert!(store.execution_intent(&work_id).await.unwrap().is_none());

    let created_response = client()
        .post(&endpoint)
        .json(&request)
        .send()
        .await
        .unwrap();
    assert_eq!(created_response.status(), StatusCode::OK);
    let created_json: serde_json::Value = created_response.json().await.unwrap();
    assert!(created_json.get("owner_nonce").is_none());
    let created: ExecutionIntentView = serde_json::from_value(created_json).unwrap();
    assert_eq!(created.work_id, work_id.as_str());
    assert_eq!(created.client_request_id, request.client_request_id);
    assert_eq!(created.candidate_id, request.expected_candidate_id);
    assert_eq!(
        created.candidate_version,
        request.expected_candidate_version
    );
    assert_eq!(created.turn_id, request.expected_turn_id);
    assert_eq!(created.turn_sequence, request.expected_turn_sequence);
    assert_eq!(
        created.operator_action_id,
        request.expected_operator_action_id
    );
    assert_eq!(created.roe_sha256, request.expected_roe_sha256);
    assert_eq!(created.policy_sha256, request.expected_policy_sha256);
    assert_eq!(created.sandbox_image, SANDBOX_IMAGE);

    let replayed: ExecutionIntentView = client()
        .post(&endpoint)
        .json(&request)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(replayed, created);

    let mut changed = request.clone();
    changed.client_request_id = "changed-start-http-execution".into();
    assert_eq!(
        client()
            .post(&endpoint)
            .json(&changed)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    server.abort();

    let reconciliation_before = store.sandbox_reconciliation(&work_id).await.unwrap();
    let (url, unconfigured) = serve(home.path()).await;
    let current: ExecutionIntentView = client()
        .get(format!(
            "{url}/v1/works/{}/execution-intents/current",
            work_id.as_str()
        ))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(current, created);
    assert_eq!(
        store.sandbox_reconciliation(&work_id).await.unwrap(),
        reconciliation_before
    );
    unconfigured.abort();
}

#[tokio::test]
async fn execution_intent_http_returns_json_not_found_for_missing_work() {
    let home = tempfile::tempdir().unwrap();
    let store = WorkStore::open(home.path()).await.unwrap();
    let (url, server) =
        serve_with_execution_image(store, PinnedSandboxImage::parse(SANDBOX_IMAGE).unwrap()).await;
    let missing = client()
        .post(format!(
            "{url}/v1/works/work-00000000-0000-0000-0000-000000000000/execution-intents"
        ))
        .json(&StartExecution {
            client_request_id: "missing-work-execution".into(),
            expected_candidate_id: "00000000-0000-4000-8000-000000000071".into(),
            expected_candidate_version: 1,
            expected_turn_id: "00000000-0000-4000-8000-000000000072".into(),
            expected_turn_sequence: 1,
            expected_operator_action_id: "00000000-0000-4000-8000-000000000073".into(),
            expected_roe_sha256: "a".repeat(64),
            expected_policy_sha256: "b".repeat(64),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        missing.headers()[reqwest::header::CONTENT_TYPE],
        "application/json"
    );
    assert_eq!(
        missing.json::<serde_json::Value>().await.unwrap(),
        json!({"code": "not_found"})
    );
    server.abort();
}

#[tokio::test]
async fn execution_intent_http_fails_closed_without_configuration_or_live_authorization() {
    let home = tempfile::tempdir().unwrap();
    let ApprovedExecution {
        store,
        work_id,
        request,
    } = approved_execution(home.path(), true).await;
    let (url, server) = serve(home.path()).await;
    let endpoint = format!("{url}/v1/works/{}/execution-intents", work_id.as_str());
    let unavailable = client()
        .post(&endpoint)
        .json(&request)
        .send()
        .await
        .unwrap();
    assert_eq!(unavailable.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        unavailable.json::<serde_json::Value>().await.unwrap(),
        json!({"code": "execution_not_configured"})
    );
    assert!(store.execution_intent(&work_id).await.unwrap().is_none());
    assert!(
        store
            .sandbox_reconciliation(&work_id)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        client()
            .get(format!("{endpoint}/current"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    server.abort();

    let expired_home = tempfile::tempdir().unwrap();
    let ApprovedExecution {
        store: expired_store,
        work_id: expired_id,
        request: expired_request,
    } = approved_execution(expired_home.path(), false).await;
    let (url, expired_server) = serve_with_execution_image(
        expired_store.clone(),
        PinnedSandboxImage::parse(SANDBOX_IMAGE).unwrap(),
    )
    .await;
    let response = client()
        .post(format!(
            "{url}/v1/works/{}/execution-intents",
            expired_id.as_str()
        ))
        .json(&expired_request)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PRECONDITION_FAILED);
    assert_eq!(
        response.json::<serde_json::Value>().await.unwrap(),
        json!({"code": "authorization_not_live"})
    );
    assert!(
        expired_store
            .execution_intent(&expired_id)
            .await
            .unwrap()
            .is_none()
    );
    expired_server.abort();
}

#[tokio::test]
async fn execution_admission_http_is_authenticated_and_reports_pending_without_a_runner() {
    let home = tempfile::tempdir().unwrap();
    let ApprovedExecution {
        store,
        work_id,
        request,
    } = approved_execution(home.path(), true).await;
    let intent = store
        .claim_execution_intent(
            &work_id,
            &request,
            &PinnedSandboxImage::parse(SANDBOX_IMAGE).unwrap(),
        )
        .await
        .unwrap();
    let before = store.sandbox_reconciliation(&work_id).await.unwrap();
    let (url, server) = serve(home.path()).await;
    let endpoint = format!(
        "{url}/v1/works/{}/execution-intents/{}/admission",
        work_id.as_str(),
        intent.id
    );

    let denied = Client::new().post(&endpoint).body("").send().await.unwrap();
    assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        store.sandbox_reconciliation(&work_id).await.unwrap(),
        before
    );

    let unavailable = client().post(&endpoint).body("").send().await.unwrap();
    assert_eq!(unavailable.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        unavailable.json::<serde_json::Value>().await.unwrap(),
        json!({"code": "execution_not_configured"})
    );
    assert_eq!(
        store.sandbox_reconciliation(&work_id).await.unwrap(),
        before
    );

    let current = client()
        .get(&endpoint)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<serde_json::Value>()
        .await
        .unwrap();
    assert_eq!(current["work_id"], work_id.as_str());
    assert_eq!(current["intent_id"], intent.id);
    assert_eq!(current["state"], "pending");
    assert_eq!(current["reason_code"], serde_json::Value::Null);
    assert!(current["created_at"].is_string());
    assert!(current["updated_at"].is_string());
    assert_eq!(
        store.sandbox_reconciliation(&work_id).await.unwrap(),
        before
    );
    server.abort();
}

#[tokio::test]
async fn execution_admission_rejects_body_and_stale_intent_before_dispatch() {
    let home = tempfile::tempdir().unwrap();
    let ApprovedExecution {
        store,
        work_id,
        request,
    } = approved_execution(home.path(), true).await;
    let intent = store
        .claim_execution_intent(
            &work_id,
            &request,
            &PinnedSandboxImage::parse(SANDBOX_IMAGE).unwrap(),
        )
        .await
        .unwrap();
    let before = store.sandbox_reconciliation(&work_id).await.unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let runner_calls = calls.clone();
    let execution = WorkExecutionRuntime::new(
        None,
        Some(runner(move |_store, _claim| {
            runner_calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async {
                Ok(ReconcileOutcome::Retryable(
                    ReconcileRetryReason::WorkspaceNotObserved,
                ))
            })
        })),
    );
    let (url, server) = serve_with_execution_runtime(store.clone(), execution).await;
    let endpoint = format!(
        "{url}/v1/works/{}/execution-intents/{}/admission",
        work_id.as_str(),
        intent.id
    );

    let invalid = client().post(&endpoint).body("{}").send().await.unwrap();
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        invalid.json::<serde_json::Value>().await.unwrap(),
        json!({"code": "invalid_input"})
    );
    let stale = client()
        .post(format!(
            "{url}/v1/works/{}/execution-intents/intent-00000000-0000-4000-8000-000000000099/admission",
            work_id.as_str()
        ))
        .body("")
        .send()
        .await
        .unwrap();
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    let missing = client()
        .post(format!(
            "{url}/v1/works/work-00000000-0000-4000-8000-000000000098/execution-intents/{}/admission",
            intent.id
        ))
        .body("")
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        store.sandbox_reconciliation(&work_id).await.unwrap(),
        before
    );
    server.abort();
}

#[tokio::test]
async fn execution_admission_maps_progress_and_gateway_retry_without_rotating_attempt() {
    for (reason, status, code) in [
        (
            ReconcileRetryReason::WorkspaceNotObserved,
            StatusCode::ACCEPTED,
            None,
        ),
        (
            ReconcileRetryReason::GatewayUnavailable,
            StatusCode::SERVICE_UNAVAILABLE,
            Some("gateway_unavailable"),
        ),
    ] {
        let home = tempfile::tempdir().unwrap();
        let ApprovedExecution {
            store,
            work_id,
            request,
        } = approved_execution(home.path(), true).await;
        let intent = store
            .claim_execution_intent(
                &work_id,
                &request,
                &PinnedSandboxImage::parse(SANDBOX_IMAGE).unwrap(),
            )
            .await
            .unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let runner_calls = calls.clone();
        let execution = WorkExecutionRuntime::new(
            None,
            Some(runner(move |_store, _claim| {
                runner_calls.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move { Ok(ReconcileOutcome::Retryable(reason)) })
            })),
        );
        let (url, server) = serve_with_execution_runtime(store.clone(), execution).await;
        let endpoint = format!(
            "{url}/v1/works/{}/execution-intents/{}/admission",
            work_id.as_str(),
            intent.id
        );
        let first = client().post(&endpoint).body("").send().await.unwrap();
        assert_eq!(first.status(), status);
        if let Some(code) = code {
            assert_eq!(
                first.json::<serde_json::Value>().await.unwrap(),
                json!({"code": code})
            );
        } else {
            assert_eq!(
                first.json::<SandboxAdmissionView>().await.unwrap().state,
                "reconciling"
            );
        }
        let attempt = store
            .sandbox_reconciliation(&work_id)
            .await
            .unwrap()
            .unwrap()
            .attempt_token;
        let second = client().post(&endpoint).body("").send().await.unwrap();
        assert_eq!(second.status(), status);
        assert_eq!(
            store
                .sandbox_reconciliation(&work_id)
                .await
                .unwrap()
                .unwrap()
                .attempt_token,
            attempt
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        server.abort();
    }
}

#[tokio::test]
async fn execution_admission_binds_once_and_replays_without_a_runner() {
    let home = tempfile::tempdir().unwrap();
    let ApprovedExecution {
        store,
        work_id,
        request,
    } = approved_execution(home.path(), true).await;
    let intent = store
        .claim_execution_intent(
            &work_id,
            &request,
            &PinnedSandboxImage::parse(SANDBOX_IMAGE).unwrap(),
        )
        .await
        .unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let runner_calls = calls.clone();
    let execution = WorkExecutionRuntime::new(
        None,
        Some(runner(move |store, claim| {
            runner_calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                let (workspace_name, sandbox_name) = claim.resource_names();
                let binding = store
                    .commit_sandbox_binding(
                        &claim,
                        &SandboxBindingInput {
                            workspace_id: "workspace-http".into(),
                            workspace_name,
                            sandbox_id: "sandbox-http".into(),
                            sandbox_name,
                            runtime_generation: "generation-http".into(),
                            effective_policy_version: 1,
                            effective_policy_sha256: claim.intent.policy_sha256.clone(),
                            image_evidence: Some(claim.intent.sandbox_image.as_str().into()),
                        },
                    )
                    .await?;
                Ok(ReconcileOutcome::Bound(Box::new(binding)))
            })
        })),
    );
    let (url, server) = serve_with_execution_runtime(store.clone(), execution).await;
    let endpoint = format!(
        "{url}/v1/works/{}/execution-intents/{}/admission",
        work_id.as_str(),
        intent.id
    );

    let admitted = client().post(&endpoint).body("").send().await.unwrap();
    assert_eq!(admitted.status(), StatusCode::OK);
    let admitted = admitted.json::<SandboxAdmissionView>().await.unwrap();
    assert_eq!(admitted.state, "admitted");
    let binding = store.sandbox_binding(&work_id).await.unwrap().unwrap();
    let runtime_endpoint = format!(
        "{url}/v1/works/{}/execution-intents/{}/runtime",
        work_id.as_str(),
        intent.id
    );
    let denied = Client::new()
        .post(&runtime_endpoint)
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
    let invalid = client()
        .post(&runtime_endpoint)
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        invalid.json::<serde_json::Value>().await.unwrap(),
        json!({"code": "invalid_input"})
    );
    let unattached = client()
        .post(&runtime_endpoint)
        .body("")
        .send()
        .await
        .unwrap();
    assert_eq!(unattached.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        unattached.json::<serde_json::Value>().await.unwrap(),
        json!({"code": "execution_not_configured"})
    );
    let current = client().get(&runtime_endpoint).send().await.unwrap();
    assert_eq!(current.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        current.json::<serde_json::Value>().await.unwrap(),
        json!({"code": "runtime_not_attached"})
    );
    server.abort();

    let (url, replay_server) =
        serve_with_execution_runtime(store.clone(), WorkExecutionRuntime::new(None, None)).await;
    let endpoint = format!(
        "{url}/v1/works/{}/execution-intents/{}/admission",
        work_id.as_str(),
        intent.id
    );
    let replay = client().post(&endpoint).body("").send().await.unwrap();
    assert_eq!(replay.status(), StatusCode::OK);
    assert_eq!(
        replay.json::<SandboxAdmissionView>().await.unwrap(),
        admitted
    );
    let current = client().get(&endpoint).send().await.unwrap();
    assert_eq!(current.status(), StatusCode::OK);
    assert_eq!(
        current.json::<SandboxAdmissionView>().await.unwrap(),
        admitted
    );
    assert_eq!(
        store.sandbox_binding(&work_id).await.unwrap().unwrap(),
        binding
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    replay_server.abort();
}

#[tokio::test]
async fn concurrent_execution_admission_posts_converge_on_one_binding() {
    let home = tempfile::tempdir().unwrap();
    let ApprovedExecution {
        store,
        work_id,
        request,
    } = approved_execution(home.path(), true).await;
    let intent = store
        .claim_execution_intent(
            &work_id,
            &request,
            &PinnedSandboxImage::parse(SANDBOX_IMAGE).unwrap(),
        )
        .await
        .unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let claims = Arc::new(Mutex::new(Vec::new()));
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let execution = WorkExecutionRuntime::new(
        None,
        Some(runner({
            let calls = calls.clone();
            let claims = claims.clone();
            let barrier = barrier.clone();
            move |store, claim| {
                let calls = calls.clone();
                let claims = claims.clone();
                let barrier = barrier.clone();
                Box::pin(async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    claims
                        .lock()
                        .unwrap()
                        .push((claim.attempt_id.clone(), claim.resource_names()));
                    barrier.wait().await;
                    let (workspace_name, sandbox_name) = claim.resource_names();
                    let binding = store
                        .commit_sandbox_binding(
                            &claim,
                            &SandboxBindingInput {
                                workspace_id: "workspace-concurrent".into(),
                                workspace_name,
                                sandbox_id: "sandbox-concurrent".into(),
                                sandbox_name,
                                runtime_generation: "generation-concurrent".into(),
                                effective_policy_version: 1,
                                effective_policy_sha256: claim.intent.policy_sha256.clone(),
                                image_evidence: Some(claim.intent.sandbox_image.as_str().into()),
                            },
                        )
                        .await?;
                    Ok(ReconcileOutcome::Bound(Box::new(binding)))
                })
            }
        })),
    );
    let (url, server) = serve_with_execution_runtime(store.clone(), execution).await;
    let endpoint = format!(
        "{url}/v1/works/{}/execution-intents/{}/admission",
        work_id.as_str(),
        intent.id
    );
    let first = client().post(&endpoint).body("").send();
    let second = client().post(&endpoint).body("").send();
    let (first, second) = tokio::join!(first, second);
    let first = first.unwrap();
    let second = second.unwrap();
    assert_eq!(first.status(), StatusCode::OK);
    assert_eq!(second.status(), StatusCode::OK);
    let first = first.json::<SandboxAdmissionView>().await.unwrap();
    let second = second.json::<SandboxAdmissionView>().await.unwrap();
    assert_eq!(first, second);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let claims = claims.lock().unwrap().clone();
    assert_eq!(claims.len(), 2);
    assert_eq!(claims[0], claims[1]);
    let binding = store.sandbox_binding(&work_id).await.unwrap().unwrap();
    assert_eq!(binding.workspace_name, claims[0].1.0);
    assert_eq!(binding.sandbox_name, claims[0].1.1);
    assert_eq!(
        store
            .sandbox_reconciliation(&work_id)
            .await
            .unwrap()
            .unwrap()
            .state,
        decepticon_quantum_runtime::work_store::SandboxReconciliationState::Admitted
    );
    server.abort();
}

#[tokio::test]
async fn execution_admission_attention_returns_durable_view_and_replays_without_runner() {
    let home = tempfile::tempdir().unwrap();
    let ApprovedExecution {
        store,
        work_id,
        request,
    } = approved_execution(home.path(), true).await;
    let intent = store
        .claim_execution_intent(
            &work_id,
            &request,
            &PinnedSandboxImage::parse(SANDBOX_IMAGE).unwrap(),
        )
        .await
        .unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let runner_calls = calls.clone();
    let execution = WorkExecutionRuntime::new(
        None,
        Some(runner(move |store, claim| {
            runner_calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                store
                    .mark_sandbox_needs_attention(&claim, SandboxAttentionReason::RuntimeChanged)
                    .await?;
                Err(WorkStoreError::NeedsAttention)
            })
        })),
    );
    let (url, server) = serve_with_execution_runtime(store.clone(), execution).await;
    let endpoint = format!(
        "{url}/v1/works/{}/execution-intents/{}/admission",
        work_id.as_str(),
        intent.id
    );
    let attention = client().post(&endpoint).body("").send().await.unwrap();
    assert_eq!(attention.status(), StatusCode::CONFLICT);
    let attention = attention.json::<SandboxAdmissionView>().await.unwrap();
    assert_eq!(attention.state, "needs_attention");
    assert_eq!(attention.reason_code.as_deref(), Some("runtime_changed"));
    server.abort();

    let (url, replay_server) =
        serve_with_execution_runtime(store, WorkExecutionRuntime::new(None, None)).await;
    let replay = client()
        .post(format!(
            "{url}/v1/works/{}/execution-intents/{}/admission",
            work_id.as_str(),
            intent.id
        ))
        .body("")
        .send()
        .await
        .unwrap();
    assert_eq!(replay.status(), StatusCode::CONFLICT);
    assert_eq!(
        replay.json::<SandboxAdmissionView>().await.unwrap(),
        attention
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    replay_server.abort();
}

#[tokio::test]
async fn execution_admission_maps_expired_authorization() {
    let home = tempfile::tempdir().unwrap();
    let ApprovedExecution {
        store,
        work_id,
        request,
    } = approved_execution(home.path(), true).await;
    let intent = store
        .claim_execution_intent(
            &work_id,
            &request,
            &PinnedSandboxImage::parse(SANDBOX_IMAGE).unwrap(),
        )
        .await
        .unwrap();
    let execution = WorkExecutionRuntime::new(
        None,
        Some(runner(move |_store, _claim| {
            Box::pin(async move { Err(WorkStoreError::AuthorizationNotLive) })
        })),
    );
    let (url, server) = serve_with_execution_runtime(store, execution).await;
    let response = client()
        .post(format!(
            "{url}/v1/works/{}/execution-intents/{}/admission",
            work_id.as_str(),
            intent.id
        ))
        .body("")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PRECONDITION_FAILED);
    assert_eq!(
        response.json::<serde_json::Value>().await.unwrap(),
        json!({"code": "authorization_not_live"})
    );
    server.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn local_transport_uses_the_same_execution_image_configuration() {
    let home = tempfile::tempdir().unwrap();
    let ApprovedExecution {
        store,
        work_id,
        request,
    } = approved_execution(home.path(), true).await;
    let listener = decepticon_quantum_runtime::local_attach::LocalListener::bind(home.path())
        .await
        .unwrap();
    let socket = decepticon_quantum_runtime::local_attach::unix_endpoint(home.path()).unwrap();
    let server = tokio::spawn(async move {
        decepticon_quantum_runtime::local_attach::serve_local(
            listener,
            store,
            None,
            Some(PinnedSandboxImage::parse(SANDBOX_IMAGE).unwrap()),
        )
        .await
        .unwrap();
    });
    let created: ExecutionIntentView = Client::builder()
        .unix_socket(socket)
        .build()
        .unwrap()
        .post(format!(
            "http://localhost/v1/works/{}/execution-intents",
            work_id.as_str()
        ))
        .json(&request)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(created.sandbox_image, SANDBOX_IMAGE);
    server.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn local_transport_uses_the_same_reconciliation_runtime() {
    let home = tempfile::tempdir().unwrap();
    let ApprovedExecution {
        store,
        work_id,
        request,
    } = approved_execution(home.path(), true).await;
    let intent = store
        .claim_execution_intent(
            &work_id,
            &request,
            &PinnedSandboxImage::parse(SANDBOX_IMAGE).unwrap(),
        )
        .await
        .unwrap();
    let listener = decepticon_quantum_runtime::local_attach::LocalListener::bind(home.path())
        .await
        .unwrap();
    let socket = decepticon_quantum_runtime::local_attach::unix_endpoint(home.path()).unwrap();
    let execution = WorkExecutionRuntime::new(
        None,
        Some(runner(|_store, _claim| {
            Box::pin(async {
                Ok(ReconcileOutcome::Retryable(
                    ReconcileRetryReason::SandboxNotReady,
                ))
            })
        })),
    );
    let server = tokio::spawn(async move {
        decepticon_quantum_runtime::local_attach::serve_local_with_execution_runtime(
            listener, store, None, execution,
        )
        .await
        .unwrap();
    });
    let admitted = Client::builder()
        .unix_socket(socket)
        .build()
        .unwrap()
        .post(format!(
            "http://localhost/v1/works/{}/execution-intents/{}/admission",
            work_id.as_str(),
            intent.id
        ))
        .body("")
        .send()
        .await
        .unwrap();
    assert_eq!(admitted.status(), StatusCode::ACCEPTED);
    assert_eq!(
        admitted.json::<SandboxAdmissionView>().await.unwrap().state,
        "reconciling"
    );
    server.abort();
}

#[test]
fn binary_rejects_nonempty_invalid_execution_image_configuration() {
    let home = tempfile::tempdir().unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_work_server"))
        .args(["--home", home.path().to_str().unwrap(), "--port", "0"])
        .env("DECEPTICON_OPENSHELL_IMAGE", "latest")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("DECEPTICON_OPENSHELL_IMAGE"));
}

#[test]
fn binary_rejects_nonempty_invalid_openshell_endpoint_configuration() {
    let home = tempfile::tempdir().unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_work_server"))
        .args(["--home", home.path().to_str().unwrap(), "--port", "0"])
        .env("DECEPTICON_OPENSHELL_ENDPOINT", "http://[")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("OpenShell gateway connection"));
}

#[cfg(unix)]
#[test]
fn binary_rejects_non_utf8_openshell_endpoint_configuration() {
    let home = tempfile::tempdir().unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_work_server"))
        .args(["--home", home.path().to_str().unwrap(), "--port", "0"])
        .env(
            "DECEPTICON_OPENSHELL_ENDPOINT",
            std::ffi::OsString::from_vec(vec![0xff]),
        )
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("must be valid UTF-8"));
}

#[tokio::test]
async fn private_roe_protocol_requires_auth_and_preserves_preview_cas() {
    let home = tempfile::tempdir().unwrap();
    let store = WorkStore::open(home.path()).await.unwrap();
    let work = store
        .create_from_first_message("roe-create", "Assess example.test")
        .await
        .unwrap();
    store.provision(&work.id).await.unwrap();
    let turn = store
        .claim_intake_turn(&work.id, "test-model")
        .await
        .unwrap()
        .unwrap();
    store
        .complete_intake_turn(&turn, "Review scope")
        .await
        .unwrap();
    drop(store);

    let (url, server) = serve(home.path()).await;
    let candidate_url = format!("{url}/v1/works/{}/roe-candidates", work.id.as_str());
    assert_eq!(
        Client::new()
            .post(&candidate_url)
            .json(&json!({}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let candidate: RoeCandidateView = client()
        .post(&candidate_url)
        .json(&json!({
            "scope": {
                "client": "Synthetic client",
                "authorization_reference": "AUTH-1",
                "start_date": "2026-12-21",
                "end_date": "2026-12-22",
                "testing_window": "UTC",
                "engagement_type": "external",
                "in_scope": ["example.test"],
                "out_of_scope": [],
                "authorized_windows": [["2026-12-21T00:00:00Z", "2026-12-23T00:00:00Z"]]
            },
            "expected_turn": {"id": turn.id, "sequence": turn.sequence},
            "expected_candidate": null
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let latest: RoeCandidateView = client()
        .get(format!("{candidate_url}/latest"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(latest, candidate);

    let approval_url = format!("{url}/v1/works/{}/roe-approval", work.id.as_str());
    let preview = json!({
        "candidate_id": candidate.id,
        "candidate_version": candidate.version,
        "turn_id": candidate.turn_id,
        "turn_sequence": candidate.turn_sequence,
        "document_sha256": candidate.document_sha256,
        "policy_sha256": candidate.policy_sha256,
    });
    let mut stale = preview.clone();
    stale["policy_sha256"] = json!("0".repeat(64));
    assert_eq!(
        client()
            .post(&approval_url)
            .json(&json!({
                "preview": stale,
                "operator_action_id": "00000000-0000-4000-8000-000000000010"
            }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    let approval: RoeApprovalView = client()
        .post(&approval_url)
        .json(&json!({
            "preview": preview,
            "operator_action_id": "00000000-0000-4000-8000-000000000010"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(approval.publication_state, "approved");
    assert_eq!(
        client()
            .get(&approval_url)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<RoeApprovalView>()
            .await
            .unwrap(),
        approval
    );
    server.abort();
}

fn client() -> Client {
    client_for(&SECRET)
}

fn client_for(secret: &[u8; 32]) -> Client {
    Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .default_headers({
            let mut headers = reqwest::header::HeaderMap::new();
            headers.insert(
                "x-decepticon-work-auth",
                data_encoding::HEXLOWER.encode(secret).parse().unwrap(),
            );
            headers
        })
        .build()
        .unwrap()
}

struct WorkServer(Child);

impl Drop for WorkServer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_binary(home: &Path, secret: &[u8; 32]) -> (String, WorkServer) {
    let mut child = WorkServer(
        Command::new(env!("CARGO_BIN_EXE_work_server"))
            .arg("--home")
            .arg(home)
            .args(["--port", "0"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    child.0.stdin.take().unwrap().write_all(secret).unwrap();
    let stdout = child.0.stdout.take().unwrap();
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let result = BufReader::new(stdout.take(33))
            .read_line(&mut line)
            .map(|_| line);
        let _ = sender.send(result);
    });
    let line = receiver
        .recv_timeout(Duration::from_secs(10))
        .expect("bounded port announcement")
        .unwrap();
    assert!(line.len() <= 32 && line.ends_with('\n'));
    let port = serde_json::from_str::<serde_json::Value>(&line).unwrap()["port"]
        .as_u64()
        .unwrap();
    assert!((1..=65535).contains(&port));
    (format!("http://127.0.0.1:{port}/v1/works"), child)
}

#[tokio::test]
async fn private_intake_turn_protocol_replays_one_bounded_page() {
    let home = tempfile::tempdir().unwrap();
    let (url, server) = serve(home.path()).await;
    let client = client();
    let status_url = format!("{url}/v1/intake-status");
    assert_eq!(
        Client::new()
            .get(&status_url)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let status: IntakeStatusView = client
        .get(&status_url)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status, IntakeStatusView { configured: false });
    let work: WorkView = client
        .post(format!("{url}/v1/works"))
        .json(&json!({"request_id":"create", "first_message":"Assess example.com"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let turns_url = format!("{url}/v1/works/{}/intake-turns", work.id);
    assert_eq!(
        client
            .post(&turns_url)
            .json(&json!({"request_id":"second", "content":"Exclude staging"}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    client
        .post(format!("{url}/v1/works/{}/provision", work.id))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let denied = Client::new().get(&turns_url).send().await.unwrap();
    assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
    let second: IntakeTurnView = client
        .post(&turns_url)
        .json(&json!({"request_id":"second", "content":"Exclude staging"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(second.state, "pending");
    let retry: IntakeTurnView = client
        .post(&turns_url)
        .json(&json!({"request_id":"second", "content":"Exclude staging"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(retry, second);
    assert_eq!(
        client
            .post(&turns_url)
            .json(&json!({"request_id":"second", "content":"Include staging"}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    let first_page: Vec<IntakeTurnView> = client
        .get(&turns_url)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(first_page.len(), 1);
    assert_eq!(first_page[0].user_content, "Assess example.com");
    server.abort();
    server.await.unwrap_err();
    let (url, server) = serve(home.path()).await;
    let next_page: Vec<IntakeTurnView> = client
        .get(format!(
            "{url}/v1/works/{}/intake-turns?after_sequence={}",
            work.id, first_page[0].sequence
        ))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(next_page.len(), 1);
    assert_eq!(next_page[0], second);
    server.abort();
}

#[tokio::test]
async fn localhost_protocol_persists_first_turn_and_recovers_independent_works() {
    let home = tempfile::tempdir().unwrap();
    let (url, server) = serve(home.path()).await;
    let authorized = client();
    let unauthenticated = Client::new();

    let denied = unauthenticated
        .get(format!("{url}/v1/works"))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
    let denied_create = unauthenticated
        .post(format!("{url}/v1/works"))
        .json(&json!({"request_id":"blocked","first_message":"must not persist"}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied_create.status(), StatusCode::UNAUTHORIZED);

    let create_url = format!("{url}/v1/works");
    let first = json!({"request_id":"first", "first_message":"Assess example.com"});
    let created: WorkView = authorized
        .post(&create_url)
        .json(&first)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(created.state, "provisioning");
    assert_eq!(created.title, "Assess example.com");
    let retry: WorkView = authorized
        .post(&create_url)
        .json(&first)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(retry, created);
    let conflict = authorized
        .post(&create_url)
        .json(&json!({"request_id":"first", "first_message":"Changed target"}))
        .send()
        .await
        .unwrap();
    assert_eq!(conflict.status(), StatusCode::CONFLICT);

    let second: WorkView = authorized
        .post(&create_url)
        .json(&json!({"request_id":"second", "first_message":"Review second.test"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_ne!(second.id, created.id);
    let first_message: FirstMessageView = authorized
        .get(format!("{url}/v1/works/{}/first-message", created.id))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(first_message.content, "Assess example.com");
    assert_eq!(first_message.work_id, created.id);

    let provisioned: WorkView = authorized
        .post(format!("{url}/v1/works/{}/provision", created.id))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(provisioned.state, "interviewing");
    let again: WorkView = authorized
        .post(format!("{url}/v1/works/{}/provision", created.id))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(again, provisioned);

    server.abort();
    server.await.unwrap_err();
    let (url, server) = serve(home.path()).await;
    let works: Vec<WorkView> = authorized
        .get(format!("{url}/v1/works?limit=100&offset=0"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(works.len(), 2);
    assert!(works.contains(&provisioned));
    assert!(works.contains(&second));
    let recovered: WorkView = authorized
        .get(format!("{url}/v1/works/{}", created.id))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(recovered, provisioned);
    let second_message: FirstMessageView = authorized
        .get(format!("{url}/v1/works/{}/first-message", second.id))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(second_message.content, "Review second.test");
    assert_eq!(second_message.work_id, second.id);
    assert_ne!(second_message.id, first_message.id);
    server.abort();
}

#[cfg(any(unix, windows))]
#[test]
fn binary_reports_attach_endpoint_without_opening_the_work_store() {
    let home = tempfile::tempdir().unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_work_server"))
        .args(["--attach-endpoint", "--home", home.path().to_str().unwrap()])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(output.status.success());
    let reported: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    #[cfg(unix)]
    let expected = decepticon_quantum_runtime::local_attach::unix_endpoint(home.path())
        .unwrap()
        .to_string_lossy()
        .into_owned();
    #[cfg(windows)]
    let expected = decepticon_quantum_runtime::local_attach::windows_endpoint(home.path()).unwrap();
    assert_eq!(reported["endpoint"], expected);
    assert!(!home.path().join("state").exists());
}

#[tokio::test]
async fn binary_starts_after_exact_stdin_secret_and_accepts_escaped_message() {
    let home = tempfile::tempdir().unwrap();
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_work_server"))
        .args(["--home", home.path().to_str().unwrap(), "--port", "0"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&SECRET).unwrap();
    let stdout = child.stdout.take().unwrap();
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let result = BufReader::new(stdout).read_line(&mut line).map(|_| line);
        sender.send(result).unwrap();
    });
    let line = match receiver.recv_timeout(Duration::from_secs(10)) {
        Ok(Ok(line)) => line,
        other => {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("no bounded port announcement: {other:?}");
        }
    };
    assert!(line.len() <= 32, "port announcement must be bounded");
    let port = serde_json::from_str::<serde_json::Value>(&line).unwrap()["port"]
        .as_u64()
        .unwrap();
    assert!((1..=65535).contains(&port));
    let url = format!("http://127.0.0.1:{port}/v1/works");
    let client = client();
    let mut ready = false;
    for _ in 0..100 {
        if let Ok(response) = client.get(&url).send().await {
            assert_eq!(response.status(), StatusCode::OK);
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(ready, "binary did not start after stdin EOF");
    let message = format!("start{}end", "\u{0001}".repeat(180_000));
    let response = client
        .post(&url)
        .json(&json!({"request_id":"escaped", "first_message":message}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let oversized = client
        .post(&url)
        .body(vec![b'x'; 6 * 1_048_576 + 1_025])
        .send()
        .await
        .unwrap();
    assert_eq!(oversized.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let escaped_request_id = "\\u0061".repeat(128);
    let escaped_message = "\\u0041".repeat(1_048_576);
    let boundary_json = format!(
        "{{\"request_id\":\"{escaped_request_id}\",\"first_message\":\"{escaped_message}\"}}"
    );
    assert!(boundary_json.len() > 6 * 1_048_576 + 512);
    let boundary = client
        .post(&url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(boundary_json)
        .send()
        .await
        .unwrap();
    assert_eq!(boundary.status(), StatusCode::OK);
    let boundary_work: WorkView = boundary.json().await.unwrap();
    assert_eq!(boundary_work.title, "A".repeat(80));
    child.kill().unwrap();
    child.wait().unwrap();

    let mut invalid = std::process::Command::new(env!("CARGO_BIN_EXE_work_server"))
        .args(["--home", home.path().to_str().unwrap(), "--port", "0"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    invalid.stdin.take().unwrap().write_all(&[7; 31]).unwrap();
    assert!(!invalid.wait().unwrap().success());
}

#[cfg(unix)]
#[tokio::test]
async fn local_socket_reuses_work_routes_without_bearer_token() {
    let home = tempfile::tempdir().unwrap();
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_work_server"))
        .args(["--home", home.path().to_str().unwrap(), "--port", "0"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&SECRET).unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert!(line.contains("port"));
    let socket = decepticon_quantum_runtime::local_attach::unix_endpoint(home.path()).unwrap();
    let client = reqwest::Client::builder()
        .unix_socket(socket.as_path())
        .build()
        .unwrap();
    let base = "http://localhost/v1/works";
    let first = client
        .post(base)
        .json(&json!({"request_id":"socket-first", "first_message":"Assess example.org"}))
        .send()
        .await
        .unwrap();
    assert_eq!(first.status(), StatusCode::OK);
    let work: serde_json::Value = first.json().await.unwrap();
    let listed: serde_json::Value = client.get(base).send().await.unwrap().json().await.unwrap();
    assert_eq!(listed[0]["id"], work["id"]);
    let second = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "local_socket_external_client_helper"])
        .env("DECEPTICON_TEST_WORK_SOCKET", &socket)
        .env("DECEPTICON_TEST_WORK_ID", work["id"].as_str().unwrap())
        .output()
        .unwrap();
    assert!(
        second.status.success(),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
    assert!(String::from_utf8_lossy(&second.stdout).contains("1 passed"));
    child.kill().unwrap();
    child.wait().unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn local_socket_external_client_helper() {
    let Ok(socket) = std::env::var("DECEPTICON_TEST_WORK_SOCKET") else {
        return;
    };
    let id = std::env::var("DECEPTICON_TEST_WORK_ID").unwrap();
    let client = reqwest::Client::builder()
        .unix_socket(socket)
        .build()
        .unwrap();
    let reopened: serde_json::Value = client
        .get(format!("http://localhost/v1/works/{id}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reopened["id"], id);
}

#[cfg(unix)]
#[tokio::test]
async fn long_home_keeps_legacy_http_and_short_attach_path() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("a".repeat(70)).join("b".repeat(70));
    std::fs::create_dir_all(&home).unwrap();
    let path_limit = if cfg!(target_os = "macos") { 104 } else { 108 };
    assert!(home.as_os_str().len() > path_limit);
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_work_server"))
        .args(["--home", home.to_str().unwrap(), "--port", "0"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&SECRET).unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let port = serde_json::from_str::<serde_json::Value>(&line).unwrap()["port"]
        .as_u64()
        .unwrap();
    let http = client()
        .get(format!("http://127.0.0.1:{port}/v1/works"))
        .send()
        .await
        .unwrap();
    assert_eq!(http.status(), StatusCode::OK);
    let socket = decepticon_quantum_runtime::local_attach::unix_endpoint(&home).unwrap();
    assert!(socket.as_os_str().len() < path_limit);
    let attached = reqwest::Client::builder()
        .unix_socket(socket.as_path())
        .build()
        .unwrap()
        .get("http://localhost/v1/works")
        .send()
        .await
        .unwrap();
    assert_eq!(attached.status(), StatusCode::OK);
    child.kill().unwrap();
    child.wait().unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn occupied_attach_socket_does_not_block_authenticated_http() {
    use std::io::Read as _;

    let home = tempfile::tempdir().unwrap();
    let socket = decepticon_quantum_runtime::local_attach::unix_endpoint(home.path()).unwrap();
    let other = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_work_server"))
        .args(["--home", home.path().to_str().unwrap(), "--port", "0"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&SECRET).unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let port = serde_json::from_str::<serde_json::Value>(&line).unwrap()["port"]
        .as_u64()
        .unwrap();
    let response = client()
        .get(format!("http://127.0.0.1:{port}/v1/works"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    child.kill().unwrap();
    child.wait().unwrap();
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(stderr.contains("local Work attach unavailable"));
    drop(other);
    std::fs::remove_file(socket).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn stale_attach_socket_is_replaced_and_serves_work_list() {
    let home = tempfile::tempdir().unwrap();
    let socket = decepticon_quantum_runtime::local_attach::unix_endpoint(home.path()).unwrap();
    let stale = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    drop(stale);
    assert!(socket.exists());
    let listener = decepticon_quantum_runtime::local_attach::LocalListener::bind(home.path())
        .await
        .unwrap();
    let store = WorkStore::open(home.path()).await.unwrap();
    let server = tokio::spawn(async move {
        decepticon_quantum_runtime::local_attach::serve_local(listener, store, None, None)
            .await
            .unwrap();
    });
    let listed = Client::builder()
        .unix_socket(socket)
        .build()
        .unwrap()
        .get("http://localhost/v1/works?offset=0&limit=1")
        .send()
        .await
        .unwrap();
    assert_eq!(listed.status(), StatusCode::OK);
    server.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn live_attach_socket_rejects_a_second_bind() {
    let home = tempfile::tempdir().unwrap();
    let first = decepticon_quantum_runtime::local_attach::LocalListener::bind(home.path())
        .await
        .unwrap();
    let error =
        match decepticon_quantum_runtime::local_attach::LocalListener::bind(home.path()).await {
            Ok(_) => panic!("second bind succeeded"),
            Err(error) => error,
        };
    assert_eq!(error.kind(), std::io::ErrorKind::AddrInUse);
    drop(first);
}

#[cfg(windows)]
#[tokio::test]
async fn local_named_pipe_reuses_work_routes_without_bearer_token() {
    let home = tempfile::tempdir().unwrap();
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_work_server"))
        .args(["--home", home.path().to_str().unwrap(), "--port", "0"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&SECRET).unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert!(line.contains("port"));
    let pipe = decepticon_quantum_runtime::local_attach::windows_endpoint(home.path()).unwrap();
    let client = reqwest::Client::builder()
        .windows_named_pipe(pipe)
        .build()
        .unwrap();
    let created: serde_json::Value = client
        .post("http://localhost/v1/works")
        .json(&json!({"request_id":"pipe-first", "first_message":"Assess example.org"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let listed: serde_json::Value = client
        .get("http://localhost/v1/works")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(listed[0]["id"], created["id"]);
    let rival = WorkStore::open(home.path()).await.unwrap();
    assert!(matches!(
        rival.acquire_server_lease(),
        Err(decepticon_quantum_runtime::work_store::WorkStoreError::ServerAlreadyRunning)
    ));
    child.kill().unwrap();
    child.wait().unwrap();
}

#[tokio::test]
async fn binary_reopens_independent_work_drafts_without_sending_them() {
    let home = tempfile::tempdir().unwrap();
    let (url, server) = start_binary(home.path(), &SECRET);
    let owner = client();
    let mut saved = Vec::new();
    for (number, label, content) in [
        (
            1,
            "First local fixture",
            "  Draft A\nMixed-case  ".to_owned(),
        ),
        (2, "Second local fixture", "é".repeat(524_288)),
    ] {
        let work: WorkView = owner
            .post(&url)
            .json(&json!({"request_id": format!("create-{number}"), "first_message": label}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let draft = WorkDraftView {
            work_id: work.id.clone(),
            content,
            request_id: Some(format!("send-{number}")),
            revision: 0,
        };
        let written: WorkDraftView = owner
            .put(format!("{url}/{}/draft", work.id))
            .json(&draft)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            written,
            WorkDraftView {
                revision: 1,
                ..draft
            }
        );
        saved.push((work, written));
    }

    let (first, first_draft) = &saved[0];
    let (second, _) = &saved[1];
    let first_url = format!("{url}/{}/draft", first.id);
    let second_url = format!("{url}/{}/draft", second.id);
    let untrusted = client_for(&[0; 32]);
    assert_eq!(
        untrusted.get(&first_url).send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        untrusted
            .put(&first_url)
            .json(&json!({"work_id": first.id, "content": "Not the owner", "revision": 1}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        owner
            .put(&second_url)
            .json(first_draft)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    let mut oversized = "é".repeat(524_288);
    oversized.push('x');
    let invalid_inputs = [
        json!({"work_id": first.id, "content": oversized, "revision": 1}),
        json!({"work_id": first.id, "content": "draft", "revision": 1, "request_id": "x".repeat(129)}),
        json!({"work_id": first.id, "content": " \n\t", "revision": 1, "request_id": "blank-send"}),
        json!({"work_id": first.id, "content": "draft", "revision": -1}),
    ];
    for body in invalid_inputs {
        assert_eq!(
            owner
                .put(&first_url)
                .json(&body)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );
    }

    let missing = "work-00000000-0000-0000-0000-000000000000";
    let missing_url = format!("{url}/{missing}/draft");
    assert_eq!(
        owner.get(&missing_url).send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        owner
            .put(&missing_url)
            .json(&json!({"work_id": missing, "content": "No such work", "revision": 0}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );

    drop(server);
    let restart_secret = [0x7b; 32];
    let (url, _server) = start_binary(home.path(), &restart_secret);
    assert_eq!(
        owner
            .get(format!("{url}/{}/draft", first.id))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let owner = client_for(&restart_secret);
    let reopened: Vec<WorkView> = owner
        .get(&url)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reopened.len(), saved.len());

    for (work, draft) in &saved {
        assert!(reopened.contains(work));
        let recovered: WorkDraftView = owner
            .get(format!("{url}/{}/draft", work.id))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(&recovered, draft);
        let timeline = format!("{url}/{}/intake-turns", work.id);
        let page: Vec<IntakeTurnView> = owner
            .get(&timeline)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(page[0].user_content, work.title);
        let rest: Vec<IntakeTurnView> = owner
            .get(timeline)
            .query(&[("after_sequence", page[0].sequence)])
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(rest.is_empty());
    }

    let first_url = format!("{url}/{}/draft", first.id);
    let other_client = client_for(&restart_secret);
    let stale: WorkDraftView = other_client
        .get(&first_url)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(&stale, first_draft);

    let newer = WorkDraftView {
        work_id: first.id.clone(),
        content: "A newer unsent draft".into(),
        request_id: None,
        revision: first_draft.revision,
    };
    let newer_saved: WorkDraftView = owner
        .put(&first_url)
        .json(&newer)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        newer_saved,
        WorkDraftView {
            revision: 2,
            ..newer
        }
    );

    let stale_clear = WorkDraftView {
        content: String::new(),
        request_id: None,
        ..stale
    };
    let stale_save = WorkDraftView {
        work_id: first.id.clone(),
        content: "Other client's unsent edit".into(),
        request_id: Some("other-send".into()),
        revision: stale_clear.revision,
    };
    for edit in [&stale_save, &stale_clear] {
        let rejected = other_client
            .put(&first_url)
            .json(edit)
            .send()
            .await
            .unwrap();
        assert_eq!(rejected.status(), StatusCode::CONFLICT);
        assert_eq!(
            rejected.json::<serde_json::Value>().await.unwrap(),
            json!({"code": "draft_conflict", "current_revision": newer_saved.revision})
        );
    }
    let still_current: WorkDraftView = other_client
        .get(&first_url)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(still_current, newer_saved);

    let cleared = WorkDraftView {
        revision: still_current.revision,
        ..stale_clear
    };
    owner
        .put(&first_url)
        .json(&cleared)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let recovered: WorkDraftView = owner
        .get(&first_url)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        recovered,
        WorkDraftView {
            revision: 3,
            ..cleared
        }
    );
    let untouched: WorkDraftView = owner
        .get(format!("{url}/{}/draft", second.id))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(untouched, saved[1].1);
}

#[tokio::test]
async fn binary_restart_marks_claimed_intake_uncertain_without_replaying() {
    let home = tempfile::tempdir().unwrap();
    let store = WorkStore::open(home.path()).await.unwrap();
    let work = store
        .create_from_first_message("first", "Assess example.com")
        .await
        .unwrap();
    store.provision(&work.id).await.unwrap();
    let claimed = store
        .claim_intake_turn(&work.id, "test-model")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claimed.state, "running");
    drop(store);

    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_work_server"))
        .args(["--home", home.path().to_str().unwrap(), "--port", "0"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&SECRET).unwrap();
    let stdout = child.stdout.take().unwrap();
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        sender
            .send(BufReader::new(stdout).read_line(&mut line).map(|_| line))
            .unwrap();
    });
    let line = receiver
        .recv_timeout(Duration::from_secs(10))
        .unwrap()
        .unwrap();
    let port = serde_json::from_str::<serde_json::Value>(&line).unwrap()["port"]
        .as_u64()
        .unwrap();
    let url = format!(
        "http://127.0.0.1:{port}/v1/works/{}/intake-turns",
        work.id.as_str()
    );
    let turns: Vec<serde_json::Value> = client()
        .get(url)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0]["state"], "uncertain");
    assert_eq!(turns[0]["assistant_content"], serde_json::Value::Null);
    child.kill().unwrap();
    child.wait().unwrap();
}

/// Answer like an OpenAI-compatible server that accepts only `accepted`.
async fn model_server(accepted: &'static str) -> String {
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let reply = move |headers: axum::http::HeaderMap| async move {
        let authorization = headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        if authorization == format!("Bearer {accepted}") {
            (
                StatusCode::OK,
                axum::Json(json!({
                    "id": "reply", "object": "chat.completion", "created": 1, "model": "test-model",
                    "choices": [{"index": 0, "finish_reason": "stop", "message": {
                        "role": "assistant", "content": "Which systems are excluded?"
                    }}],
                    "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
                })),
            )
        } else {
            (
                StatusCode::UNAUTHORIZED,
                axum::Json(json!({"error": {
                    "message": format!("Incorrect API key provided: {authorization}")
                }})),
            )
        }
    };
    tokio::spawn(async move {
        let router = axum::Router::new().route("/v1/chat/completions", axum::routing::post(reply));
        axum::serve(listener, router).await.unwrap();
    });
    url
}

async fn save_model(home: &Path, request: serde_json::Value) -> serde_json::Value {
    let home = home.to_owned();
    tokio::task::spawn_blocking(move || {
        let mut child = Command::new(env!("CARGO_BIN_EXE_work_server"))
            .args(["--save-model", "--home", home.to_str().unwrap()])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(request.to_string().as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        for stream in [&output.stdout, &output.stderr] {
            assert!(!String::from_utf8_lossy(stream).contains("-model-key"));
        }
        serde_json::from_slice(&output.stdout).unwrap()
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn saving_a_working_model_answers_a_failed_turn_without_a_restart() {
    let model = model_server("right-model-key").await;
    let home = tempfile::tempdir().unwrap();
    let store = WorkStore::open(home.path()).await.unwrap();
    let work = store
        .create_from_first_message("first", "Assess example.com")
        .await
        .unwrap();
    store.provision(&work.id).await.unwrap();
    store
        .claim_intake_turn(&work.id, "test-model")
        .await
        .unwrap()
        .unwrap();
    drop(store);

    // Startup marks the claimed turn uncertain and does not replay it.
    let (url, _server) = start_binary(home.path(), &SECRET);
    let turns = format!("{url}/{}/intake-turns", work.id.as_str());
    let status = url.replace("/v1/works", "/v1/intake-status");
    let configured = async || {
        client()
            .get(&status)
            .send()
            .await
            .unwrap()
            .json::<IntakeStatusView>()
            .await
            .unwrap()
            .configured
    };
    let turn = async || {
        client()
            .get(&turns)
            .send()
            .await
            .unwrap()
            .json::<Vec<IntakeTurnView>>()
            .await
            .unwrap()
            .remove(0)
    };
    assert!(!configured().await);
    assert_eq!(turn().await.state, "uncertain");

    let wrong = json!({"base_url": model, "model": "test-model", "api_key": "wrong-model-key"});
    let rejected = save_model(home.path(), wrong).await;
    assert!(rejected["error"].is_string(), "{rejected}");
    assert!(!configured().await);
    assert_eq!(turn().await.state, "uncertain");

    let right = json!({"base_url": model, "model": "test-model", "api_key": "right-model-key"});
    let saved = save_model(home.path(), right).await;
    assert_eq!(saved["model"]["base_url"], json!(model), "{saved}");
    assert!(configured().await);
    let answered = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let turn = turn().await;
            if turn.state == "completed" {
                break turn;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        answered.assistant_content.as_deref(),
        Some("Which systems are excluded?")
    );

    // A saved key stays with its server and only the current one is kept.
    let elsewhere = json!({"base_url": "https://model.example/v1", "model": "test-model"});
    let refused = save_model(home.path(), elsewhere).await;
    assert_eq!(refused["error"], "Enter the API key for this server.");
    let kept = save_model(
        home.path(),
        json!({"base_url": model, "model": "test-model"}),
    )
    .await;
    assert_eq!(kept["model"]["has_key"], true, "{kept}");
    let keys = std::fs::read_dir(home.path().join("state/model"))
        .unwrap()
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|name| name == "key"))
        .count();
    assert_eq!(keys, 1);
}
