use chrono::{Duration, Utc};
use decepticon_quantum_runtime::work_store::{
    ApprovalPreview, ExpectedTurn, PinnedSandboxImage, SandboxAttentionReason, SandboxBindingInput,
    SandboxReconciliationClaimOutcome, SandboxReconciliationState, ScopeDraft, StartExecution,
    WorkId, WorkStore, WorkStoreError,
};

const IMAGE: &str = "ghcr.io/bittersecurity/decepticon-sandbox@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn scope() -> ScopeDraft {
    let now = Utc::now();
    ScopeDraft {
        client: "Synthetic client".into(),
        authorization_reference: "AUTH-RECONCILIATION-1".into(),
        start_date: (now - Duration::days(1)).date_naive().to_string(),
        end_date: (now + Duration::days(1)).date_naive().to_string(),
        testing_window: "UTC".into(),
        engagement_type: "external".into(),
        in_scope: vec!["example.test".into()],
        out_of_scope: vec![],
        authorized_windows: vec![[
            (now - Duration::hours(1)).to_rfc3339(),
            (now + Duration::hours(1)).to_rfc3339(),
        ]],
        prohibited_actions: vec![],
        permitted_actions: vec![],
    }
}

struct PendingWork {
    home: tempfile::TempDir,
    store: WorkStore,
    id: WorkId,
}

async fn pending_work() -> PendingWork {
    let home = tempfile::tempdir().unwrap();
    let store = WorkStore::open(home.path()).await.unwrap();
    let work = store
        .create_from_first_message("create-reconciliation", "Assess example.test")
        .await
        .unwrap();
    store.provision(&work.id).await.unwrap();
    let turn = store
        .claim_intake_turn(&work.id, "test-model")
        .await
        .unwrap()
        .unwrap();
    store
        .complete_intake_turn(&turn, "Review the final scope")
        .await
        .unwrap();
    let candidate = store
        .propose_roe_draft(
            &work.id,
            &scope(),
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
    store
        .claim_execution_intent(
            &work.id,
            &StartExecution {
                client_request_id: "start-reconciliation-1".into(),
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
    PendingWork {
        home,
        store,
        id: work.id,
    }
}

async fn claim(
    store: &WorkStore,
    id: &WorkId,
) -> decepticon_quantum_runtime::work_store::SandboxReconciliationClaim {
    match store.claim_sandbox_reconciliation(id).await.unwrap() {
        SandboxReconciliationClaimOutcome::Claimed(claim) => claim,
        SandboxReconciliationClaimOutcome::Admitted(_) => panic!("unexpected admitted binding"),
    }
}

#[tokio::test]
async fn concurrent_and_restart_claims_keep_one_canonical_attempt_uuid() {
    let PendingWork {
        home,
        store: first,
        id,
    } = pending_work().await;
    let second = WorkStore::open(home.path()).await.unwrap();
    let (left, right) = tokio::join!(claim(&first, &id), claim(&second, &id));
    assert_eq!(left, right);
    assert_eq!(
        uuid::Uuid::parse_str(&left.attempt_id).unwrap().to_string(),
        left.attempt_id
    );

    drop(first);
    drop(second);
    let reopened = WorkStore::open(home.path()).await.unwrap();
    assert_eq!(claim(&reopened, &id).await, left);
}

#[tokio::test]
async fn needs_attention_reason_is_stable_and_preserves_the_attempt() {
    let PendingWork { store, id, .. } = pending_work().await;
    let claimed = claim(&store, &id).await;
    store
        .mark_sandbox_needs_attention(&claimed, SandboxAttentionReason::DuplicateSandbox)
        .await
        .unwrap();
    store
        .mark_sandbox_needs_attention(&claimed, SandboxAttentionReason::DuplicateSandbox)
        .await
        .unwrap();
    assert!(matches!(
        store
            .mark_sandbox_needs_attention(&claimed, SandboxAttentionReason::ImageMismatch)
            .await,
        Err(WorkStoreError::RequestConflict)
    ));
    let reconciliation = store.sandbox_reconciliation(&id).await.unwrap().unwrap();
    assert_eq!(
        reconciliation.state,
        SandboxReconciliationState::NeedsAttention
    );
    assert_eq!(reconciliation.attempt_token, claimed.attempt_id);
    assert_eq!(
        reconciliation.reason_code.as_deref(),
        Some("duplicate_sandbox")
    );
}

fn binding_input(
    claim: &decepticon_quantum_runtime::work_store::SandboxReconciliationClaim,
) -> SandboxBindingInput {
    SandboxBindingInput {
        workspace_id: "workspace-id".into(),
        workspace_name: "dw-aaaaaaaaaaaaaaaa".into(),
        sandbox_id: "sandbox-id".into(),
        sandbox_name: "ds-aaaaaaaaaaaaaaaa".into(),
        runtime_generation: "generation-1".into(),
        effective_policy_version: 1,
        effective_policy_sha256: "b".repeat(64),
        image_evidence: Some(claim.intent.sandbox_image.as_str().into()),
    }
}

#[tokio::test]
async fn immutable_binding_commit_replays_exactly_and_rejects_a_conflict() {
    let PendingWork { store, id, .. } = pending_work().await;
    let claimed = claim(&store, &id).await;
    let input = binding_input(&claimed);
    let committed = store
        .commit_sandbox_binding(&claimed, &input)
        .await
        .unwrap();
    assert_eq!(
        store.sandbox_binding(&id).await.unwrap(),
        Some(committed.clone())
    );
    assert_eq!(
        store
            .commit_sandbox_binding(&claimed, &input)
            .await
            .unwrap(),
        committed
    );
    assert_eq!(
        store.claim_sandbox_reconciliation(&id).await.unwrap(),
        SandboxReconciliationClaimOutcome::Admitted(committed)
    );

    let mut changed = input;
    changed.sandbox_id = "foreign-sandbox".into();
    assert!(matches!(
        store.commit_sandbox_binding(&claimed, &changed).await,
        Err(WorkStoreError::RequestConflict)
    ));
}
