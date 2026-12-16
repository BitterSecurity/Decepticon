use sqlx::{Connection, Row, SqliteConnection, sqlite::SqliteConnectOptions};
use uuid::Uuid;

use super::{Result, WorkState, WorkStoreError};

const SCHEMA_VERSION: i64 = 15;

pub(super) async fn migrate(options: &SqliteConnectOptions) -> Result<()> {
    let mut connection =
        SqliteConnection::connect_with(&options.clone().foreign_keys(false)).await?;
    let mut transaction = connection.begin_with("BEGIN IMMEDIATE").await?;
    let version: i64 = sqlx::query_scalar("PRAGMA user_version")
        .fetch_one(&mut *transaction)
        .await?;
    match version {
        0 => {
            migrate_v0(&mut transaction).await?;
            migrate_v2(&mut transaction).await?;
            migrate_v3(&mut transaction).await?;
            migrate_v4(&mut transaction).await?;
            migrate_v5(&mut transaction).await?;
            migrate_v6(&mut transaction).await?;
            migrate_v7(&mut transaction).await?;
            migrate_v8(&mut transaction).await?;
        }
        1 => {
            verify_v1(&mut transaction).await?;
            migrate_v2(&mut transaction).await?;
            migrate_v3(&mut transaction).await?;
            migrate_v4(&mut transaction).await?;
            migrate_v5(&mut transaction).await?;
            migrate_v6(&mut transaction).await?;
            migrate_v7(&mut transaction).await?;
            migrate_v8(&mut transaction).await?;
        }
        2 => {
            verify_v2(&mut transaction).await?;
            migrate_v3(&mut transaction).await?;
            migrate_v4(&mut transaction).await?;
            migrate_v5(&mut transaction).await?;
            migrate_v6(&mut transaction).await?;
            migrate_v7(&mut transaction).await?;
            migrate_v8(&mut transaction).await?;
        }
        3 => {
            verify_v3(&mut transaction).await?;
            migrate_v4(&mut transaction).await?;
            migrate_v5(&mut transaction).await?;
            migrate_v6(&mut transaction).await?;
            migrate_v7(&mut transaction).await?;
            migrate_v8(&mut transaction).await?;
        }
        4 => {
            verify_v4(&mut transaction).await?;
            migrate_v5(&mut transaction).await?;
            migrate_v6(&mut transaction).await?;
            migrate_v7(&mut transaction).await?;
            migrate_v8(&mut transaction).await?;
        }
        5 => {
            verify_v5(&mut transaction).await?;
            migrate_v6(&mut transaction).await?;
            migrate_v7(&mut transaction).await?;
            migrate_v8(&mut transaction).await?;
        }
        6 => {
            verify_v6(&mut transaction).await?;
            migrate_v7(&mut transaction).await?;
            migrate_v8(&mut transaction).await?;
        }
        7 => {
            verify_v7(&mut transaction).await?;
            migrate_v8(&mut transaction).await?;
        }
        8 => verify_v8(&mut transaction).await?,
        9 => verify_v9(&mut transaction).await?,
        10 => verify_v10(&mut transaction).await?,
        11 => verify_v11(&mut transaction).await?,
        12 => verify_v12(&mut transaction).await?,
        13 => verify_v13(&mut transaction).await?,
        14 => verify_v14(&mut transaction).await?,
        SCHEMA_VERSION => verify_v15(&mut transaction).await?,
        other => return Err(WorkStoreError::UnsupportedSchema(other)),
    }
    if version < 9 {
        migrate_v9(&mut transaction).await?;
    }
    if version < SCHEMA_VERSION {
        if version < 10 {
            migrate_v10(&mut transaction).await?;
        }
        if version < 11 {
            migrate_v11(&mut transaction).await?;
        }
        if version < 12 {
            migrate_v12(&mut transaction).await?;
        }
        if version < 13 {
            migrate_v13(&mut transaction).await?;
        }
        if version < 14 {
            migrate_v14(&mut transaction).await?;
        }
        migrate_v15(&mut transaction).await?;
    }
    let invalid = sqlx::query("PRAGMA foreign_key_check")
        .fetch_optional(&mut *transaction)
        .await?;
    if invalid.is_some() {
        return Err(WorkStoreError::InvalidStoredState(
            "work index has broken foreign keys".into(),
        ));
    }
    transaction.commit().await?;
    Ok(())
}

const RUN_ORDER_TRIGGER: &str = "CREATE TRIGGER work_run_intents_order_insert AFTER INSERT ON work_run_intents BEGIN INSERT INTO work_run_order(intent_id) VALUES (NEW.id); END";

async fn migrate_v15(transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    sqlx::query("CREATE TABLE work_browser_frames (event_sequence INTEGER PRIMARY KEY REFERENCES work_run_events(sequence), work_id TEXT NOT NULL REFERENCES works(id), intent_id TEXT NOT NULL REFERENCES work_run_intents(id), generation TEXT NOT NULL, instance_id TEXT NOT NULL, path TEXT NOT NULL, sha256 TEXT NOT NULL, content BLOB NOT NULL)")
        .execute(&mut **transaction).await?;
    sqlx::query("PRAGMA user_version = 15")
        .execute(&mut **transaction)
        .await?;
    Ok(())
}

async fn verify_v15(transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    verify_v14(transaction).await?;
    verify_columns(
        transaction,
        "work_browser_frames",
        &[
            "event_sequence",
            "work_id",
            "intent_id",
            "generation",
            "instance_id",
            "path",
            "sha256",
            "content",
        ],
    )
    .await
}

async fn migrate_v14(transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    sqlx::query("CREATE TABLE work_run_order (sequence INTEGER PRIMARY KEY AUTOINCREMENT, intent_id TEXT NOT NULL UNIQUE REFERENCES work_run_intents(id))")
        .execute(&mut **transaction).await?;
    sqlx::query(
        "INSERT INTO work_run_order(intent_id) SELECT id FROM work_run_intents ORDER BY rowid",
    )
    .execute(&mut **transaction)
    .await?;
    sqlx::query(RUN_ORDER_TRIGGER)
        .execute(&mut **transaction)
        .await?;
    sqlx::query("PRAGMA user_version = 14")
        .execute(&mut **transaction)
        .await?;
    Ok(())
}

async fn verify_v14(transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    verify_v13(transaction).await?;
    verify_columns(transaction, "work_run_order", &["sequence", "intent_id"]).await?;
    let trigger: Option<String> = sqlx::query_scalar("SELECT sql FROM sqlite_master WHERE type = 'trigger' AND name = 'work_run_intents_order_insert'")
        .fetch_optional(&mut **transaction).await?;
    if trigger.as_deref() != Some(RUN_ORDER_TRIGGER) {
        return Err(WorkStoreError::InvalidStoredState(
            "run order trigger changed".into(),
        ));
    }
    let missing: Option<i64> = sqlx::query_scalar("SELECT 1 FROM work_run_intents i LEFT JOIN work_run_order o ON o.intent_id = i.id WHERE o.intent_id IS NULL LIMIT 1")
        .fetch_optional(&mut **transaction).await?;
    if missing.is_some() {
        return Err(WorkStoreError::InvalidStoredState(
            "run order is incomplete".into(),
        ));
    }
    Ok(())
}

async fn migrate_v13(transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    for query in [
        "CREATE TABLE work_instrument_selection (work_id TEXT PRIMARY KEY REFERENCES works(id), revision INTEGER NOT NULL CHECK(revision > 0), browser_enabled INTEGER NOT NULL CHECK(browser_enabled IN (0,1)))",
        "CREATE TABLE work_instrument_requests (work_id TEXT NOT NULL REFERENCES works(id), request_id TEXT NOT NULL, expected_revision INTEGER NOT NULL, browser_enabled INTEGER NOT NULL CHECK(browser_enabled IN (0,1)), result_revision INTEGER NOT NULL, PRIMARY KEY(work_id, request_id))",
        "CREATE TABLE work_run_instruments (intent_id TEXT PRIMARY KEY REFERENCES work_run_intents(id), work_id TEXT NOT NULL REFERENCES works(id), selection_revision INTEGER NOT NULL, browser_enabled INTEGER NOT NULL CHECK(browser_enabled IN (0,1)))",
    ] {
        sqlx::query(query).execute(&mut **transaction).await?;
    }
    sqlx::query("PRAGMA user_version = 13")
        .execute(&mut **transaction)
        .await?;
    Ok(())
}

async fn verify_v13(transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    verify_v12(transaction).await?;
    for (name, columns) in [
        (
            "work_instrument_selection",
            &["work_id", "revision", "browser_enabled"][..],
        ),
        (
            "work_instrument_requests",
            &[
                "work_id",
                "request_id",
                "expected_revision",
                "browser_enabled",
                "result_revision",
            ][..],
        ),
        (
            "work_run_instruments",
            &[
                "intent_id",
                "work_id",
                "selection_revision",
                "browser_enabled",
            ][..],
        ),
    ] {
        verify_columns(transaction, name, columns).await?;
    }
    Ok(())
}

async fn migrate_v12(transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    sqlx::query("CREATE TABLE work_evidence (event_sequence INTEGER PRIMARY KEY REFERENCES work_run_events(sequence), work_id TEXT NOT NULL REFERENCES works(id), intent_id TEXT NOT NULL REFERENCES work_run_intents(id), generation TEXT NOT NULL, finding_id TEXT NOT NULL, revision INTEGER NOT NULL, finding_hash TEXT NOT NULL, path TEXT NOT NULL, sha256 TEXT NOT NULL, content BLOB NOT NULL)")
        .execute(&mut **transaction).await?;
    sqlx::query("PRAGMA user_version = 12")
        .execute(&mut **transaction)
        .await?;
    Ok(())
}

async fn verify_v12(transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    verify_v11(transaction).await?;
    verify_columns(
        transaction,
        "work_evidence",
        &[
            "event_sequence",
            "work_id",
            "intent_id",
            "generation",
            "finding_id",
            "revision",
            "finding_hash",
            "path",
            "sha256",
            "content",
        ],
    )
    .await
}

async fn migrate_v11(transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    sqlx::query("CREATE TABLE work_artifact_revisions (work_id TEXT NOT NULL REFERENCES works(id), document_uuid TEXT NOT NULL, revision INTEGER NOT NULL CHECK(revision > 0), intent_id TEXT NOT NULL REFERENCES work_run_intents(id), generation TEXT NOT NULL, content_hash TEXT NOT NULL, revision_hash TEXT NOT NULL, revision_json BLOB NOT NULL, created_at TEXT NOT NULL, PRIMARY KEY(work_id, document_uuid, revision))")
        .execute(&mut **transaction).await?;
    sqlx::query("PRAGMA user_version = 11")
        .execute(&mut **transaction)
        .await?;
    Ok(())
}

async fn verify_v11(transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    verify_v10(transaction).await?;
    verify_columns(
        transaction,
        "work_artifact_revisions",
        &[
            "work_id",
            "document_uuid",
            "revision",
            "intent_id",
            "generation",
            "content_hash",
            "revision_hash",
            "revision_json",
            "created_at",
        ],
    )
    .await?;
    Ok(())
}

async fn migrate_v10(transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    sqlx::query("CREATE TABLE work_run_invocations (intent_id TEXT PRIMARY KEY NOT NULL REFERENCES work_run_intents(id), generation TEXT NOT NULL, started_at TEXT NOT NULL)")
        .execute(&mut **transaction).await?;
    sqlx::query("PRAGMA user_version = 10")
        .execute(&mut **transaction)
        .await?;
    Ok(())
}

async fn verify_v10(transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    verify_v9(transaction).await?;
    verify_columns(
        transaction,
        "work_run_invocations",
        &["intent_id", "generation", "started_at"],
    )
    .await?;
    Ok(())
}

async fn migrate_v9(transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    sqlx::query("CREATE TABLE work_run_events (sequence INTEGER PRIMARY KEY AUTOINCREMENT, intent_id TEXT NOT NULL REFERENCES work_run_intents(id), generation TEXT NOT NULL, kind TEXT NOT NULL, payload TEXT NOT NULL, created_at TEXT NOT NULL)")
        .execute(&mut **transaction).await?;
    sqlx::query("CREATE INDEX work_run_events_cursor_idx ON work_run_events(intent_id, generation, sequence)")
        .execute(&mut **transaction).await?;
    sqlx::query("PRAGMA user_version = 9")
        .execute(&mut **transaction)
        .await?;
    Ok(())
}

async fn verify_v9(transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    verify_v8(transaction).await?;
    verify_columns(
        transaction,
        "work_run_events",
        &[
            "sequence",
            "intent_id",
            "generation",
            "kind",
            "payload",
            "created_at",
        ],
    )
    .await?;
    let index: Option<String> = sqlx::query_scalar("SELECT sql FROM sqlite_master WHERE type = 'index' AND name = 'work_run_events_cursor_idx'")
        .fetch_optional(&mut **transaction).await?;
    if index.as_deref()
        != Some(
            "CREATE INDEX work_run_events_cursor_idx ON work_run_events(intent_id, generation, sequence)",
        )
    {
        return Err(WorkStoreError::InvalidStoredState(
            "run event cursor index changed".into(),
        ));
    }
    Ok(())
}

async fn migrate_v8(transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    sqlx::query("ALTER TABLE work_run_intents ADD COLUMN run_generation TEXT")
        .execute(&mut **transaction)
        .await?;
    sqlx::query("ALTER TABLE work_run_intents ADD COLUMN claimed_at TEXT")
        .execute(&mut **transaction)
        .await?;
    sqlx::query("PRAGMA user_version = 8")
        .execute(&mut **transaction)
        .await?;
    Ok(())
}

async fn verify_v8(transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    verify_v6(transaction).await?;
    verify_columns(
        transaction,
        "work_run_intents",
        &[
            "id",
            "work_id",
            "client_request_id",
            "candidate_id",
            "roe_sha256",
            "policy_sha256",
            "context_turn_sequence",
            "created_at",
            "state",
            "run_generation",
            "claimed_at",
        ],
    )
    .await?;
    verify_run_intent_index(transaction).await
}

async fn migrate_v7(transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    sqlx::query("CREATE TABLE work_run_intents (id TEXT PRIMARY KEY NOT NULL, work_id TEXT NOT NULL REFERENCES works(id), client_request_id TEXT NOT NULL, candidate_id TEXT NOT NULL REFERENCES roe_candidates(id), roe_sha256 TEXT NOT NULL, policy_sha256 TEXT NOT NULL, context_turn_sequence INTEGER NOT NULL, created_at TEXT NOT NULL, state TEXT NOT NULL CHECK (state IN ('pending', 'claimed', 'needs_attention', 'ended')), UNIQUE(work_id, client_request_id))")
        .execute(&mut **transaction).await?;
    sqlx::query("CREATE UNIQUE INDEX work_run_intents_active_work_idx ON work_run_intents(work_id) WHERE state IN ('pending', 'claimed', 'needs_attention')")
        .execute(&mut **transaction).await?;
    sqlx::query("PRAGMA user_version = 7")
        .execute(&mut **transaction)
        .await?;
    Ok(())
}

async fn verify_v7(transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    verify_v6(transaction).await?;
    verify_columns(
        transaction,
        "work_run_intents",
        &[
            "id",
            "work_id",
            "client_request_id",
            "candidate_id",
            "roe_sha256",
            "policy_sha256",
            "context_turn_sequence",
            "created_at",
            "state",
        ],
    )
    .await?;
    verify_run_intent_index(transaction).await
}

async fn verify_run_intent_index(
    transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
) -> Result<()> {
    let index: Option<String> = sqlx::query_scalar("SELECT sql FROM sqlite_master WHERE type = 'index' AND name = 'work_run_intents_active_work_idx'")
        .fetch_optional(&mut **transaction).await?;
    if index.as_deref()
        != Some(
            "CREATE UNIQUE INDEX work_run_intents_active_work_idx ON work_run_intents(work_id) WHERE state IN ('pending', 'claimed', 'needs_attention')",
        )
    {
        return Err(WorkStoreError::InvalidStoredState(
            "run intent active index changed".into(),
        ));
    }
    Ok(())
}

async fn migrate_v6(transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    sqlx::query("ALTER TABLE roe_candidates ADD COLUMN context_turn_sequence INTEGER")
        .execute(&mut **transaction)
        .await?;
    sqlx::query("PRAGMA user_version = 6")
        .execute(&mut **transaction)
        .await?;
    Ok(())
}

async fn verify_v6(transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    verify_v3(transaction).await?;
    verify_columns(
        transaction,
        "roe_candidates",
        &[
            "id",
            "work_id",
            "version",
            "document",
            "sha256",
            "policy_sha256",
            "created_at",
            "source_turn_id",
            "source_workflow_revision",
            "context_turn_sequence",
        ],
    )
    .await?;
    verify_columns(
        transaction,
        "roe_approvals",
        &[
            "work_id",
            "candidate_id",
            "document",
            "sha256",
            "policy_sha256",
            "approved_at",
            "operator_id",
            "publication_state",
        ],
    )
    .await
}

async fn migrate_v5(transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    sqlx::query("ALTER TABLE roe_candidates ADD COLUMN source_turn_id TEXT")
        .execute(&mut **transaction)
        .await?;
    sqlx::query("ALTER TABLE roe_candidates ADD COLUMN source_workflow_revision TEXT")
        .execute(&mut **transaction)
        .await?;
    sqlx::query("PRAGMA user_version = 5")
        .execute(&mut **transaction)
        .await?;
    Ok(())
}

async fn verify_v5(transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    verify_v3(transaction).await?;
    verify_columns(
        transaction,
        "roe_candidates",
        &[
            "id",
            "work_id",
            "version",
            "document",
            "sha256",
            "policy_sha256",
            "created_at",
            "source_turn_id",
            "source_workflow_revision",
        ],
    )
    .await?;
    verify_columns(
        transaction,
        "roe_approvals",
        &[
            "work_id",
            "candidate_id",
            "document",
            "sha256",
            "policy_sha256",
            "approved_at",
            "operator_id",
            "publication_state",
        ],
    )
    .await
}

async fn migrate_v4(transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    sqlx::query("CREATE TABLE roe_candidates (id TEXT PRIMARY KEY NOT NULL, work_id TEXT NOT NULL REFERENCES works(id), version INTEGER NOT NULL, document BLOB NOT NULL, sha256 TEXT NOT NULL, policy_sha256 TEXT NOT NULL, created_at TEXT NOT NULL, UNIQUE(work_id, version))")
        .execute(&mut **transaction).await?;
    sqlx::query("CREATE TABLE roe_approvals (work_id TEXT PRIMARY KEY NOT NULL REFERENCES works(id), candidate_id TEXT NOT NULL REFERENCES roe_candidates(id), document BLOB NOT NULL, sha256 TEXT NOT NULL, policy_sha256 TEXT NOT NULL, approved_at TEXT NOT NULL, operator_id TEXT NOT NULL, publication_state TEXT NOT NULL CHECK(publication_state IN ('pending', 'approved', 'needs_attention')))")
        .execute(&mut **transaction).await?;
    sqlx::query("PRAGMA user_version = 4")
        .execute(&mut **transaction)
        .await?;
    Ok(())
}

async fn verify_v4(transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    verify_v3(transaction).await?;
    verify_columns(
        transaction,
        "roe_candidates",
        &[
            "id",
            "work_id",
            "version",
            "document",
            "sha256",
            "policy_sha256",
            "created_at",
        ],
    )
    .await?;
    verify_columns(
        transaction,
        "roe_approvals",
        &[
            "work_id",
            "candidate_id",
            "document",
            "sha256",
            "policy_sha256",
            "approved_at",
            "operator_id",
            "publication_state",
        ],
    )
    .await
}

async fn migrate_v3(transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    sqlx::query(
        "CREATE TABLE intake_turns_v3 (\
         sequence INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT NOT NULL UNIQUE, \
         work_id TEXT NOT NULL REFERENCES works(id), client_request_id TEXT NOT NULL, \
         user_content TEXT NOT NULL, assistant_content TEXT, \
         state TEXT NOT NULL CHECK (state IN ('pending', 'running', 'uncertain', 'blocked', 'completed')), \
         model_route TEXT, thread_id TEXT, run_id TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL, \
         UNIQUE(work_id, client_request_id))",
    ).execute(&mut **transaction).await?;
    sqlx::query(
        "INSERT INTO intake_turns_v3 SELECT sequence, id, work_id, client_request_id, \
         user_content, assistant_content, state, NULL, thread_id, run_id, created_at, updated_at FROM intake_turns",
    ).execute(&mut **transaction).await?;
    sqlx::query("DROP TABLE intake_turns")
        .execute(&mut **transaction)
        .await?;
    sqlx::query("ALTER TABLE intake_turns_v3 RENAME TO intake_turns")
        .execute(&mut **transaction)
        .await?;
    sqlx::query("CREATE INDEX intake_turns_work_idx ON intake_turns(work_id, sequence)")
        .execute(&mut **transaction)
        .await?;
    sqlx::query(
        "CREATE TABLE intake_conversations (\
         work_id TEXT PRIMARY KEY NOT NULL REFERENCES works(id), \
         conversation_id TEXT NOT NULL UNIQUE, \
         graph_id TEXT NOT NULL CHECK (graph_id = 'decepticon_intake'), \
         workflow_revision TEXT NOT NULL, initial_model_route TEXT NOT NULL, created_at TEXT NOT NULL)",
    )
    .execute(&mut **transaction)
    .await?;
    sqlx::query("PRAGMA user_version = 3")
        .execute(&mut **transaction)
        .await?;
    Ok(())
}

async fn verify_v3(transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    verify_columns(
        transaction,
        "works",
        &[
            "id",
            "create_request_id",
            "title",
            "state",
            "created_at",
            "owner_nonce",
        ],
    )
    .await?;
    verify_columns(
        transaction,
        "messages",
        &[
            "id",
            "work_id",
            "client_request_id",
            "role",
            "content",
            "created_at",
        ],
    )
    .await?;
    verify_columns(
        transaction,
        "intake_turns",
        &[
            "sequence",
            "id",
            "work_id",
            "client_request_id",
            "user_content",
            "assistant_content",
            "state",
            "model_route",
            "thread_id",
            "run_id",
            "created_at",
            "updated_at",
        ],
    )
    .await?;
    verify_columns(
        transaction,
        "intake_conversations",
        &[
            "work_id",
            "conversation_id",
            "graph_id",
            "workflow_revision",
            "initial_model_route",
            "created_at",
        ],
    )
    .await
}

async fn migrate_v2(transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    sqlx::query(
        "CREATE TABLE intake_turns (\
         sequence INTEGER PRIMARY KEY AUTOINCREMENT, \
         id TEXT NOT NULL UNIQUE, \
         work_id TEXT NOT NULL REFERENCES works(id), \
         client_request_id TEXT NOT NULL, \
         user_content TEXT NOT NULL, \
         assistant_content TEXT, \
         state TEXT NOT NULL CHECK (state IN ('pending', 'uncertain', 'completed')), \
         thread_id TEXT, run_id TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL, \
         UNIQUE(work_id, client_request_id))",
    )
    .execute(&mut **transaction)
    .await?;
    sqlx::query(
        "INSERT INTO intake_turns (id, work_id, client_request_id, user_content, state, created_at, updated_at) \
         SELECT m.id, m.work_id, m.client_request_id, m.content, 'pending', m.created_at, m.created_at \
         FROM messages m JOIN works w ON w.id = m.work_id \
         WHERE m.role = 'user' AND m.client_request_id = w.create_request_id \
         ORDER BY m.created_at, m.id",
    )
    .execute(&mut **transaction)
    .await?;
    sqlx::query("CREATE INDEX intake_turns_work_idx ON intake_turns(work_id, sequence)")
        .execute(&mut **transaction)
        .await?;
    sqlx::query("PRAGMA user_version = 2")
        .execute(&mut **transaction)
        .await?;
    Ok(())
}

async fn verify_v2(transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    verify_v1(transaction).await?;
    verify_columns(
        transaction,
        "intake_turns",
        &[
            "sequence",
            "id",
            "work_id",
            "client_request_id",
            "user_content",
            "assistant_content",
            "state",
            "thread_id",
            "run_id",
            "created_at",
            "updated_at",
        ],
    )
    .await
}

async fn migrate_v0(transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    let works_exists = table_exists(transaction, "works").await?;
    let messages_exists = table_exists(transaction, "messages").await?;
    if works_exists != messages_exists {
        return Err(WorkStoreError::InvalidStoredState(
            "incomplete work index schema".into(),
        ));
    }

    if works_exists {
        verify_columns(
            transaction,
            "works",
            &["id", "create_request_id", "title", "state", "created_at"],
        )
        .await?;
        verify_columns(
            transaction,
            "messages",
            &[
                "id",
                "work_id",
                "client_request_id",
                "role",
                "content",
                "created_at",
            ],
        )
        .await?;
        create_works_table(transaction, "works_v1").await?;
        let rows = sqlx::query(
            "SELECT id, create_request_id, title, state, created_at FROM works ORDER BY id",
        )
        .fetch_all(&mut **transaction)
        .await?;
        for row in rows {
            let state: String = row.try_get("state")?;
            let state = match state.as_str() {
                "provisioning" => WorkState::Provisioning,
                "interviewing" => WorkState::NeedsAttention,
                _ => return Err(WorkStoreError::InvalidStoredState(state)),
            };
            sqlx::query(
                "INSERT INTO works_v1 (id, create_request_id, title, state, created_at, owner_nonce) \
                 VALUES (?, ?, ?, ?, ?, ?)",
            )
            .bind(row.try_get::<String, _>("id")?)
            .bind(row.try_get::<String, _>("create_request_id")?)
            .bind(row.try_get::<String, _>("title")?)
            .bind(state.as_str())
            .bind(row.try_get::<String, _>("created_at")?)
            .bind(Uuid::new_v4().to_string())
            .execute(&mut **transaction)
            .await?;
        }
        sqlx::query("DROP TABLE works")
            .execute(&mut **transaction)
            .await?;
        sqlx::query("ALTER TABLE works_v1 RENAME TO works")
            .execute(&mut **transaction)
            .await?;
    } else {
        create_works_table(transaction, "works").await?;
        sqlx::query(
            "CREATE TABLE messages (\
             id TEXT PRIMARY KEY NOT NULL, \
             work_id TEXT NOT NULL REFERENCES works(id), \
             client_request_id TEXT NOT NULL, \
             role TEXT NOT NULL CHECK (role = 'user'), \
             content TEXT NOT NULL, \
             created_at TEXT NOT NULL, \
             UNIQUE(work_id, client_request_id))",
        )
        .execute(&mut **transaction)
        .await?;
    }
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS messages_work_idx ON messages(work_id, created_at, id)",
    )
    .execute(&mut **transaction)
    .await?;
    sqlx::query("PRAGMA user_version = 1")
        .execute(&mut **transaction)
        .await?;
    Ok(())
}

async fn create_works_table(
    transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    name: &str,
) -> Result<()> {
    let statement = match name {
        "works" => {
            "CREATE TABLE works (id TEXT PRIMARY KEY NOT NULL, \
             create_request_id TEXT NOT NULL UNIQUE, title TEXT NOT NULL, \
             state TEXT NOT NULL CHECK (state IN ('provisioning', 'interviewing', 'needs_attention')), \
             created_at TEXT NOT NULL, owner_nonce TEXT NOT NULL)"
        }
        "works_v1" => {
            "CREATE TABLE works_v1 (id TEXT PRIMARY KEY NOT NULL, \
             create_request_id TEXT NOT NULL UNIQUE, title TEXT NOT NULL, \
             state TEXT NOT NULL CHECK (state IN ('provisioning', 'interviewing', 'needs_attention')), \
             created_at TEXT NOT NULL, owner_nonce TEXT NOT NULL)"
        }
        _ => {
            return Err(WorkStoreError::InvalidStoredState(
                "unknown work table".into(),
            ));
        }
    };
    sqlx::query(statement).execute(&mut **transaction).await?;
    Ok(())
}

async fn table_exists(
    transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    name: &str,
) -> Result<bool> {
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?")
            .bind(name)
            .fetch_one(&mut **transaction)
            .await?;
    Ok(count == 1)
}

async fn verify_columns(
    transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    table: &str,
    expected: &[&str],
) -> Result<()> {
    let statement = match table {
        "works" => "PRAGMA table_info(works)",
        "messages" => "PRAGMA table_info(messages)",
        "intake_turns" => "PRAGMA table_info(intake_turns)",
        "intake_conversations" => "PRAGMA table_info(intake_conversations)",
        "roe_candidates" => "PRAGMA table_info(roe_candidates)",
        "roe_approvals" => "PRAGMA table_info(roe_approvals)",
        "work_run_intents" => "PRAGMA table_info(work_run_intents)",
        "work_run_order" => "PRAGMA table_info(work_run_order)",
        "work_run_events" => "PRAGMA table_info(work_run_events)",
        "work_run_invocations" => "PRAGMA table_info(work_run_invocations)",
        "work_browser_frames" => "PRAGMA table_info(work_browser_frames)",
        "work_evidence" => "PRAGMA table_info(work_evidence)",
        "work_instrument_selection" => "PRAGMA table_info(work_instrument_selection)",
        "work_instrument_requests" => "PRAGMA table_info(work_instrument_requests)",
        "work_run_instruments" => "PRAGMA table_info(work_run_instruments)",
        "work_artifact_revisions" => "PRAGMA table_info(work_artifact_revisions)",
        _ => {
            return Err(WorkStoreError::InvalidStoredState(
                "unknown schema table".into(),
            ));
        }
    };
    let rows = sqlx::query(statement).fetch_all(&mut **transaction).await?;
    let names = rows
        .iter()
        .map(|row| row.try_get::<String, _>("name"))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if names.iter().map(String::as_str).collect::<Vec<_>>() != expected {
        return Err(WorkStoreError::InvalidStoredState(format!(
            "unexpected {table} columns"
        )));
    }
    Ok(())
}

async fn verify_v1(transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    verify_columns(
        transaction,
        "works",
        &[
            "id",
            "create_request_id",
            "title",
            "state",
            "created_at",
            "owner_nonce",
        ],
    )
    .await?;
    verify_columns(
        transaction,
        "messages",
        &[
            "id",
            "work_id",
            "client_request_id",
            "role",
            "content",
            "created_at",
        ],
    )
    .await
}
