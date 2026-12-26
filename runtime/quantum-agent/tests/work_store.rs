use decepticon_quantum_runtime::work_store::{Work, WorkId, WorkState, WorkStore, WorkStoreError};
use sqlx::{Connection, SqliteConnection, SqlitePool, sqlite::SqliteConnectOptions};
use std::{fs, path::Path};

async fn remove_v8_tables(connection: &mut SqliteConnection) {
    remove_v9_tables(connection).await;
    for statement in [
        "DROP TABLE quantum_run_checkpoints",
        "DROP TABLE quantum_run_events",
        "DROP TABLE quantum_run_attempts",
        "DROP TABLE quantum_runs",
        "DROP INDEX sandbox_bindings_quantum_identity_idx",
    ] {
        sqlx::query(statement)
            .execute(&mut *connection)
            .await
            .unwrap();
    }
}

async fn remove_v9_tables(connection: &mut SqliteConnection) {
    for statement in [
        "DROP TABLE IF EXISTS quantum_observation_commits",
        "DROP TABLE IF EXISTS quantum_saver_manifest_entries",
        "DROP TABLE IF EXISTS quantum_saver_manifests",
        "DROP TABLE IF EXISTS writes",
        "DROP TABLE IF EXISTS checkpoints",
    ] {
        sqlx::query(statement)
            .execute(&mut *connection)
            .await
            .unwrap();
    }
}

async fn remove_v6_tables(connection: &mut SqliteConnection) {
    remove_v8_tables(connection).await;
    for statement in [
        "DROP TRIGGER execution_intents_no_update",
        "DROP TRIGGER execution_intents_no_delete",
        "DROP TRIGGER reconciliation_admitted_requires_binding_insert",
        "DROP TRIGGER reconciliation_admitted_requires_binding_update",
        "DROP TRIGGER reconciliation_binding_prevents_demotion",
        "DROP TRIGGER sandbox_bindings_admit_reconciliation",
        "DROP TRIGGER sandbox_bindings_no_update",
        "DROP TRIGGER sandbox_bindings_no_delete",
        "DROP TABLE sandbox_bindings",
        "DROP TABLE sandbox_reconciliations",
        "DROP TABLE execution_intents",
    ] {
        sqlx::query(statement)
            .execute(&mut *connection)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn first_message_is_atomic_and_idempotent_across_reopen() {
    let home = tempfile::tempdir().unwrap();
    let store = WorkStore::open(home.path()).await.unwrap();
    let first = store
        .create_from_first_message("desktop-1", "  Test  example.com  ")
        .await
        .unwrap();
    assert_eq!(first.state, WorkState::Provisioning);
    assert_eq!(first.title, "Test example.com");
    assert_eq!(store.list().await.unwrap(), vec![first.clone()]);
    let message = store.first_message(&first.id).await.unwrap().unwrap();
    assert_eq!(message.content, "  Test  example.com  ");

    drop(store);
    let reopened = WorkStore::open(home.path()).await.unwrap();
    let retry = reopened
        .create_from_first_message("desktop-1", "  Test  example.com  ")
        .await
        .unwrap();
    assert_eq!(retry, first);
    assert_eq!(reopened.list().await.unwrap().len(), 1);
    assert_eq!(
        reopened.first_message(&first.id).await.unwrap(),
        Some(message)
    );
}

#[tokio::test]
async fn v8_reopen_adds_the_official_quantum_saver_schema_without_changing_work() {
    let home = tempfile::tempdir().unwrap();
    let store = WorkStore::open(home.path()).await.unwrap();
    let work = store
        .create_from_first_message("v7-quantum-ledger", "Assess example.com")
        .await
        .unwrap();
    drop(store);

    let database = home.path().join("state/engagements/index.sqlite");
    let mut previous =
        SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&database))
            .await
            .unwrap();
    remove_v9_tables(&mut previous).await;
    sqlx::query("PRAGMA user_version = 8")
        .execute(&mut previous)
        .await
        .unwrap();
    previous.close().await.unwrap();

    let reopened = WorkStore::open(home.path()).await.unwrap();
    assert_eq!(reopened.get(&work.id).await.unwrap(), Some(work));
    drop(reopened);

    let verified = SqlitePool::connect(&format!("sqlite:{}", database.display()))
        .await
        .unwrap();
    let version: i64 = sqlx::query_scalar("PRAGMA user_version")
        .fetch_one(&verified)
        .await
        .unwrap();
    assert_eq!(version, 10);
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_schema WHERE type = 'table' AND \
         (name LIKE 'quantum_%' OR name IN ('checkpoints', 'writes')) \
         ORDER BY name",
    )
    .fetch_all(&verified)
    .await
    .unwrap();
    assert_eq!(
        tables,
        [
            "checkpoints",
            "quantum_observation_commits",
            "quantum_run_attempts",
            "quantum_run_checkpoints",
            "quantum_run_events",
            "quantum_runs",
            "quantum_saver_manifest_entries",
            "quantum_saver_manifests",
            "writes",
        ]
    );
    let rows: (i64, i64, i64, i64, i64, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM quantum_runs), \
         (SELECT COUNT(*) FROM quantum_run_attempts), \
         (SELECT COUNT(*) FROM quantum_run_events), \
         (SELECT COUNT(*) FROM quantum_run_checkpoints), \
         (SELECT COUNT(*) FROM checkpoints), \
         (SELECT COUNT(*) FROM writes), \
         (SELECT COUNT(*) FROM quantum_saver_manifests), \
         (SELECT COUNT(*) FROM quantum_saver_manifest_entries), \
         (SELECT COUNT(*) FROM quantum_observation_commits)",
    )
    .fetch_one(&verified)
    .await
    .unwrap();
    assert_eq!(rows, (0, 0, 0, 0, 0, 0, 0, 0, 0));

    let checkpoint_columns: Vec<String> =
        sqlx::query_scalar("SELECT name FROM pragma_table_info('checkpoints') ORDER BY cid")
            .fetch_all(&verified)
            .await
            .unwrap();
    assert_eq!(
        checkpoint_columns,
        [
            "thread_id",
            "checkpoint_ns",
            "checkpoint_id",
            "parent_checkpoint_id",
            "type",
            "checkpoint",
            "metadata",
        ]
    );
    let write_columns: Vec<String> =
        sqlx::query_scalar("SELECT name FROM pragma_table_info('writes') ORDER BY cid")
            .fetch_all(&verified)
            .await
            .unwrap();
    assert_eq!(
        write_columns,
        [
            "thread_id",
            "checkpoint_ns",
            "checkpoint_id",
            "task_id",
            "task_path",
            "idx",
            "channel",
            "type",
            "value",
        ]
    );
    let manifest_columns: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM pragma_table_info('quantum_saver_manifests') ORDER BY cid",
    )
    .fetch_all(&verified)
    .await
    .unwrap();
    assert_eq!(
        manifest_columns,
        [
            "run_id",
            "checkpoint_namespace",
            "checkpoint_id",
            "attempt_id",
            "observed_event_sequence",
            "thread_id",
            "raw_checkpoint_namespace",
            "raw_checkpoint_id",
            "parent_checkpoint_namespace",
            "parent_checkpoint_id",
            "attempt_ordinal",
            "graph_id",
            "graph_revision_sha256",
            "checkpoint_config_sha256",
            "metadata_sha256",
            "entry_count",
            "manifest_sha256",
            "checkpoint_bytes_total",
            "metadata_bytes_total",
            "writes_bytes_total",
            "saver_format_version",
            "attested_at",
        ]
    );
    let entry_columns: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM pragma_table_info('quantum_saver_manifest_entries') ORDER BY cid",
    )
    .fetch_all(&verified)
    .await
    .unwrap();
    assert_eq!(
        entry_columns,
        [
            "run_id",
            "checkpoint_namespace",
            "checkpoint_id",
            "ordinal",
            "role",
            "raw_checkpoint_namespace",
            "raw_checkpoint_id",
            "parent_checkpoint_id",
            "checkpoint_type",
            "checkpoint_sha256",
            "checkpoint_bytes",
            "metadata_sha256",
            "metadata_bytes",
            "writes_sha256",
            "writes_count",
            "writes_bytes",
        ]
    );
    let saver_triggers: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_schema WHERE type = 'trigger' AND \
         name LIKE 'quantum_saver_%' ORDER BY name",
    )
    .fetch_all(&verified)
    .await
    .unwrap();
    assert_eq!(
        saver_triggers,
        [
            "quantum_saver_checkpoint_no_delete",
            "quantum_saver_checkpoint_no_insert",
            "quantum_saver_checkpoint_no_update",
            "quantum_saver_entries_no_delete",
            "quantum_saver_entries_no_update",
            "quantum_saver_manifest_no_delete",
            "quantum_saver_manifest_no_update",
            "quantum_saver_writes_no_delete",
            "quantum_saver_writes_no_insert",
            "quantum_saver_writes_no_update",
        ]
    );
    let checkpoint_schema: String = sqlx::query_scalar(
        "SELECT sql FROM sqlite_schema WHERE type = 'table' AND name = 'checkpoints'",
    )
    .fetch_one(&verified)
    .await
    .unwrap();
    assert!(checkpoint_schema.contains("checkpoint_ns TEXT NOT NULL DEFAULT ''"));
    assert!(checkpoint_schema.contains("PRIMARY KEY (thread_id, checkpoint_ns, checkpoint_id)"));
    let writes_schema: String = sqlx::query_scalar(
        "SELECT sql FROM sqlite_schema WHERE type = 'table' AND name = 'writes'",
    )
    .fetch_one(&verified)
    .await
    .unwrap();
    assert!(writes_schema.contains("task_path TEXT NOT NULL DEFAULT ''"));
    assert!(
        writes_schema
            .contains("PRIMARY KEY (thread_id, checkpoint_ns, checkpoint_id, task_id, idx)")
    );
    let run_schema: String = sqlx::query_scalar(
        "SELECT sql FROM sqlite_schema WHERE type = 'table' AND name = 'quantum_runs'",
    )
    .fetch_one(&verified)
    .await
    .unwrap();
    assert!(!run_schema.contains("UNIQUE(id, active_attempt_id)"));
    let attempt_schema: String = sqlx::query_scalar(
        "SELECT sql FROM sqlite_schema WHERE type = 'table' AND name = 'quantum_run_attempts'",
    )
    .fetch_one(&verified)
    .await
    .unwrap();
    assert!(attempt_schema.contains("operation = 'resume' OR resume_value_sha256 IS NULL"));
    let receipt_schema: String = sqlx::query_scalar(
        "SELECT sql FROM sqlite_schema WHERE type = 'table' AND name = 'quantum_run_checkpoints'",
    )
    .fetch_one(&verified)
    .await
    .unwrap();
    assert!(!receipt_schema.contains("UNIQUE(run_id, checkpoint_namespace, checkpoint_id)"));
    for component in [
        "checkpoint_namespace",
        "checkpoint_id",
        "parent_checkpoint_namespace",
        "parent_checkpoint_id",
    ] {
        assert!(receipt_schema.contains(&format!(
            "length(CAST({component} AS BLOB)) BETWEEN 1 AND 512"
        )));
    }
}

#[tokio::test]
async fn actual_v7_upgrade_preserves_work_intent_and_binding_rows() {
    let home = tempfile::tempdir().unwrap();
    let store = WorkStore::open(home.path()).await.unwrap();
    let work = store
        .create_from_first_message("v7-preservation", "Assess exact.example")
        .await
        .unwrap();
    drop(store);

    let database = home.path().join("state/engagements/index.sqlite");
    let mut previous =
        SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&database))
            .await
            .unwrap();
    sqlx::query("UPDATE works SET state = 'approved' WHERE id = ?")
        .bind(work.id.as_str())
        .execute(&mut previous)
        .await
        .unwrap();
    let owner_nonce: String = sqlx::query_scalar("SELECT owner_nonce FROM works WHERE id = ?")
        .bind(work.id.as_str())
        .fetch_one(&mut previous)
        .await
        .unwrap();
    let intent_id = "00000000-0000-4000-8000-000000000101";
    let candidate_id = "00000000-0000-4000-8000-000000000102";
    let turn_id = "00000000-0000-4000-8000-000000000103";
    let operator_action_id = "00000000-0000-4000-8000-000000000104";
    let roe_sha256 = "11".repeat(32);
    let policy_sha256 = "22".repeat(32);
    let effective_policy_sha256 = "33".repeat(32);
    let binding_digest = "44".repeat(32);
    let now = "2026-12-22T00:00:00+00:00";
    sqlx::query(
        "INSERT INTO roe_candidates \
         (id, work_id, version, turn_id, turn_sequence, document, document_sha256, \
          policy_sha256, created_at) VALUES (?, ?, 1, ?, 1, X'010203', ?, ?, ?)",
    )
    .bind(candidate_id)
    .bind(work.id.as_str())
    .bind(turn_id)
    .bind(&roe_sha256)
    .bind(&policy_sha256)
    .bind(now)
    .execute(&mut previous)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO roe_approvals \
         (work_id, candidate_id, candidate_version, turn_id, turn_sequence, document, \
          document_sha256, policy_sha256, approved_at, operator_id, operator_action_id) \
         VALUES (?, ?, 1, ?, 1, X'010203', ?, ?, ?, 'operator', ?)",
    )
    .bind(work.id.as_str())
    .bind(candidate_id)
    .bind(turn_id)
    .bind(&roe_sha256)
    .bind(&policy_sha256)
    .bind(now)
    .bind(operator_action_id)
    .execute(&mut previous)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO roe_publications (work_id, state, updated_at) VALUES (?, 'approved', ?)",
    )
    .bind(work.id.as_str())
    .bind(now)
    .execute(&mut previous)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO execution_intents \
         (id, work_id, client_request_id, owner_nonce, candidate_id, candidate_version, \
          turn_id, turn_sequence, operator_action_id, roe_sha256, policy_sha256, \
          sandbox_image, created_at) \
         VALUES (?, ?, 'intent-request', ?, ?, 1, ?, 1, ?, ?, ?, ?, ?)",
    )
    .bind(intent_id)
    .bind(work.id.as_str())
    .bind(&owner_nonce)
    .bind(candidate_id)
    .bind(turn_id)
    .bind(operator_action_id)
    .bind(&roe_sha256)
    .bind(&policy_sha256)
    .bind(format!(
        "registry.example/decepticon@sha256:{}",
        "55".repeat(32)
    ))
    .bind(now)
    .execute(&mut previous)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO sandbox_reconciliations \
         (work_id, intent_id, state, attempt_token, reason_code, created_at, updated_at) \
         VALUES (?, ?, 'reconciling', 'attempt-v7', NULL, ?, ?)",
    )
    .bind(work.id.as_str())
    .bind(intent_id)
    .bind(now)
    .bind(now)
    .execute(&mut previous)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO sandbox_bindings \
         (work_id, intent_id, workspace_id, workspace_name, sandbox_id, sandbox_name, \
          runtime_generation, effective_policy_version, effective_policy_sha256, \
          image_evidence, binding_digest, admitted_at) \
         VALUES (?, ?, 'workspace-id', 'workspace-name', 'sandbox-id', 'sandbox-name', \
          'runtime-generation', 7, ?, 'image-evidence', ?, ?)",
    )
    .bind(work.id.as_str())
    .bind(intent_id)
    .bind(&effective_policy_sha256)
    .bind(&binding_digest)
    .bind(now)
    .execute(&mut previous)
    .await
    .unwrap();
    remove_v8_tables(&mut previous).await;
    sqlx::query("PRAGMA user_version = 7")
        .execute(&mut previous)
        .await
        .unwrap();
    let before: (String, String, String) = sqlx::query_as(
        "SELECT \
         (SELECT json_array(id, create_request_id, title, state, created_at, owner_nonce) \
            FROM works WHERE id = ?), \
         (SELECT json_array(id, work_id, client_request_id, owner_nonce, candidate_id, \
            candidate_version, turn_id, turn_sequence, operator_action_id, roe_sha256, \
            policy_sha256, sandbox_image, created_at) FROM execution_intents WHERE id = ?), \
         (SELECT json_array(work_id, intent_id, workspace_id, workspace_name, sandbox_id, \
            sandbox_name, runtime_generation, effective_policy_version, \
            effective_policy_sha256, image_evidence, binding_digest, admitted_at) \
            FROM sandbox_bindings WHERE intent_id = ?)",
    )
    .bind(work.id.as_str())
    .bind(intent_id)
    .bind(intent_id)
    .fetch_one(&mut previous)
    .await
    .unwrap();
    previous.close().await.unwrap();

    let upgraded = WorkStore::open(home.path()).await.unwrap();
    assert_eq!(
        upgraded.get(&work.id).await.unwrap().unwrap().title,
        work.title
    );
    drop(upgraded);
    let mut verified =
        SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&database))
            .await
            .unwrap();
    let after: (String, String, String) = sqlx::query_as(
        "SELECT \
         (SELECT json_array(id, create_request_id, title, state, created_at, owner_nonce) \
            FROM works WHERE id = ?), \
         (SELECT json_array(id, work_id, client_request_id, owner_nonce, candidate_id, \
            candidate_version, turn_id, turn_sequence, operator_action_id, roe_sha256, \
            policy_sha256, sandbox_image, created_at) FROM execution_intents WHERE id = ?), \
         (SELECT json_array(work_id, intent_id, workspace_id, workspace_name, sandbox_id, \
            sandbox_name, runtime_generation, effective_policy_version, \
            effective_policy_sha256, image_evidence, binding_digest, admitted_at) \
            FROM sandbox_bindings WHERE intent_id = ?)",
    )
    .bind(work.id.as_str())
    .bind(intent_id)
    .bind(intent_id)
    .fetch_one(&mut verified)
    .await
    .unwrap();
    assert_eq!(after, before);
    let version: i64 = sqlx::query_scalar("PRAGMA user_version")
        .fetch_one(&mut verified)
        .await
        .unwrap();
    assert_eq!(version, 10);
    let run_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM quantum_runs")
        .fetch_one(&mut verified)
        .await
        .unwrap();
    assert_eq!(run_count, 0);
}

#[tokio::test]
async fn intake_timeline_survives_reopen_and_binds_request_bytes() {
    let home = tempfile::tempdir().unwrap();
    let store = WorkStore::open(home.path()).await.unwrap();
    let work = store
        .create_from_first_message("create", "Assess example.com")
        .await
        .unwrap();
    assert!(matches!(
        store
            .submit_intake_turn(&work.id, "second", "Exclude staging")
            .await,
        Err(WorkStoreError::NeedsAttention)
    ));
    store.provision(&work.id).await.unwrap();
    let first = store
        .intake_timeline(&work.id, 0, 1)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].user_content, "Assess example.com");
    let second = store
        .submit_intake_turn(&work.id, "second", "Exclude staging")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        store
            .submit_intake_turn(&work.id, "second", "Exclude staging")
            .await
            .unwrap(),
        Some(second.clone())
    );
    assert!(matches!(
        store
            .submit_intake_turn(&work.id, "second", "Include staging")
            .await,
        Err(WorkStoreError::RequestConflict)
    ));
    drop(store);
    let reopened = WorkStore::open(home.path()).await.unwrap();
    assert_eq!(
        reopened
            .intake_timeline(&work.id, first[0].sequence, 1)
            .await
            .unwrap(),
        Some(vec![second])
    );
    assert!(matches!(
        reopened.intake_timeline(&work.id, 0, 2).await,
        Err(WorkStoreError::InvalidInput(_))
    ));
}

#[tokio::test]
async fn intake_claim_and_recovery_preserve_turn_order_without_replay() {
    let home = tempfile::tempdir().unwrap();
    let store = WorkStore::open(home.path()).await.unwrap();
    let first = store
        .create_from_first_message("first", "Assess example.com")
        .await
        .unwrap();
    let other = store
        .create_from_first_message("other", "Assess other.test")
        .await
        .unwrap();
    assert!(
        store
            .claim_intake_turn(&first.id, "test-model")
            .await
            .unwrap()
            .is_none()
    );
    store.provision(&first.id).await.unwrap();
    store.provision(&other.id).await.unwrap();
    let claimed = store
        .claim_intake_turn(&first.id, "test-model")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claimed.state, "running");
    assert_eq!(
        store.intake_context(&claimed).await.unwrap(),
        vec![("user".into(), "Assess example.com".into())]
    );
    assert!(
        store
            .claim_intake_turn(&first.id, "test-model")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .claim_intake_turn(&other.id, "test-model")
            .await
            .unwrap()
            .is_some()
    );
    store
        .complete_intake_turn(&claimed, "Which systems are excluded?")
        .await
        .unwrap();
    let follow_up = store
        .submit_intake_turn(&first.id, "second", "Exclude staging")
        .await
        .unwrap()
        .unwrap();
    let claimed = store
        .claim_intake_turn(&first.id, "test-model")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claimed.id, follow_up.id);
    assert_eq!(
        store.intake_context(&claimed).await.unwrap(),
        vec![
            ("user".into(), "Assess example.com".into()),
            ("assistant".into(), "Which systems are excluded?".into()),
            ("user".into(), "Exclude staging".into()),
        ]
    );
    drop(store);
    let reopened = WorkStore::open(home.path()).await.unwrap();
    reopened.mark_interrupted_intake().await.unwrap();
    let timeline = reopened
        .intake_timeline(&first.id, follow_up.sequence - 1, 1)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(timeline[0].state, "uncertain");
    assert!(
        reopened
            .claim_intake_turn(&first.id, "test-model")
            .await
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        reopened
            .submit_intake_turn(&first.id, "third", "More scope")
            .await,
        Err(WorkStoreError::NeedsAttention)
    ));
    assert_eq!(
        reopened
            .submit_intake_turn(&first.id, "second", "Exclude staging")
            .await
            .unwrap()
            .unwrap()
            .state,
        "uncertain"
    );
    assert!(reopened.pending_intake_works().await.unwrap().is_empty());
}

#[tokio::test]
async fn oversized_intake_context_blocks_without_truncating_scope() {
    let home = tempfile::tempdir().unwrap();
    let store = WorkStore::open(home.path()).await.unwrap();
    let long = "A".repeat(1_048_576);
    let work = store
        .create_from_first_message("first", &long)
        .await
        .unwrap();
    store.provision(&work.id).await.unwrap();
    let first = store
        .claim_intake_turn(&work.id, "test-model")
        .await
        .unwrap()
        .unwrap();
    store.complete_intake_turn(&first, &long).await.unwrap();
    store
        .submit_intake_turn(&work.id, "second", "B")
        .await
        .unwrap();
    let second = store
        .claim_intake_turn(&work.id, "test-model")
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        store.intake_context(&second).await,
        Err(WorkStoreError::InvalidStoredState(_))
    ));
    store.block_intake_turn(&second).await.unwrap();
    let state = store
        .intake_timeline(&work.id, first.sequence, 1)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(state[0].state, "blocked");
    assert!(matches!(
        store.submit_intake_turn(&work.id, "third", "C").await,
        Err(WorkStoreError::NeedsAttention)
    ));
}

#[tokio::test]
async fn request_id_cannot_be_reused_with_different_message() {
    let home = tempfile::tempdir().unwrap();
    let store = WorkStore::open(home.path()).await.unwrap();
    store
        .create_from_first_message("desktop-1", "alpha")
        .await
        .unwrap();
    let error = store
        .create_from_first_message("desktop-1", "beta")
        .await
        .unwrap_err();
    assert!(matches!(error, WorkStoreError::RequestConflict));
    assert_eq!(store.list().await.unwrap().len(), 1);
}

#[tokio::test]
async fn concurrent_clients_create_one_work_for_one_request() {
    let home = tempfile::tempdir().unwrap();
    let desktop = WorkStore::open(home.path()).await.unwrap();
    let terminal = WorkStore::open(home.path()).await.unwrap();
    let (left, right) = tokio::join!(
        desktop.create_from_first_message("shared-request", "example.com"),
        terminal.create_from_first_message("shared-request", "example.com"),
    );
    assert_eq!(left.unwrap(), right.unwrap());
    assert_eq!(desktop.list().await.unwrap().len(), 1);
}

#[tokio::test]
async fn rename_changes_only_the_display_label() {
    let home = tempfile::tempdir().unwrap();
    let store = WorkStore::open(home.path()).await.unwrap();
    let work = store
        .create_from_first_message("one", "example.com")
        .await
        .unwrap();
    let paths = store.paths(&work.id).await.unwrap();
    let renamed = store
        .rename(&work.id, "  Acme review  ")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(renamed.id, work.id);
    assert_eq!(renamed.title, "Acme review");
    assert_eq!(renamed.state, WorkState::Provisioning);
    assert_eq!(store.paths(&work.id).await.unwrap(), paths);
    assert_eq!(
        store
            .first_message(&work.id)
            .await
            .unwrap()
            .unwrap()
            .content,
        "example.com"
    );
    assert!(matches!(
        store.rename(&work.id, "\n").await,
        Err(WorkStoreError::InvalidInput(_))
    ));
    let unknown: WorkId = "work-00000000-0000-0000-0000-000000000000".parse().unwrap();
    assert!(store.rename(&unknown, "Unknown").await.unwrap().is_none());
}

#[tokio::test]
async fn host_state_is_separate_from_mountable_workspace() {
    let home = tempfile::tempdir().unwrap();
    let store = WorkStore::open(home.path()).await.unwrap();
    let work = store
        .create_from_first_message("one", "example.com")
        .await
        .unwrap();
    let paths = store.paths(&work.id).await.unwrap().unwrap();
    let canonical_home = home.path().canonicalize().unwrap();
    assert_eq!(
        paths.workspace,
        canonical_home.join("workspace").join(work.id.as_str())
    );
    assert_eq!(
        paths.trusted_state,
        canonical_home
            .join("state/engagements")
            .join(work.id.as_str())
    );
    assert!(!paths.trusted_state.starts_with(&paths.workspace));
    assert!(!paths.workspace.starts_with(&paths.trusted_state));
    assert!(!paths.trusted_state.exists());
    assert!(!paths.workspace.exists());
    assert!(home.path().join("state/engagements/index.sqlite").exists());
    let unknown: WorkId = "work-00000000-0000-0000-0000-000000000000".parse().unwrap();
    assert!(store.paths(&unknown).await.unwrap().is_none());
}

#[tokio::test]
async fn invalid_input_writes_no_work() {
    let home = tempfile::tempdir().unwrap();
    let store = WorkStore::open(home.path()).await.unwrap();
    for (request, message) in [("", "hello"), ("line\nbreak", "hello"), ("good", " \n ")] {
        assert!(matches!(
            store.create_from_first_message(request, message).await,
            Err(WorkStoreError::InvalidInput(_))
        ));
    }
    assert!(store.list().await.unwrap().is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn rejects_symlinked_trusted_state_root() {
    use std::os::unix::fs::symlink;
    let home = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    symlink(outside.path(), home.path().join("state")).unwrap();
    assert!(matches!(
        WorkStore::open(home.path()).await,
        Err(WorkStoreError::UnsafePath(_))
    ));
}

#[cfg(unix)]
#[tokio::test]
async fn rejects_symlinked_index_file() {
    use std::os::unix::fs::symlink;
    let home = tempfile::tempdir().unwrap();
    let outside = tempfile::NamedTempFile::new().unwrap();
    fs::create_dir_all(home.path().join("state/engagements")).unwrap();
    symlink(
        outside.path(),
        home.path().join("state/engagements/index.sqlite"),
    )
    .unwrap();
    assert!(matches!(
        WorkStore::open(home.path()).await,
        Err(WorkStoreError::UnsafePath(_))
    ));
}

#[tokio::test]
async fn v0_migration_preserves_messages_and_quarantines_unverified_paths() {
    let home = tempfile::tempdir().unwrap();
    let parent = home.path().join("state/engagements");
    fs::create_dir_all(&parent).unwrap();
    let database = parent.join("index.sqlite");
    let options = SqliteConnectOptions::new()
        .filename(&database)
        .create_if_missing(true)
        .foreign_keys(true);
    let old = SqlitePool::connect_with(options).await.unwrap();
    sqlx::query("CREATE TABLE works (id TEXT PRIMARY KEY NOT NULL, create_request_id TEXT NOT NULL UNIQUE, title TEXT NOT NULL, state TEXT NOT NULL CHECK (state IN ('provisioning', 'interviewing')), created_at TEXT NOT NULL)")
        .execute(&old).await.unwrap();
    sqlx::query("CREATE TABLE messages (id TEXT PRIMARY KEY NOT NULL, work_id TEXT NOT NULL REFERENCES works(id), client_request_id TEXT NOT NULL, role TEXT NOT NULL CHECK (role = 'user'), content TEXT NOT NULL, created_at TEXT NOT NULL, UNIQUE(work_id, client_request_id))")
        .execute(&old).await.unwrap();
    let first: WorkId = "work-00000000-0000-0000-0000-000000000001".parse().unwrap();
    let second: WorkId = "work-00000000-0000-0000-0000-000000000002".parse().unwrap();
    for (id, request, state, message) in [
        (&first, "first-v0", "provisioning", "example.com"),
        (&second, "second-v0", "interviewing", "another.example"),
    ] {
        sqlx::query("INSERT INTO works VALUES (?, ?, 'Old work', ?, '2026-12-15T00:00:00Z')")
            .bind(id.as_str())
            .bind(request)
            .bind(state)
            .execute(&old)
            .await
            .unwrap();
        sqlx::query("INSERT INTO messages VALUES (?, ?, ?, 'user', ?, '2026-12-15T00:00:00Z')")
            .bind(request)
            .bind(id.as_str())
            .bind(request)
            .bind(message)
            .execute(&old)
            .await
            .unwrap();
    }
    old.close().await;
    let store = WorkStore::open(home.path()).await.unwrap();
    assert_eq!(
        store.get(&first).await.unwrap().unwrap().state,
        WorkState::Provisioning
    );
    assert_eq!(
        store.get(&second).await.unwrap().unwrap().state,
        WorkState::NeedsAttention
    );
    assert_eq!(
        store.first_message(&second).await.unwrap().unwrap().content,
        "another.example"
    );
    assert_eq!(
        store.intake_timeline(&second, 0, 1).await.unwrap().unwrap()[0].user_content,
        "another.example"
    );
    assert_eq!(
        store
            .create_from_first_message("first-v0", "example.com")
            .await
            .unwrap()
            .id,
        first
    );
    drop(store);
    let verified = SqlitePool::connect(&format!("sqlite:{}", database.display()))
        .await
        .unwrap();
    let version: i64 = sqlx::query_scalar("PRAGMA user_version")
        .fetch_one(&verified)
        .await
        .unwrap();
    assert_eq!(version, 10);
    assert!(
        sqlx::query("PRAGMA foreign_key_check")
            .fetch_optional(&verified)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn v1_upgrade_backfills_first_turn_without_changing_work_identity() {
    let home = tempfile::tempdir().unwrap();
    let parent = home.path().join("state/engagements");
    fs::create_dir_all(&parent).unwrap();
    let database = parent.join("index.sqlite");
    let old = SqlitePool::connect_with(
        SqliteConnectOptions::new()
            .filename(&database)
            .create_if_missing(true),
    )
    .await
    .unwrap();
    sqlx::query("CREATE TABLE works (id TEXT PRIMARY KEY NOT NULL, create_request_id TEXT NOT NULL UNIQUE, title TEXT NOT NULL, state TEXT NOT NULL CHECK (state IN ('provisioning', 'interviewing', 'needs_attention')), created_at TEXT NOT NULL, owner_nonce TEXT NOT NULL)")
        .execute(&old).await.unwrap();
    sqlx::query("CREATE TABLE messages (id TEXT PRIMARY KEY NOT NULL, work_id TEXT NOT NULL REFERENCES works(id), client_request_id TEXT NOT NULL, role TEXT NOT NULL CHECK (role = 'user'), content TEXT NOT NULL, created_at TEXT NOT NULL, UNIQUE(work_id, client_request_id))")
        .execute(&old).await.unwrap();
    let id: WorkId = "work-00000000-0000-0000-0000-000000000003".parse().unwrap();
    sqlx::query("INSERT INTO works VALUES (?, 'v1-request', 'Legacy title', 'interviewing', '2026-12-16T00:00:00Z', 'owner')")
        .bind(id.as_str()).execute(&old).await.unwrap();
    sqlx::query("INSERT INTO messages VALUES ('v1-message', ?, 'v1-request', 'user', 'old target', '2026-12-16T00:00:00Z')")
        .bind(id.as_str()).execute(&old).await.unwrap();
    sqlx::query("PRAGMA user_version = 1")
        .execute(&old)
        .await
        .unwrap();
    old.close().await;

    let upgraded = WorkStore::open(home.path()).await.unwrap();
    let work = upgraded.get(&id).await.unwrap().unwrap();
    assert_eq!(work.title, "Legacy title");
    assert_eq!(work.state, WorkState::Interviewing);
    let turns = upgraded.intake_timeline(&id, 0, 1).await.unwrap().unwrap();
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].id, "v1-message");
    assert_eq!(turns[0].user_content, "old target");
    drop(upgraded);
    let reopened = WorkStore::open(home.path()).await.unwrap();
    assert_eq!(
        reopened.intake_timeline(&id, 0, 1).await.unwrap(),
        Some(turns)
    );
}

#[tokio::test]
async fn v2_upgrade_opens_existing_work_with_an_empty_draft() {
    let home = tempfile::tempdir().unwrap();
    let store = WorkStore::open(home.path()).await.unwrap();
    let work = store
        .create_from_first_message("seed-v2", "Local test fixture")
        .await
        .unwrap();
    let turns = store.intake_timeline(&work.id, 0, 1).await.unwrap();
    drop(store);

    let database = home.path().join("state/engagements/index.sqlite");
    let mut previous =
        SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(database))
            .await
            .unwrap();
    remove_v6_tables(&mut previous).await;
    sqlx::query("DROP TABLE roe_publications")
        .execute(&mut previous)
        .await
        .unwrap();
    sqlx::query("DROP TABLE roe_approvals")
        .execute(&mut previous)
        .await
        .unwrap();
    sqlx::query("DROP TABLE roe_candidates")
        .execute(&mut previous)
        .await
        .unwrap();
    sqlx::query("DROP TABLE intake_conversations")
        .execute(&mut previous)
        .await
        .unwrap();
    sqlx::query("CREATE TABLE intake_turns_v2 (sequence INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT NOT NULL UNIQUE, work_id TEXT NOT NULL REFERENCES works(id), client_request_id TEXT NOT NULL, user_content TEXT NOT NULL, assistant_content TEXT, state TEXT NOT NULL CHECK (state IN ('pending', 'uncertain', 'completed')), thread_id TEXT, run_id TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL, UNIQUE(work_id, client_request_id))")
        .execute(&mut previous).await.unwrap();
    sqlx::query("INSERT INTO intake_turns_v2 SELECT sequence, id, work_id, client_request_id, user_content, assistant_content, state, thread_id, run_id, created_at, updated_at FROM intake_turns")
        .execute(&mut previous).await.unwrap();
    sqlx::query("DROP TABLE intake_turns")
        .execute(&mut previous)
        .await
        .unwrap();
    sqlx::query("ALTER TABLE intake_turns_v2 RENAME TO intake_turns")
        .execute(&mut previous)
        .await
        .unwrap();
    sqlx::query("CREATE INDEX intake_turns_work_idx ON intake_turns(work_id, sequence)")
        .execute(&mut previous)
        .await
        .unwrap();
    sqlx::query("DROP TABLE work_drafts")
        .execute(&mut previous)
        .await
        .unwrap();
    sqlx::query("PRAGMA user_version = 2")
        .execute(&mut previous)
        .await
        .unwrap();
    previous.close().await.unwrap();

    let upgraded = WorkStore::open(home.path()).await.unwrap();
    let empty = upgraded.draft(&work.id).await.unwrap().unwrap();
    assert!(empty.content.is_empty());
    assert_eq!(empty.request_id, None);
    assert_eq!(empty.revision, 0);
    assert_eq!(
        upgraded.intake_timeline(&work.id, 0, 1).await.unwrap(),
        turns
    );
    upgraded
        .save_draft(&work.id, "Unsent", Some("resume-v2"), empty.revision)
        .await
        .unwrap();
    let saved = upgraded.draft(&work.id).await.unwrap().unwrap();
    assert_eq!(saved.content, "Unsent");
    assert_eq!(saved.request_id.as_deref(), Some("resume-v2"));
    assert_eq!(saved.revision, 1);
}

#[tokio::test]
async fn concurrent_open_serializes_initial_schema_creation() {
    let home = tempfile::tempdir().unwrap();
    let (left, right) = tokio::join!(WorkStore::open(home.path()), WorkStore::open(home.path()));
    let left = left.unwrap();
    let right = right.unwrap();
    let work = left
        .create_from_first_message("one", "example.com")
        .await
        .unwrap();
    assert_eq!(right.get(&work.id).await.unwrap().unwrap(), work);
}

#[cfg(unix)]
#[tokio::test]
async fn rejects_symlinked_index_initialization_lock() {
    use std::os::unix::fs::symlink;

    let home = tempfile::tempdir().unwrap();
    let outside = tempfile::NamedTempFile::new().unwrap();
    let store = WorkStore::open(home.path()).await.unwrap();
    drop(store);
    let lock = home.path().join("state/engagements/.work-index-init.lock");
    std::fs::remove_file(&lock).unwrap();
    symlink(outside.path(), lock).unwrap();
    assert!(matches!(
        WorkStore::open(home.path()).await,
        Err(WorkStoreError::UnsafePath(_))
    ));
}

#[tokio::test]
async fn future_schema_is_rejected_without_rewriting_version() {
    let home = tempfile::tempdir().unwrap();
    let parent = home.path().join("state/engagements");
    fs::create_dir_all(&parent).unwrap();
    let database = parent.join("index.sqlite");
    let pool = SqlitePool::connect_with(
        SqliteConnectOptions::new()
            .filename(&database)
            .create_if_missing(true),
    )
    .await
    .unwrap();
    sqlx::query("PRAGMA user_version = 11")
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
    assert!(matches!(
        WorkStore::open(home.path()).await,
        Err(WorkStoreError::UnsupportedSchema(11))
    ));
    let verified = SqlitePool::connect(&format!("sqlite:{}", database.display()))
        .await
        .unwrap();
    let version: i64 = sqlx::query_scalar("PRAGMA user_version")
        .fetch_one(&verified)
        .await
        .unwrap();
    assert_eq!(version, 11);
}

#[tokio::test]
async fn v4_upgrade_preserves_work_draft_and_intake_and_adds_empty_roe_ledger() {
    let home = tempfile::tempdir().unwrap();
    let store = WorkStore::open(home.path()).await.unwrap();
    let work = store
        .create_from_first_message("v4-create", "Assess example.test")
        .await
        .unwrap();
    store.provision(&work.id).await.unwrap();
    store
        .save_draft(&work.id, "Exclude staging", Some("draft-v4"), 0)
        .await
        .unwrap();
    let claimed = store
        .claim_intake_turn(&work.id, "test-model")
        .await
        .unwrap()
        .unwrap();
    store
        .complete_intake_turn(&claimed, "Review the final scope")
        .await
        .unwrap();
    drop(store);

    let database = home.path().join("state/engagements/index.sqlite");
    let mut previous =
        SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&database))
            .await
            .unwrap();
    sqlx::query("PRAGMA foreign_keys = OFF")
        .execute(&mut previous)
        .await
        .unwrap();
    remove_v6_tables(&mut previous).await;
    sqlx::query("DROP TABLE roe_publications")
        .execute(&mut previous)
        .await
        .unwrap();
    sqlx::query("DROP TABLE roe_approvals")
        .execute(&mut previous)
        .await
        .unwrap();
    sqlx::query("DROP TABLE roe_candidates")
        .execute(&mut previous)
        .await
        .unwrap();
    sqlx::query(
        "CREATE TABLE works_v4_fixture (id TEXT PRIMARY KEY NOT NULL, \
         create_request_id TEXT NOT NULL UNIQUE, title TEXT NOT NULL, \
         state TEXT NOT NULL CHECK (state IN ('provisioning', 'interviewing', 'needs_attention')), \
         created_at TEXT NOT NULL, owner_nonce TEXT NOT NULL)",
    )
    .execute(&mut previous)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO works_v4_fixture \
         (id, create_request_id, title, state, created_at, owner_nonce) \
         SELECT id, create_request_id, title, state, created_at, owner_nonce FROM works",
    )
    .execute(&mut previous)
    .await
    .unwrap();
    sqlx::query("DROP TABLE works")
        .execute(&mut previous)
        .await
        .unwrap();
    sqlx::query("ALTER TABLE works_v4_fixture RENAME TO works")
        .execute(&mut previous)
        .await
        .unwrap();
    sqlx::query("PRAGMA user_version = 4")
        .execute(&mut previous)
        .await
        .unwrap();
    previous.close().await.unwrap();

    let upgraded = WorkStore::open(home.path()).await.unwrap();
    assert_eq!(
        upgraded.draft(&work.id).await.unwrap().unwrap().content,
        "Exclude staging"
    );
    let turns = upgraded
        .intake_timeline(&work.id, 0, 1)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(turns[0].id, claimed.id);
    assert_eq!(
        turns[0].assistant_content.as_deref(),
        Some("Review the final scope")
    );
    drop(upgraded);

    let pool = SqlitePool::connect(&format!("sqlite:{}", database.display()))
        .await
        .unwrap();
    let version: i64 = sqlx::query_scalar("PRAGMA user_version")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(version, 10);
    let rows: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM roe_candidates), \
         (SELECT COUNT(*) FROM roe_approvals), \
         (SELECT COUNT(*) FROM roe_publications)",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(rows, (0, 0, 0));
    let works_ddl: String =
        sqlx::query_scalar("SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'works'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(works_ddl.contains("'approval_pending'"));
    assert!(works_ddl.contains("'approved'"));
}

#[tokio::test]
async fn current_open_rejects_corrupt_intake_state_and_conversation_binding() {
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
    drop(store);

    let database = home.path().join("state/engagements/index.sqlite");
    let pool = SqlitePool::connect(&format!("sqlite:{}", database.display()))
        .await
        .unwrap();
    let mut connection = pool.acquire().await.unwrap();
    sqlx::query("PRAGMA ignore_check_constraints = ON")
        .execute(&mut *connection)
        .await
        .unwrap();
    sqlx::query("UPDATE intake_turns SET state = 'invalid' WHERE id = ?")
        .bind(&claimed.id)
        .execute(&mut *connection)
        .await
        .unwrap();
    drop(connection);
    pool.close().await;
    assert!(matches!(
        WorkStore::open(home.path()).await,
        Err(WorkStoreError::InvalidStoredState(_))
    ));

    let pool = SqlitePool::connect(&format!("sqlite:{}", database.display()))
        .await
        .unwrap();
    let mut connection = pool.acquire().await.unwrap();
    sqlx::query("UPDATE intake_turns SET state = 'running' WHERE id = ?")
        .bind(&claimed.id)
        .execute(&mut *connection)
        .await
        .unwrap();
    sqlx::query("PRAGMA ignore_check_constraints = ON")
        .execute(&mut *connection)
        .await
        .unwrap();
    sqlx::query("UPDATE intake_conversations SET graph_id = 'execution' WHERE work_id = ?")
        .bind(work.id.as_str())
        .execute(&mut *connection)
        .await
        .unwrap();
    drop(connection);
    pool.close().await;
    assert!(matches!(
        WorkStore::open(home.path()).await,
        Err(WorkStoreError::InvalidStoredState(_))
    ));
}

async fn seed_v3_store(home: &Path) -> Work {
    let store = WorkStore::open(home).await.unwrap();
    let work = store
        .create_from_first_message("first-v3", "Assess example.com")
        .await
        .unwrap();
    store
        .save_draft(&work.id, "Exclude staging", Some("next-v3"), 0)
        .await
        .unwrap();
    drop(store);
    let database = home.join("state/engagements/index.sqlite");
    let mut connection =
        SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(database))
            .await
            .unwrap();
    remove_v6_tables(&mut connection).await;
    sqlx::query("DROP TABLE roe_publications")
        .execute(&mut connection)
        .await
        .unwrap();
    sqlx::query("DROP TABLE roe_approvals")
        .execute(&mut connection)
        .await
        .unwrap();
    sqlx::query("DROP TABLE roe_candidates")
        .execute(&mut connection)
        .await
        .unwrap();
    sqlx::query("DROP TABLE intake_conversations")
        .execute(&mut connection)
        .await
        .unwrap();
    sqlx::query("CREATE TABLE intake_turns_v3 (sequence INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT NOT NULL UNIQUE, work_id TEXT NOT NULL REFERENCES works(id), client_request_id TEXT NOT NULL, user_content TEXT NOT NULL, assistant_content TEXT, state TEXT NOT NULL CHECK (state IN ('pending', 'uncertain', 'completed')), thread_id TEXT, run_id TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL, UNIQUE(work_id, client_request_id))")
        .execute(&mut connection).await.unwrap();
    sqlx::query("INSERT INTO intake_turns_v3 SELECT sequence, id, work_id, client_request_id, user_content, assistant_content, state, thread_id, run_id, created_at, updated_at FROM intake_turns")
        .execute(&mut connection).await.unwrap();
    sqlx::query("DROP TABLE intake_turns")
        .execute(&mut connection)
        .await
        .unwrap();
    sqlx::query("ALTER TABLE intake_turns_v3 RENAME TO intake_turns")
        .execute(&mut connection)
        .await
        .unwrap();
    sqlx::query("CREATE INDEX intake_turns_work_idx ON intake_turns(work_id, sequence)")
        .execute(&mut connection)
        .await
        .unwrap();
    sqlx::query("PRAGMA user_version = 3")
        .execute(&mut connection)
        .await
        .unwrap();
    connection.close().await.unwrap();
    work
}

#[tokio::test]
async fn v3_draft_upgrade_and_offline_restore_preserve_saved_work() {
    let home = tempfile::tempdir().unwrap();
    let work = seed_v3_store(home.path()).await;
    let restored_home = tempfile::tempdir().unwrap();
    let restored_parent = restored_home.path().join("state/engagements");
    fs::create_dir_all(&restored_parent).unwrap();
    let backup = restored_parent.join("index.sqlite");
    let mut source = SqliteConnection::connect_with(
        &SqliteConnectOptions::new()
            .filename(home.path().join("state/engagements/index.sqlite"))
            .read_only(true),
    )
    .await
    .unwrap();
    sqlx::query("VACUUM INTO ?")
        .bind(backup.to_str().unwrap())
        .execute(&mut source)
        .await
        .unwrap();
    source.close().await.unwrap();

    let upgraded = WorkStore::open(home.path()).await.unwrap();
    let draft = upgraded.draft(&work.id).await.unwrap().unwrap();
    assert_eq!(draft.content, "Exclude staging");
    assert_eq!(draft.request_id.as_deref(), Some("next-v3"));
    assert_eq!(draft.revision, 1);
    assert_eq!(
        upgraded
            .intake_timeline(&work.id, 0, 1)
            .await
            .unwrap()
            .unwrap()[0]
            .state,
        "pending"
    );
    upgraded.provision(&work.id).await.unwrap();
    let claimed = upgraded
        .claim_intake_turn(&work.id, "local-model")
        .await
        .unwrap()
        .unwrap();
    upgraded
        .complete_intake_turn(&claimed, "What is excluded?")
        .await
        .unwrap();
    assert_eq!(
        upgraded
            .intake_timeline(&work.id, 0, 1)
            .await
            .unwrap()
            .unwrap()[0]
            .assistant_content
            .as_deref(),
        Some("What is excluded?")
    );

    // Read the separate backup without the new binary rewriting its schema.
    let mut offline = SqliteConnection::connect_with(
        &SqliteConnectOptions::new()
            .filename(&backup)
            .read_only(true),
    )
    .await
    .unwrap();
    let version: i64 = sqlx::query_scalar("PRAGMA user_version")
        .fetch_one(&mut offline)
        .await
        .unwrap();
    assert_eq!(version, 3);
    let old_turn: (String, Option<String>) =
        sqlx::query_as("SELECT state, assistant_content FROM intake_turns WHERE work_id = ?")
            .bind(work.id.as_str())
            .fetch_one(&mut offline)
            .await
            .unwrap();
    assert_eq!(old_turn, ("pending".into(), None));
    offline.close().await.unwrap();

    let restored = WorkStore::open(restored_home.path()).await.unwrap();
    assert_eq!(
        restored.first_message(&work.id).await.unwrap(),
        upgraded.first_message(&work.id).await.unwrap()
    );
    assert_eq!(
        restored.draft(&work.id).await.unwrap().unwrap().content,
        draft.content
    );
    let turns = restored
        .intake_timeline(&work.id, 0, 1)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(turns[0].state, "pending");
    assert_eq!(turns[0].assistant_content, None);
}

#[tokio::test]
async fn v3_upgrade_rolls_back_when_legacy_turn_cannot_be_reopened() {
    for (state, reply) in [("completed", None), ("pending", Some("Unexpected reply"))] {
        let home = tempfile::tempdir().unwrap();
        let work = seed_v3_store(home.path()).await;
        let database = home.path().join("state/engagements/index.sqlite");
        let mut connection =
            SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&database))
                .await
                .unwrap();
        sqlx::query("UPDATE intake_turns SET state = ?, assistant_content = ? WHERE work_id = ?")
            .bind(state)
            .bind(reply)
            .bind(work.id.as_str())
            .execute(&mut connection)
            .await
            .unwrap();
        connection.close().await.unwrap();

        assert!(matches!(
            WorkStore::open(home.path()).await,
            Err(WorkStoreError::InvalidStoredState(_))
        ));
        let mut previous = SqliteConnection::connect_with(
            &SqliteConnectOptions::new()
                .filename(&database)
                .read_only(true),
        )
        .await
        .unwrap();
        let version: i64 = sqlx::query_scalar("PRAGMA user_version")
            .fetch_one(&mut previous)
            .await
            .unwrap();
        assert_eq!(version, 3);
        let new_tables: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_schema WHERE name = 'intake_conversations'",
        )
        .fetch_one(&mut previous)
        .await
        .unwrap();
        assert_eq!(new_tables, 0);
        let stored: (String, Option<String>, String) = sqlx::query_as(
            "SELECT t.state, t.assistant_content, d.content FROM intake_turns AS t \
             JOIN work_drafts AS d USING (work_id) WHERE t.work_id = ?",
        )
        .bind(work.id.as_str())
        .fetch_one(&mut previous)
        .await
        .unwrap();
        assert_eq!(
            stored,
            (
                state.into(),
                reply.map(str::to_owned),
                "Exclude staging".into()
            )
        );
    }
}
