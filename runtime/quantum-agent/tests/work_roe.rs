use std::fs;

#[cfg(unix)]
use decepticon_quantum_runtime::work_store::WorkState;
use decepticon_quantum_runtime::work_store::{
    ApprovalPreview, ExpectedCandidate, ExpectedTurn, ScopeDraft, WorkStore, WorkStoreError,
};
use sqlx::SqlitePool;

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
        authorized_windows: vec![["2026-12-21T00:00:00Z".into(), "2026-12-23T00:00:00Z".into()]],
        prohibited_actions: vec![],
        permitted_actions: vec![],
    }
}

async fn ready() -> (
    tempfile::TempDir,
    WorkStore,
    decepticon_quantum_runtime::work_store::WorkId,
    ExpectedTurn,
) {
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
    store
        .complete_intake_turn(&turn, "Review scope")
        .await
        .unwrap();
    let expected = ExpectedTurn {
        id: turn.id,
        sequence: turn.sequence,
    };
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

fn roe_stage_count(home: &std::path::Path, id: &str) -> usize {
    [
        home.join("state/engagements").join(id),
        home.join("workspace").join(id).join("plan"),
    ]
    .into_iter()
    .filter(|directory| directory.is_dir())
    .map(|directory| {
        fs::read_dir(directory)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().starts_with(".roe-"))
            .count()
    })
    .sum()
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
    assert!(matches!(
        left.as_ref().err().or(right.as_ref().err()),
        Some(WorkStoreError::RequestConflict)
    ));
    let winner = left.ok().or(right.ok()).unwrap();
    assert_eq!(winner.turn_id, turn.id);
    assert_eq!(winner.turn_sequence, turn.sequence);
}

#[tokio::test]
async fn approval_binds_full_preview_and_caller_action_and_retry_is_idempotent() {
    let (_home, store, id, turn) = ready().await;
    let candidate = store
        .propose_roe_draft(&id, &scope(), &turn, None)
        .await
        .unwrap();
    let expected = preview(&candidate);
    let action = "00000000-0000-4000-8000-000000000001";

    for changed in [
        ApprovalPreview {
            candidate_id: "00000000-0000-4000-8000-000000000099".into(),
            ..expected.clone()
        },
        ApprovalPreview {
            candidate_version: expected.candidate_version + 1,
            ..expected.clone()
        },
        ApprovalPreview {
            turn_id: "00000000-0000-4000-8000-000000000098".into(),
            ..expected.clone()
        },
        ApprovalPreview {
            turn_sequence: expected.turn_sequence + 1,
            ..expected.clone()
        },
        ApprovalPreview {
            document_sha256: "0".repeat(64),
            ..expected.clone()
        },
        ApprovalPreview {
            policy_sha256: "f".repeat(64),
            ..expected.clone()
        },
    ] {
        assert!(matches!(
            store.approve_roe(&id, &changed, action).await,
            Err(WorkStoreError::RequestConflict)
        ));
    }
    assert!(matches!(
        store.approve_roe(&id, &expected, "not-canonical").await,
        Err(WorkStoreError::InvalidInput(_))
    ));
    let approved = store.approve_roe(&id, &expected, action).await.unwrap();
    assert_eq!(approved.operator_action_id, action);
    assert_eq!(
        store.approve_roe(&id, &expected, action).await.unwrap(),
        approved
    );
    assert!(matches!(
        store
            .approve_roe(&id, &expected, "00000000-0000-4000-8000-000000000002")
            .await,
        Err(WorkStoreError::RequestConflict)
    ));
}

#[tokio::test]
async fn approval_rejects_a_superseded_candidate() {
    let (_home, store, id, turn) = ready().await;
    let first = store
        .propose_roe_draft(&id, &scope(), &turn, None)
        .await
        .unwrap();
    let expected = ExpectedCandidate {
        id: first.id.clone(),
        version: first.version,
    };
    let second = store
        .propose_roe_draft(&id, &scope(), &turn, Some(&expected))
        .await
        .unwrap();

    assert!(matches!(
        store
            .approve_roe(
                &id,
                &preview(&first),
                "00000000-0000-4000-8000-000000000006",
            )
            .await,
        Err(WorkStoreError::RequestConflict)
    ));
    let approved = store
        .approve_roe(
            &id,
            &preview(&second),
            "00000000-0000-4000-8000-000000000007",
        )
        .await
        .unwrap();
    assert_eq!(approved.preview.candidate_id, second.id);
}

#[tokio::test]
async fn candidate_replacement_and_approval_cannot_both_commit() {
    let (home, first_store, id, turn) = ready().await;
    let first = first_store
        .propose_roe_draft(&id, &scope(), &turn, None)
        .await
        .unwrap();
    let expected = ExpectedCandidate {
        id: first.id.clone(),
        version: first.version,
    };
    let second_store = WorkStore::open(home.path()).await.unwrap();
    let replacement_scope = scope();
    let first_preview = preview(&first);
    let (replacement, approval) = tokio::join!(
        first_store.propose_roe_draft(&id, &replacement_scope, &turn, Some(&expected)),
        second_store.approve_roe(&id, &first_preview, "00000000-0000-4000-8000-000000000008",),
    );

    assert_eq!(replacement.is_ok() as u8 + approval.is_ok() as u8, 1);
    match (replacement, approval) {
        (Ok(candidate), Err(WorkStoreError::RequestConflict)) => {
            assert_eq!(
                first_store
                    .latest_roe_candidate(&id)
                    .await
                    .unwrap()
                    .unwrap()
                    .id,
                candidate.id
            );
            assert!(first_store.roe_approval(&id).await.unwrap().is_none());
        }
        (Err(WorkStoreError::NeedsAttention), Ok(approved)) => {
            assert_eq!(approved.preview.candidate_id, first.id);
        }
        outcome => panic!("unexpected replacement/approval outcome: {outcome:?}"),
    }
}

#[tokio::test]
async fn approval_get_is_side_effect_free_for_occupied_publication() {
    let (home, store, id, turn) = ready().await;
    let candidate = store
        .propose_roe_draft(&id, &scope(), &turn, None)
        .await
        .unwrap();
    let expected = preview(&candidate);
    let action = "00000000-0000-4000-8000-000000000003";
    let roe = home
        .path()
        .join("workspace")
        .join(id.as_str())
        .join("plan/roe.json");
    let occupied = roe.parent().unwrap();
    fs::create_dir(occupied).unwrap();
    fs::write(&roe, b"foreign").unwrap();
    assert!(store.approve_roe(&id, &expected, action).await.is_err());
    let before = store.roe_approval(&id).await.unwrap().unwrap();
    assert_eq!(fs::read(&roe).unwrap(), b"foreign");
    assert_eq!(store.roe_approval(&id).await.unwrap().unwrap(), before);
    assert_eq!(fs::read(&roe).unwrap(), b"foreign");
    assert_eq!(roe_stage_count(home.path(), id.as_str()), 0);
}

#[tokio::test]
async fn approval_race_serializes_and_matching_retry_recovers_without_mutating_evidence() {
    let (home, first, id, turn) = ready().await;
    let candidate = first
        .propose_roe_draft(&id, &scope(), &turn, None)
        .await
        .unwrap();
    let database = home.path().join("state/engagements/index.sqlite");
    let pool = SqlitePool::connect(&format!("sqlite:{}", database.display()))
        .await
        .unwrap();
    assert!(
        sqlx::query("DELETE FROM roe_candidates WHERE id = ?")
            .bind(&candidate.id)
            .execute(&pool)
            .await
            .is_err(),
        "candidate ledger must be append-only"
    );
    let expected = preview(&candidate);
    let second = WorkStore::open(home.path()).await.unwrap();
    let action = "00000000-0000-4000-8000-000000000005";
    let (left, right) = tokio::join!(
        first.approve_roe(&id, &expected, action),
        second.approve_roe(&id, &expected, action),
    );
    assert!(left.is_ok() && right.is_ok());
    assert_eq!(left.unwrap(), right.unwrap());
    assert_eq!(
        roe_stage_count(home.path(), id.as_str()),
        0,
        "concurrent approval must remove losing stages"
    );

    let before: (
        String,
        i64,
        String,
        i64,
        Vec<u8>,
        String,
        String,
        String,
        String,
    ) = sqlx::query_as(
        "SELECT candidate_id, candidate_version, turn_id, turn_sequence, document, \
             document_sha256, policy_sha256, operator_id, operator_action_id \
             FROM roe_approvals WHERE work_id = ?",
    )
    .bind(id.as_str())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(
        sqlx::query("UPDATE roe_approvals SET document_sha256 = 'changed' WHERE work_id = ?")
            .bind(id.as_str())
            .execute(&pool)
            .await
            .is_err()
    );
    assert!(
        sqlx::query("UPDATE roe_candidates SET document_sha256 = 'changed' WHERE id = ?")
            .bind(&candidate.id)
            .execute(&pool)
            .await
            .is_err()
    );
    assert!(
        sqlx::query("DELETE FROM roe_approvals WHERE work_id = ?")
            .bind(id.as_str())
            .execute(&pool)
            .await
            .is_err(),
        "approval ledger must be immutable"
    );
    let roe = home
        .path()
        .join("workspace")
        .join(id.as_str())
        .join("plan/roe.json");
    fs::remove_file(&roe).unwrap();
    sqlx::query("UPDATE roe_publications SET state = 'pending' WHERE work_id = ?")
        .bind(id.as_str())
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE works SET state = 'approval_pending' WHERE id = ?")
        .bind(id.as_str())
        .execute(&pool)
        .await
        .unwrap();

    let pending = first.roe_approval(&id).await.unwrap().unwrap();
    assert_eq!(pending.publication_state, "pending");
    assert!(!roe.exists(), "GET must not reconcile publication");
    let recovered = first.approve_roe(&id, &expected, action).await.unwrap();
    assert_eq!(recovered.publication_state, "approved");
    assert_eq!(fs::read(roe).unwrap(), candidate.document);
    let after: (
        String,
        i64,
        String,
        i64,
        Vec<u8>,
        String,
        String,
        String,
        String,
    ) = sqlx::query_as(
        "SELECT candidate_id, candidate_version, turn_id, turn_sequence, document, \
             document_sha256, policy_sha256, operator_id, operator_action_id \
             FROM roe_approvals WHERE work_id = ?",
    )
    .bind(id.as_str())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        after, before,
        "publication recovery must not mutate evidence"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn special_projection_path_is_denied_without_replacement() {
    use std::os::unix::fs::symlink;
    let (home, store, id, turn) = ready().await;
    let candidate = store
        .propose_roe_draft(&id, &scope(), &turn, None)
        .await
        .unwrap();
    let outside = tempfile::tempdir().unwrap();
    let workspace = home.path().join("workspace").join(id.as_str());
    symlink(outside.path(), workspace.join("plan")).unwrap();
    assert!(
        store
            .approve_roe(
                &id,
                &preview(&candidate),
                "00000000-0000-4000-8000-000000000004"
            )
            .await
            .is_err()
    );
    assert!(!outside.path().join("roe.json").exists());
    assert_eq!(
        store.get(&id).await.unwrap().unwrap().state,
        WorkState::NeedsAttention
    );
}
