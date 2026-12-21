use std::fs;

use decepticon_quantum_runtime::work_store::{
    ApprovalPreview, ExpectedCandidate, ExpectedTurn, ScopeDraft, WorkState, WorkStore,
    WorkStoreError,
};

fn scope() -> ScopeDraft {
    ScopeDraft {
        client: "Synthetic client".into(),
        authorization_reference: "AUTH-1".into(),
        start_date: "2026-12-21".into(),
        end_date: "2026-12-22".into(),
        testing_window: "UTC".into(),
        engagement_type: "external".into(),
        in_scope: vec!["example.test".into()],
        out_of_scope: vec![],
        authorized_windows: vec![[
            "2026-12-21T00:00:00Z".into(),
            "2026-12-23T00:00:00Z".into(),
        ]],
        prohibited_actions: vec![],
        permitted_actions: vec![],
    }
}

async fn ready() -> (tempfile::TempDir, WorkStore, decepticon_quantum_runtime::work_store::WorkId, ExpectedTurn) {
    let home = tempfile::tempdir().unwrap();
    let store = WorkStore::open(home.path()).await.unwrap();
    let work = store
        .create_from_first_message("create", "Assess example.test")
        .await
        .unwrap();
    store.provision(&work.id).await.unwrap();
    let turn = store
        .claim_intake_turn(&work.id, "test-model")
        .await
        .unwrap()
        .unwrap();
    store.complete_intake_turn(&turn, "Review scope").await.unwrap();
    let expected = ExpectedTurn { id: turn.id, sequence: turn.sequence };
    (home, store, work.id, expected)
}

fn preview(candidate: &decepticon_quantum_runtime::work_store::RoeCandidate) -> ApprovalPreview {
    ApprovalPreview {
        candidate_id: candidate.id.clone(),
        candidate_version: candidate.version,
        turn_id: candidate.turn_id.clone(),
        turn_sequence: candidate.turn_sequence,
        document_sha256: candidate.document_sha256.clone(),
        policy_sha256: candidate.policy_sha256.clone(),
    }
}

#[tokio::test]
async fn candidate_cas_serializes_two_stores_and_binds_exact_completed_turn() {
    let (home, first, id, turn) = ready().await;
    let second = WorkStore::open(home.path()).await.unwrap();
    let proposal = scope();
    let (left, right) = tokio::join!(
        first.propose_roe_draft(&id, &proposal, &turn, None),
        second.propose_roe_draft(&id, &proposal, &turn, None),
    );
    assert_eq!(left.is_ok() as u8 + right.is_ok() as u8, 1);
    assert!(matches!(left.as_ref().err().or(right.as_ref().err()), Some(WorkStoreError::RequestConflict)));
    let winner = left.ok().or(right.ok()).unwrap();
    assert_eq!(winner.turn_id, turn.id);
    assert_eq!(winner.turn_sequence, turn.sequence);
}

#[tokio::test]
async fn approval_binds_full_preview_and_caller_action_and_retry_is_idempotent() {
    let (_home, store, id, turn) = ready().await;
    let candidate = store.propose_roe_draft(&id, &scope(), &turn, None).await.unwrap();
    let expected = preview(&candidate);
    let action = "00000000-0000-4000-8000-000000000001";

    for changed in [
        ApprovalPreview { candidate_version: expected.candidate_version + 1, ..expected.clone() },
        ApprovalPreview { turn_sequence: expected.turn_sequence + 1, ..expected.clone() },
        ApprovalPreview { document_sha256: "0".repeat(64), ..expected.clone() },
        ApprovalPreview { policy_sha256: "f".repeat(64), ..expected.clone() },
    ] {
        assert!(matches!(store.approve_roe(&id, &changed, action).await, Err(WorkStoreError::RequestConflict)));
    }
    assert!(matches!(store.approve_roe(&id, &expected, "not-canonical").await, Err(WorkStoreError::InvalidInput(_))));
    let approved = store.approve_roe(&id, &expected, action).await.unwrap();
    assert_eq!(approved.operator_action_id, action);
    assert_eq!(store.approve_roe(&id, &expected, action).await.unwrap(), approved);
    assert!(matches!(store.approve_roe(&id, &expected, "00000000-0000-4000-8000-000000000002").await, Err(WorkStoreError::RequestConflict)));
}

#[tokio::test]
async fn approval_get_is_side_effect_free_and_retry_recovers_pending_publication() {
    let (home, store, id, turn) = ready().await;
    let candidate = store.propose_roe_draft(&id, &scope(), &turn, None).await.unwrap();
    let expected = preview(&candidate);
    let action = "00000000-0000-4000-8000-000000000003";
    let roe = home.path().join("workspace").join(id.as_str()).join("plan/roe.json");
    let occupied = roe.parent().unwrap();
    fs::create_dir(occupied).unwrap();
    fs::write(&roe, b"foreign").unwrap();
    assert!(store.approve_roe(&id, &expected, action).await.is_err());
    let before = store.roe_approval(&id).await.unwrap().unwrap();
    assert_eq!(fs::read(&roe).unwrap(), b"foreign");
    assert_eq!(store.roe_approval(&id).await.unwrap().unwrap(), before);
    assert_eq!(fs::read(&roe).unwrap(), b"foreign");
}

#[cfg(unix)]
#[tokio::test]
async fn special_projection_path_is_denied_without_replacement() {
    use std::os::unix::fs::symlink;
    let (home, store, id, turn) = ready().await;
    let candidate = store.propose_roe_draft(&id, &scope(), &turn, None).await.unwrap();
    let outside = tempfile::tempdir().unwrap();
    let workspace = home.path().join("workspace").join(id.as_str());
    symlink(outside.path(), workspace.join("plan")).unwrap();
    assert!(store
        .approve_roe(&id, &preview(&candidate), "00000000-0000-4000-8000-000000000004")
        .await
        .is_err());
    assert!(!outside.path().join("roe.json").exists());
    assert_eq!(store.get(&id).await.unwrap().unwrap().state, WorkState::NeedsAttention);
}
