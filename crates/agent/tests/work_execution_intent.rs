use chrono::{Duration, Utc};
use decepticon_quantum_runtime::work_store::{
    ApprovalPreview, ExecutionIntent, ExpectedTurn, PinnedSandboxImage, SandboxReconciliationState,
    ScopeDraft, StartExecution, WorkId, WorkStore, WorkStoreError,
};
use sqlx::{Connection, Executor, SqliteConnection, SqlitePool, sqlite::SqliteConnectOptions};

const IMAGE: &str = "ghcr.io/bittersecurity/decepticon-sandbox@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const NEXT_IMAGE: &str = "ghcr.io/bittersecurity/decepticon-sandbox@sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn image(value: &str) -> PinnedSandboxImage {
    PinnedSandboxImage::parse(value).unwrap()
}

fn scope() -> ScopeDraft {
    let now = Utc::now();
    ScopeDraft {
        client: "Synthetic client".into(),
        authorization_reference: "AUTH-EXECUTION-1".into(),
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

struct ApprovedWork {
    home: tempfile::TempDir,
    store: WorkStore,
    id: WorkId,
    start: StartExecution,
}

async fn approved_work() -> ApprovedWork {
    let home = tempfile::tempdir().unwrap();
    let store = WorkStore::open(home.path()).await.unwrap();
    let work = store
        .create_from_first_message("create-execution", "Assess example.test")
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
    let expected_turn = ExpectedTurn {
        id: turn.id,
        sequence: turn.sequence,
    };
    let candidate = store
        .propose_roe_draft(&work.id, &scope(), &expected_turn, None)
        .await
        .unwrap();
    let preview = ApprovalPreview {
        candidate_id: candidate.id.clone(),
        candidate_version: candidate.version,
        turn_id: candidate.turn_id.clone(),
        turn_sequence: candidate.turn_sequence,
        document_sha256: candidate.document_sha256.clone(),
        policy_sha256: candidate.policy_sha256.clone(),
    };
    let approval = store
        .approve_roe(&work.id, &preview, "00000000-0000-4000-8000-000000000051")
        .await
        .unwrap();
    ApprovedWork {
        home,
        store,
        id: work.id,
        start: StartExecution {
            client_request_id: "start-execution-1".into(),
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
async fn intent_and_pending_reconciliation_commit_together_and_replay_uses_stored_image() {
    let ApprovedWork {
        home,
        store,
        id,
        start,
    } = approved_work().await;
    let created = store
        .claim_execution_intent(&id, &start, &image(IMAGE))
        .await
        .unwrap();
    assert_eq!(created.work_id, id);
    assert_eq!(created.client_request_id, start.client_request_id);
    assert_eq!(created.candidate_id, start.expected_candidate_id);
    assert_eq!(created.candidate_version, start.expected_candidate_version);
    assert_eq!(created.turn_id, start.expected_turn_id);
    assert_eq!(created.turn_sequence, start.expected_turn_sequence);
    assert_eq!(
        created.operator_action_id,
        start.expected_operator_action_id
    );
    assert_eq!(created.roe_sha256, start.expected_roe_sha256);
    assert_eq!(created.policy_sha256, start.expected_policy_sha256);
    assert_eq!(created.sandbox_image.as_str(), IMAGE);
    assert_eq!(
        store.execution_intent(&id).await.unwrap(),
        Some(created.clone())
    );
    let reconciliation = store.sandbox_reconciliation(&id).await.unwrap().unwrap();
    assert_eq!(reconciliation.intent_id, created.id);
    assert_eq!(reconciliation.state, SandboxReconciliationState::Pending);
    assert_eq!(reconciliation.reason_code, None);

    drop(store);
    let reopened = WorkStore::open(home.path()).await.unwrap();
    assert_eq!(
        reopened
            .claim_execution_intent(&id, &start, &image(NEXT_IMAGE))
            .await
            .unwrap(),
        created
    );
}

#[tokio::test]
async fn intent_claim_rejects_changed_replay_competing_request_and_stale_approval() {
    let ApprovedWork {
        home,
        store,
        id,
        start,
    } = approved_work().await;
    store
        .claim_execution_intent(&id, &start, &image(IMAGE))
        .await
        .unwrap();

    let mut changed = start.clone();
    changed.expected_policy_sha256 = "b".repeat(64);
    assert!(matches!(
        store
            .claim_execution_intent(&id, &changed, &image(IMAGE))
            .await,
        Err(WorkStoreError::RequestConflict)
    ));

    let mut competing = start.clone();
    competing.client_request_id = "start-execution-2".into();
    assert!(matches!(
        store
            .claim_execution_intent(&id, &competing, &image(IMAGE))
            .await,
        Err(WorkStoreError::RequestConflict)
    ));

    drop(store);
    let second = WorkStore::open(home.path()).await.unwrap();
    assert!(
        second
            .claim_execution_intent(&id, &start, &image(NEXT_IMAGE))
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn new_intent_requires_live_exact_approval_and_published_bytes() {
    let ApprovedWork {
        home,
        store,
        id,
        start,
    } = approved_work().await;

    let mut stale = start.clone();
    stale.expected_candidate_version += 1;
    assert!(matches!(
        store
            .claim_execution_intent(&id, &stale, &image(IMAGE))
            .await,
        Err(WorkStoreError::RequestConflict)
    ));

    let roe = home
        .path()
        .join("workspace")
        .join(id.as_str())
        .join("plan/roe.json");
    std::fs::write(roe, b"foreign").unwrap();
    assert!(matches!(
        store
            .claim_execution_intent(&id, &start, &image(IMAGE))
            .await,
        Err(WorkStoreError::NeedsAttention)
    ));
    assert!(store.execution_intent(&id).await.unwrap().is_none());
    assert!(store.sandbox_reconciliation(&id).await.unwrap().is_none());
}

#[tokio::test]
async fn concurrent_claims_commit_one_intent_and_one_reconciliation() {
    let ApprovedWork {
        home,
        store: first,
        id,
        start,
    } = approved_work().await;
    let second = WorkStore::open(home.path()).await.unwrap();
    let mut competing = start.clone();
    competing.client_request_id = "start-execution-2".into();
    let pinned_image = image(IMAGE);
    let (left, right) = tokio::join!(
        first.claim_execution_intent(&id, &start, &pinned_image),
        second.claim_execution_intent(&id, &competing, &pinned_image),
    );
    assert_eq!(left.is_ok() as u8 + right.is_ok() as u8, 1);
    assert!(matches!(
        left.as_ref().err().or(right.as_ref().err()),
        Some(WorkStoreError::RequestConflict)
    ));

    drop(first);
    drop(second);
    let database = home.path().join("state/engagements/index.sqlite");
    let pool = SqlitePool::connect(&format!("sqlite:{}", database.display()))
        .await
        .unwrap();
    let counts: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM execution_intents), \
         (SELECT COUNT(*) FROM sandbox_reconciliations)",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(counts, (1, 1));
}

async fn v5_rows(pool: &SqlitePool) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT 'works', hex(id)||':'||hex(create_request_id)||':'||hex(title)||':'||hex(state)||':'||hex(created_at)||':'||hex(owner_nonce) FROM works \
         UNION ALL SELECT 'messages', hex(id)||':'||hex(work_id)||':'||hex(client_request_id)||':'||hex(role)||':'||hex(content)||':'||hex(created_at) FROM messages \
         UNION ALL SELECT 'intake_turns', CAST(sequence AS TEXT)||':'||hex(id)||':'||hex(work_id)||':'||hex(client_request_id)||':'||hex(user_content)||':'||COALESCE(hex(assistant_content), 'NULL')||':'||hex(state)||':'||COALESCE(hex(model_route), 'NULL')||':'||COALESCE(hex(thread_id), 'NULL')||':'||COALESCE(hex(run_id), 'NULL')||':'||hex(created_at)||':'||hex(updated_at) FROM intake_turns \
         UNION ALL SELECT 'work_drafts', hex(work_id)||':'||hex(content)||':'||COALESCE(hex(request_id), 'NULL')||':'||CAST(revision AS TEXT) FROM work_drafts \
         UNION ALL SELECT 'intake_conversations', hex(work_id)||':'||hex(conversation_id)||':'||hex(graph_id)||':'||hex(workflow_revision)||':'||hex(initial_model_route)||':'||hex(created_at) FROM intake_conversations \
         UNION ALL SELECT 'roe_candidates', hex(id)||':'||hex(work_id)||':'||CAST(version AS TEXT)||':'||hex(turn_id)||':'||CAST(turn_sequence AS TEXT)||':'||hex(document)||':'||hex(document_sha256)||':'||hex(policy_sha256)||':'||hex(created_at) FROM roe_candidates \
         UNION ALL SELECT 'roe_approvals', hex(work_id)||':'||hex(candidate_id)||':'||CAST(candidate_version AS TEXT)||':'||hex(turn_id)||':'||CAST(turn_sequence AS TEXT)||':'||hex(document)||':'||hex(document_sha256)||':'||hex(policy_sha256)||':'||hex(approved_at)||':'||hex(operator_id)||':'||hex(operator_action_id) FROM roe_approvals \
         UNION ALL SELECT 'roe_publications', hex(work_id)||':'||hex(state)||':'||hex(updated_at) FROM roe_publications \
         ORDER BY 1, 2",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn v5_upgrade_preserves_every_existing_row_and_adds_empty_execution_tables() {
    let ApprovedWork { home, store, .. } = approved_work().await;
    drop(store);
    let database = home.path().join("state/engagements/index.sqlite");
    let mut previous =
        SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&database))
            .await
            .unwrap();
    for statement in [
        "DROP TABLE IF EXISTS quantum_observation_commits",
        "DROP TABLE IF EXISTS quantum_saver_manifest_entries",
        "DROP TABLE IF EXISTS quantum_saver_manifests",
        "DROP TABLE IF EXISTS writes",
        "DROP TABLE IF EXISTS checkpoints",
        "DROP TABLE quantum_run_checkpoints",
        "DROP TABLE quantum_run_events",
        "DROP TABLE quantum_run_attempts",
        "DROP TABLE quantum_runs",
        "DROP INDEX sandbox_bindings_quantum_identity_idx",
        "DROP TRIGGER IF EXISTS execution_intents_no_update",
        "DROP TRIGGER IF EXISTS execution_intents_no_delete",
        "DROP TRIGGER IF EXISTS reconciliation_admitted_requires_binding_insert",
        "DROP TRIGGER IF EXISTS reconciliation_admitted_requires_binding_update",
        "DROP TRIGGER IF EXISTS reconciliation_binding_prevents_demotion",
        "DROP TRIGGER IF EXISTS sandbox_bindings_admit_reconciliation",
        "DROP TRIGGER IF EXISTS sandbox_bindings_no_update",
        "DROP TRIGGER IF EXISTS sandbox_bindings_no_delete",
        "DROP TABLE IF EXISTS sandbox_bindings",
        "DROP TABLE IF EXISTS sandbox_reconciliations",
        "DROP TABLE IF EXISTS execution_intents",
        "PRAGMA user_version = 5",
    ] {
        previous.execute(statement).await.unwrap();
    }
    previous.close().await.unwrap();

    let pool = SqlitePool::connect(&format!("sqlite:{}", database.display()))
        .await
        .unwrap();
    let before = v5_rows(&pool).await;
    pool.close().await;
    let upgraded = WorkStore::open(home.path()).await.unwrap();
    drop(upgraded);

    let pool = SqlitePool::connect(&format!("sqlite:{}", database.display()))
        .await
        .unwrap();
    assert_eq!(v5_rows(&pool).await, before);
    let version: i64 = sqlx::query_scalar("PRAGMA user_version")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(version, 10);
    let counts: (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM execution_intents), \
         (SELECT COUNT(*) FROM sandbox_reconciliations), \
         (SELECT COUNT(*) FROM sandbox_bindings), \
         (SELECT COUNT(*) FROM quantum_observation_commits)",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(counts, (0, 0, 0, 0));
}

#[tokio::test]
async fn v6_intents_are_immutable_and_reconciliation_is_mutable() {
    let ApprovedWork {
        home,
        store,
        id,
        start,
    } = approved_work().await;
    let intent: ExecutionIntent = store
        .claim_execution_intent(&id, &start, &image(IMAGE))
        .await
        .unwrap();
    drop(store);
    let database = home.path().join("state/engagements/index.sqlite");
    let pool = SqlitePool::connect(&format!("sqlite:{}", database.display()))
        .await
        .unwrap();
    assert!(
        sqlx::query("UPDATE execution_intents SET sandbox_image = 'changed' WHERE id = ?")
            .bind(&intent.id)
            .execute(&pool)
            .await
            .is_err()
    );
    assert!(
        sqlx::query("DELETE FROM execution_intents WHERE id = ?")
            .bind(&intent.id)
            .execute(&pool)
            .await
            .is_err()
    );
    sqlx::query(
        "UPDATE sandbox_reconciliations SET state = 'reconciling', updated_at = ? \
         WHERE intent_id = ?",
    )
    .bind("2026-12-21T12:01:00+00:00")
    .bind(&intent.id)
    .execute(&pool)
    .await
    .unwrap();
    let state: String =
        sqlx::query_scalar("SELECT state FROM sandbox_reconciliations WHERE intent_id = ?")
            .bind(&intent.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(state, "reconciling");
    pool.close().await;

    let reopened = WorkStore::open(home.path()).await.unwrap();
    assert_eq!(
        reopened
            .sandbox_reconciliation(&id)
            .await
            .unwrap()
            .unwrap()
            .state,
        SandboxReconciliationState::Reconciling
    );
}

#[test]
fn pinned_image_rejects_non_distribution_or_mutable_references() {
    for invalid in [
        "%%%/image@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "ghcr.io/team/bad image@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "https://ghcr.io/team/image@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "ghcr.io/team/image:latest@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "team:bad/image@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "host:1:2/image@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "ghcr.io/team:123/image@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "ghcr.io/team...bad/image@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "ghcr.io/team___bad/image@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "ghcr.io/team._bad/image@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "[fe80::1%eth0]/team/image@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "[::ffff:192.0.2.1]/team/image@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "[::192.0.2.1]/team/image@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "-registry.example/team/image@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "ghcr.io/Team/image@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "ghcr.io/team/image@sha256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
        "ghcr.io/team/image@sha256:gggggggggggggggggggggggggggggggggggggggggggggggggggggggggggggggg",
        "ghcr.io/team/image@sha256:aaaa",
    ] {
        assert!(PinnedSandboxImage::parse(invalid).is_err(), "{invalid}");
    }
    let oversized_path = format!("ghcr.io/{}@sha256:{}", "a".repeat(256), "a".repeat(64));
    assert!(PinnedSandboxImage::parse(&oversized_path).is_err());

    for valid in [
        "ghcr.io/team.name/image@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "ghcr.io/team_name/image@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "ghcr.io/team__name/image@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "ghcr.io/team---name/image@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "registry.example:5000/team/image@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "[2001:db8::1]:5000/team/image@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "Registry.Example:5000/team/image@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    ] {
        assert_eq!(PinnedSandboxImage::parse(valid).unwrap().as_str(), valid);
    }
    let maximum_path = format!(
        "registry.example/{}/image@sha256:{}",
        "a".repeat(249),
        "a".repeat(64)
    );
    assert_eq!(
        PinnedSandboxImage::parse(&maximum_path).unwrap().as_str(),
        maximum_path
    );
    assert_eq!(image(IMAGE).as_str(), IMAGE);
}

#[tokio::test]
async fn admitted_state_requires_a_matching_binding() {
    let ApprovedWork {
        home,
        store,
        id,
        start,
    } = approved_work().await;
    store
        .claim_execution_intent(&id, &start, &image(IMAGE))
        .await
        .unwrap();
    drop(store);
    let database = home.path().join("state/engagements/index.sqlite");
    let pool = SqlitePool::connect(&format!("sqlite:{}", database.display()))
        .await
        .unwrap();
    assert!(
        sqlx::query("UPDATE sandbox_reconciliations SET state = 'admitted' WHERE work_id = ?")
            .bind(id.as_str())
            .execute(&pool)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn immutable_binding_receipt_is_the_only_admitted_transition() {
    let ApprovedWork {
        home,
        store,
        id,
        start,
    } = approved_work().await;
    let intent = store
        .claim_execution_intent(&id, &start, &image(IMAGE))
        .await
        .unwrap();
    drop(store);
    let database = home.path().join("state/engagements/index.sqlite");
    let pool = SqlitePool::connect(&format!("sqlite:{}", database.display()))
        .await
        .unwrap();
    sqlx::query("UPDATE sandbox_reconciliations SET state = 'reconciling' WHERE work_id = ?")
        .bind(id.as_str())
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO sandbox_bindings \
         (work_id, intent_id, workspace_id, workspace_name, sandbox_id, sandbox_name, \
          runtime_generation, effective_policy_version, effective_policy_sha256, \
          image_evidence, binding_digest, admitted_at) \
         VALUES (?, ?, 'workspace-id', 'dw-aaaaaaaaaaaaaaaa', 'sandbox-id', \
                 'ds-aaaaaaaaaaaaaaaa', 'generation-1', 1, ?, NULL, ?, ?)",
    )
    .bind(id.as_str())
    .bind(&intent.id)
    .bind("b".repeat(64))
    .bind("c".repeat(64))
    .bind(Utc::now().to_rfc3339())
    .execute(&pool)
    .await
    .unwrap();
    let state: String =
        sqlx::query_scalar("SELECT state FROM sandbox_reconciliations WHERE work_id = ?")
            .bind(id.as_str())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(state, "admitted");
    assert!(
        sqlx::query("UPDATE sandbox_bindings SET sandbox_id = 'changed' WHERE work_id = ?")
            .bind(id.as_str())
            .execute(&pool)
            .await
            .is_err()
    );
    assert!(
        sqlx::query("DELETE FROM sandbox_bindings WHERE work_id = ?")
            .bind(id.as_str())
            .execute(&pool)
            .await
            .is_err()
    );
    pool.close().await;
    WorkStore::open(home.path()).await.unwrap();
}

#[tokio::test]
async fn v6_open_rejects_same_named_noop_trigger() {
    let ApprovedWork { home, store, .. } = approved_work().await;
    drop(store);
    let database = home.path().join("state/engagements/index.sqlite");
    let pool = SqlitePool::connect(&format!("sqlite:{}", database.display()))
        .await
        .unwrap();
    sqlx::query("DROP TRIGGER execution_intents_no_update")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "CREATE TRIGGER execution_intents_no_update BEFORE UPDATE ON execution_intents \
         BEGIN SELECT 1; END",
    )
    .execute(&pool)
    .await
    .unwrap();
    pool.close().await;
    assert!(matches!(
        WorkStore::open(home.path()).await,
        Err(WorkStoreError::InvalidStoredState(_))
    ));
}

#[tokio::test]
async fn v6_open_rejects_orphan_reconciliation_from_its_own_table() {
    let ApprovedWork {
        home, store, id, ..
    } = approved_work().await;
    drop(store);
    let database = home.path().join("state/engagements/index.sqlite");
    let pool = SqlitePool::connect_with(
        SqliteConnectOptions::new()
            .filename(&database)
            .foreign_keys(false),
    )
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO sandbox_reconciliations \
         (work_id, intent_id, state, attempt_token, reason_code, created_at, updated_at) \
         VALUES (?, 'intent-00000000-0000-4000-8000-000000000099', 'pending', \
                 'attempt-00000000-0000-4000-8000-000000000099', NULL, ?, ?)",
    )
    .bind(id.as_str())
    .bind(Utc::now().to_rfc3339())
    .bind(Utc::now().to_rfc3339())
    .execute(&pool)
    .await
    .unwrap();
    pool.close().await;
    assert!(matches!(
        WorkStore::open(home.path()).await,
        Err(WorkStoreError::InvalidStoredState(_))
    ));
}

#[tokio::test]
async fn v6_open_rejects_fk_free_lookalike_binding_table_with_zero_rows() {
    let ApprovedWork { home, store, .. } = approved_work().await;
    drop(store);
    let database = home.path().join("state/engagements/index.sqlite");
    let pool = SqlitePool::connect_with(
        SqliteConnectOptions::new()
            .filename(&database)
            .foreign_keys(false),
    )
    .await
    .unwrap();
    for statement in [
        "DROP TRIGGER reconciliation_admitted_requires_binding_insert",
        "DROP TRIGGER reconciliation_admitted_requires_binding_update",
        "DROP TRIGGER reconciliation_binding_prevents_demotion",
        "DROP TRIGGER sandbox_bindings_admit_reconciliation",
        "DROP TRIGGER sandbox_bindings_no_update",
        "DROP TRIGGER sandbox_bindings_no_delete",
        "DROP TABLE sandbox_bindings",
        "CREATE TABLE sandbox_bindings (work_id TEXT PRIMARY KEY NOT NULL, intent_id TEXT NOT NULL UNIQUE, workspace_id TEXT NOT NULL, workspace_name TEXT NOT NULL, sandbox_id TEXT NOT NULL UNIQUE, sandbox_name TEXT NOT NULL, runtime_generation TEXT NOT NULL, effective_policy_version INTEGER NOT NULL CHECK (effective_policy_version > 0), effective_policy_sha256 TEXT NOT NULL CHECK (length(effective_policy_sha256) = 64 AND effective_policy_sha256 NOT GLOB '*[^0-9a-f]*'), image_evidence TEXT, binding_digest TEXT NOT NULL UNIQUE CHECK (length(binding_digest) = 64 AND binding_digest NOT GLOB '*[^0-9a-f]*'), admitted_at TEXT NOT NULL, UNIQUE(intent_id, work_id))",
        "CREATE TRIGGER reconciliation_admitted_requires_binding_insert BEFORE INSERT ON sandbox_reconciliations WHEN NEW.state = 'admitted' AND NOT EXISTS (SELECT 1 FROM sandbox_bindings WHERE intent_id = NEW.intent_id AND work_id = NEW.work_id) BEGIN SELECT RAISE(ABORT, 'admitted reconciliation requires binding'); END",
        "CREATE TRIGGER reconciliation_admitted_requires_binding_update BEFORE UPDATE OF state ON sandbox_reconciliations WHEN NEW.state = 'admitted' AND NOT EXISTS (SELECT 1 FROM sandbox_bindings WHERE intent_id = NEW.intent_id AND work_id = NEW.work_id) BEGIN SELECT RAISE(ABORT, 'admitted reconciliation requires binding'); END",
        "CREATE TRIGGER reconciliation_binding_prevents_demotion BEFORE UPDATE OF state ON sandbox_reconciliations WHEN OLD.state = 'admitted' AND NEW.state != 'admitted' BEGIN SELECT RAISE(ABORT, 'admitted reconciliation is final'); END",
        "CREATE TRIGGER sandbox_bindings_admit_reconciliation AFTER INSERT ON sandbox_bindings BEGIN UPDATE sandbox_reconciliations SET state = 'admitted', reason_code = NULL, updated_at = NEW.admitted_at WHERE intent_id = NEW.intent_id AND work_id = NEW.work_id AND state = 'reconciling'; SELECT CASE WHEN changes() != 1 THEN RAISE(ABORT, 'binding requires reconciling owner') END; END",
        "CREATE TRIGGER sandbox_bindings_no_update BEFORE UPDATE ON sandbox_bindings BEGIN SELECT RAISE(ABORT, 'sandbox bindings are immutable'); END",
        "CREATE TRIGGER sandbox_bindings_no_delete BEFORE DELETE ON sandbox_bindings WHEN EXISTS (SELECT 1 FROM works WHERE id = OLD.work_id) BEGIN SELECT RAISE(ABORT, 'sandbox bindings are immutable'); END",
    ] {
        pool.execute(statement).await.unwrap();
    }
    pool.close().await;
    assert!(matches!(
        WorkStore::open(home.path()).await,
        Err(WorkStoreError::InvalidStoredState(_))
    ));
}

#[cfg(unix)]
#[tokio::test]
async fn intent_claim_rejects_symlinked_or_wrong_mode_published_roe() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let first = approved_work().await;
    let roe = first
        .home
        .path()
        .join("workspace")
        .join(first.id.as_str())
        .join("plan/roe.json");
    std::fs::set_permissions(&roe, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(matches!(
        first
            .store
            .claim_execution_intent(&first.id, &first.start, &image(IMAGE))
            .await,
        Err(WorkStoreError::NeedsAttention)
    ));

    let second = approved_work().await;
    let roe = second
        .home
        .path()
        .join("workspace")
        .join(second.id.as_str())
        .join("plan/roe.json");
    let bytes = std::fs::read(&roe).unwrap();
    let foreign = second.home.path().join("foreign-roe.json");
    std::fs::write(&foreign, bytes).unwrap();
    std::fs::remove_file(&roe).unwrap();
    symlink(foreign, roe).unwrap();
    assert!(matches!(
        second
            .store
            .claim_execution_intent(&second.id, &second.start, &image(IMAGE))
            .await,
        Err(WorkStoreError::NeedsAttention)
    ));
}

#[tokio::test]
async fn v6_open_rejects_a_missing_intent_immutability_trigger() {
    let ApprovedWork { home, store, .. } = approved_work().await;
    drop(store);
    let database = home.path().join("state/engagements/index.sqlite");
    let pool = SqlitePool::connect(&format!("sqlite:{}", database.display()))
        .await
        .unwrap();
    sqlx::query("DROP TRIGGER execution_intents_no_update")
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
    assert!(matches!(
        WorkStore::open(home.path()).await,
        Err(WorkStoreError::InvalidStoredState(_))
    ));
}
