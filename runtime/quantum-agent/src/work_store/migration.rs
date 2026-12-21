use sqlx::{Connection, Row, SqliteConnection, sqlite::SqliteConnectOptions};
use uuid::Uuid;

use super::{Result, WorkState, WorkStoreError};

const SCHEMA_VERSION: i64 = 6;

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
        }
        1 => {
            verify_v1(&mut transaction).await?;
            migrate_v2(&mut transaction).await?;
            migrate_v3(&mut transaction).await?;
            migrate_v4(&mut transaction).await?;
            migrate_v5(&mut transaction).await?;
            migrate_v6(&mut transaction).await?;
        }
        2 => {
            verify_v2(&mut transaction).await?;
            migrate_v3(&mut transaction).await?;
            migrate_v4(&mut transaction).await?;
            migrate_v5(&mut transaction).await?;
            migrate_v6(&mut transaction).await?;
        }
        3 => {
            verify_drafts_v3(&mut transaction).await?;
            migrate_v4(&mut transaction).await?;
            migrate_v5(&mut transaction).await?;
            migrate_v6(&mut transaction).await?;
        }
        4 => {
            verify_v4(&mut transaction).await?;
            migrate_v5(&mut transaction).await?;
            migrate_v6(&mut transaction).await?;
        }
        5 => {
            verify_v5(&mut transaction).await?;
            migrate_v6(&mut transaction).await?;
        }
        SCHEMA_VERSION => {}
        other => return Err(WorkStoreError::UnsupportedSchema(other)),
    }
    verify_v6(&mut transaction).await?;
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

async fn migrate_v6(transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    sqlx::query(
        "CREATE TABLE execution_intents (\
         id TEXT PRIMARY KEY NOT NULL, \
         work_id TEXT NOT NULL UNIQUE REFERENCES works(id) ON DELETE CASCADE, \
         client_request_id TEXT NOT NULL, owner_nonce TEXT NOT NULL, \
         candidate_id TEXT NOT NULL, candidate_version INTEGER NOT NULL CHECK (candidate_version > 0), \
         turn_id TEXT NOT NULL, turn_sequence INTEGER NOT NULL CHECK (turn_sequence > 0), \
         operator_action_id TEXT NOT NULL, \
         roe_sha256 TEXT NOT NULL CHECK (length(roe_sha256) = 64 AND roe_sha256 NOT GLOB '*[^0-9a-f]*'), \
         policy_sha256 TEXT NOT NULL CHECK (length(policy_sha256) = 64 AND policy_sha256 NOT GLOB '*[^0-9a-f]*'), \
         sandbox_image TEXT NOT NULL CHECK (instr(sandbox_image, '@sha256:') > 1 \
             AND length(substr(sandbox_image, instr(sandbox_image, '@sha256:') + 8)) = 64 \
             AND substr(sandbox_image, instr(sandbox_image, '@sha256:') + 8) NOT GLOB '*[^0-9a-f]*'), \
         created_at TEXT NOT NULL, \
         UNIQUE(id, work_id), UNIQUE(work_id, client_request_id), \
         FOREIGN KEY(candidate_id, work_id) REFERENCES roe_candidates(id, work_id))",
    )
    .execute(&mut **transaction)
    .await?;
    sqlx::query(
        "CREATE TABLE sandbox_reconciliations (\
         work_id TEXT PRIMARY KEY NOT NULL, intent_id TEXT NOT NULL UNIQUE, \
         state TEXT NOT NULL CHECK (state IN ('pending', 'reconciling', 'admitted', 'needs_attention')), \
         attempt_token TEXT NOT NULL UNIQUE, \
         reason_code TEXT CHECK (reason_code IS NULL OR (length(reason_code) BETWEEN 1 AND 64 \
             AND reason_code NOT GLOB '*[^a-z0-9_]*')), \
         created_at TEXT NOT NULL, updated_at TEXT NOT NULL, \
         FOREIGN KEY(intent_id, work_id) REFERENCES execution_intents(id, work_id) ON DELETE CASCADE)",
    )
    .execute(&mut **transaction)
    .await?;
    sqlx::query(
        "CREATE TRIGGER execution_intents_no_update BEFORE UPDATE ON execution_intents \
         BEGIN SELECT RAISE(ABORT, 'execution intents are immutable'); END",
    )
    .execute(&mut **transaction)
    .await?;
    sqlx::query(
        "CREATE TRIGGER execution_intents_no_delete BEFORE DELETE ON execution_intents \
         WHEN EXISTS (SELECT 1 FROM works WHERE id = OLD.work_id) \
         BEGIN SELECT RAISE(ABORT, 'execution intents are immutable'); END",
    )
    .execute(&mut **transaction)
    .await?;
    sqlx::query("PRAGMA user_version = 6")
        .execute(&mut **transaction)
        .await?;
    Ok(())
}

async fn verify_v6(transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    verify_v5(transaction).await?;
    verify_columns(
        transaction,
        "execution_intents",
        &[
            "id",
            "work_id",
            "client_request_id",
            "owner_nonce",
            "candidate_id",
            "candidate_version",
            "turn_id",
            "turn_sequence",
            "operator_action_id",
            "roe_sha256",
            "policy_sha256",
            "sandbox_image",
            "created_at",
        ],
    )
    .await?;
    verify_columns(
        transaction,
        "sandbox_reconciliations",
        &[
            "work_id",
            "intent_id",
            "state",
            "attempt_token",
            "reason_code",
            "created_at",
            "updated_at",
        ],
    )
    .await?;
    let invalid_intents: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM execution_intents i \
         JOIN works w ON w.id = i.work_id \
         LEFT JOIN roe_approvals a ON a.work_id = i.work_id \
         LEFT JOIN roe_candidates c ON c.id = i.candidate_id AND c.work_id = i.work_id \
         WHERE a.work_id IS NULL OR c.id IS NULL OR i.owner_nonce != w.owner_nonce \
         OR i.candidate_id != a.candidate_id OR i.candidate_version != a.candidate_version \
         OR i.turn_id != a.turn_id OR i.turn_sequence != a.turn_sequence \
         OR i.operator_action_id != a.operator_action_id \
         OR i.roe_sha256 != a.document_sha256 OR i.policy_sha256 != a.policy_sha256 \
         OR length(i.roe_sha256) != 64 OR i.roe_sha256 GLOB '*[^0-9a-f]*' \
         OR length(i.policy_sha256) != 64 OR i.policy_sha256 GLOB '*[^0-9a-f]*' \
         OR instr(i.sandbox_image, '@sha256:') <= 1 \
         OR length(substr(i.sandbox_image, instr(i.sandbox_image, '@sha256:') + 8)) != 64 \
         OR substr(i.sandbox_image, instr(i.sandbox_image, '@sha256:') + 8) GLOB '*[^0-9a-f]*'",
    )
    .fetch_one(&mut **transaction)
    .await?;
    let invalid_reconciliations: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM execution_intents i \
         LEFT JOIN sandbox_reconciliations r ON r.intent_id = i.id AND r.work_id = i.work_id \
         WHERE r.intent_id IS NULL \
         OR r.state NOT IN ('pending', 'reconciling', 'admitted', 'needs_attention') \
         OR r.attempt_token = '' \
         OR (r.reason_code IS NOT NULL AND (length(r.reason_code) NOT BETWEEN 1 AND 64 \
             OR r.reason_code GLOB '*[^a-z0-9_]*'))",
    )
    .fetch_one(&mut **transaction)
    .await?;
    if invalid_intents != 0 || invalid_reconciliations != 0 {
        return Err(WorkStoreError::InvalidStoredState(
            "invalid execution intent or reconciliation state".into(),
        ));
    }
    let immutable_triggers: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger' \
         AND name IN ('execution_intents_no_update', 'execution_intents_no_delete')",
    )
    .fetch_one(&mut **transaction)
    .await?;
    if immutable_triggers != 2 {
        return Err(WorkStoreError::InvalidStoredState(
            "execution intent immutable ledger triggers are missing".into(),
        ));
    }
    Ok(())
}

async fn migrate_v5(transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    create_works_table(transaction, "works_v5").await?;
    sqlx::query(
        "INSERT INTO works_v5 (id, create_request_id, title, state, created_at, owner_nonce) \
         SELECT id, create_request_id, title, state, created_at, owner_nonce FROM works",
    )
    .execute(&mut **transaction)
    .await?;
    sqlx::query("DROP TABLE works")
        .execute(&mut **transaction)
        .await?;
    sqlx::query("ALTER TABLE works_v5 RENAME TO works")
        .execute(&mut **transaction)
        .await?;
    sqlx::query(
        "CREATE TABLE roe_candidates (\
         id TEXT PRIMARY KEY NOT NULL, work_id TEXT NOT NULL REFERENCES works(id) ON DELETE CASCADE, \
         version INTEGER NOT NULL CHECK (version > 0), turn_id TEXT NOT NULL, \
         turn_sequence INTEGER NOT NULL CHECK (turn_sequence > 0), document BLOB NOT NULL, \
         document_sha256 TEXT NOT NULL, policy_sha256 TEXT NOT NULL, created_at TEXT NOT NULL, \
         UNIQUE(work_id, version), UNIQUE(id, work_id))",
    )
    .execute(&mut **transaction)
    .await?;
    sqlx::query(
        "CREATE TABLE roe_approvals (\
         work_id TEXT PRIMARY KEY NOT NULL REFERENCES works(id) ON DELETE CASCADE, \
         candidate_id TEXT NOT NULL, candidate_version INTEGER NOT NULL CHECK (candidate_version > 0), \
         turn_id TEXT NOT NULL, turn_sequence INTEGER NOT NULL CHECK (turn_sequence > 0), \
         document BLOB NOT NULL, document_sha256 TEXT NOT NULL, policy_sha256 TEXT NOT NULL, \
         approved_at TEXT NOT NULL, operator_id TEXT NOT NULL, operator_action_id TEXT NOT NULL UNIQUE, \
         FOREIGN KEY(candidate_id, work_id) REFERENCES roe_candidates(id, work_id))",
    )
    .execute(&mut **transaction)
    .await?;
    sqlx::query(
        "CREATE TABLE roe_publications (\
         work_id TEXT PRIMARY KEY NOT NULL REFERENCES roe_approvals(work_id) ON DELETE CASCADE, \
         state TEXT NOT NULL CHECK (state IN ('pending', 'approved', 'needs_attention')), \
         updated_at TEXT NOT NULL)",
    )
    .execute(&mut **transaction)
    .await?;
    sqlx::query(
        "CREATE TRIGGER roe_candidates_no_update BEFORE UPDATE ON roe_candidates \
         BEGIN SELECT RAISE(ABORT, 'RoE candidates are immutable'); END",
    )
    .execute(&mut **transaction)
    .await?;
    sqlx::query(
        "CREATE TRIGGER roe_approvals_no_update BEFORE UPDATE ON roe_approvals \
         BEGIN SELECT RAISE(ABORT, 'RoE approvals are immutable'); END",
    )
    .execute(&mut **transaction)
    .await?;
    sqlx::query(
        "CREATE TRIGGER roe_candidates_no_delete BEFORE DELETE ON roe_candidates \
         WHEN EXISTS (SELECT 1 FROM works WHERE id = OLD.work_id) \
         BEGIN SELECT RAISE(ABORT, 'RoE candidates are append-only'); END",
    )
    .execute(&mut **transaction)
    .await?;
    sqlx::query(
        "CREATE TRIGGER roe_approvals_no_delete BEFORE DELETE ON roe_approvals \
         WHEN EXISTS (SELECT 1 FROM works WHERE id = OLD.work_id) \
         BEGIN SELECT RAISE(ABORT, 'RoE approvals are immutable'); END",
    )
    .execute(&mut **transaction)
    .await?;
    sqlx::query("PRAGMA user_version = 5")
        .execute(&mut **transaction)
        .await?;
    Ok(())
}

async fn verify_v5(transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    verify_v4(transaction).await?;
    verify_columns(
        transaction,
        "roe_candidates",
        &[
            "id",
            "work_id",
            "version",
            "turn_id",
            "turn_sequence",
            "document",
            "document_sha256",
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
            "candidate_version",
            "turn_id",
            "turn_sequence",
            "document",
            "document_sha256",
            "policy_sha256",
            "approved_at",
            "operator_id",
            "operator_action_id",
        ],
    )
    .await?;
    verify_columns(
        transaction,
        "roe_publications",
        &["work_id", "state", "updated_at"],
    )
    .await?;
    let invalid: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM roe_approvals a JOIN roe_candidates c \
         ON c.id = a.candidate_id AND c.work_id = a.work_id \
         WHERE a.candidate_version != c.version OR a.turn_id != c.turn_id \
         OR a.turn_sequence != c.turn_sequence OR a.document != c.document \
         OR a.document_sha256 != c.document_sha256 OR a.policy_sha256 != c.policy_sha256",
    )
    .fetch_one(&mut **transaction)
    .await?;
    if invalid != 0 {
        return Err(WorkStoreError::InvalidStoredState(
            "RoE approval evidence differs from its candidate".into(),
        ));
    }
    let missing_publication: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM roe_approvals a LEFT JOIN roe_publications p USING (work_id) \
         WHERE p.work_id IS NULL",
    )
    .fetch_one(&mut **transaction)
    .await?;
    if missing_publication != 0 {
        return Err(WorkStoreError::InvalidStoredState(
            "RoE approval is missing publication state".into(),
        ));
    }
    let immutable_triggers: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger' \
         AND name IN ('roe_candidates_no_update', 'roe_approvals_no_update', \
                      'roe_candidates_no_delete', 'roe_approvals_no_delete')",
    )
    .fetch_one(&mut **transaction)
    .await?;
    if immutable_triggers != 4 {
        return Err(WorkStoreError::InvalidStoredState(
            "RoE immutable ledger triggers are missing".into(),
        ));
    }
    Ok(())
}

async fn migrate_v3(transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    sqlx::query(
        "CREATE TABLE work_drafts (\
         work_id TEXT PRIMARY KEY NOT NULL REFERENCES works(id) ON DELETE CASCADE, \
         content TEXT NOT NULL, request_id TEXT, \
         revision INTEGER NOT NULL CHECK (revision > 0))",
    )
    .execute(&mut **transaction)
    .await?;
    sqlx::query("PRAGMA user_version = 3")
        .execute(&mut **transaction)
        .await?;
    Ok(())
}

async fn verify_drafts_v3(transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    verify_v2(transaction).await?;
    verify_columns(
        transaction,
        "work_drafts",
        &["work_id", "content", "request_id", "revision"],
    )
    .await
}

async fn migrate_v4(transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    sqlx::query(
        "CREATE TABLE intake_turns_v4 (\
         sequence INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT NOT NULL UNIQUE, \
         work_id TEXT NOT NULL REFERENCES works(id), client_request_id TEXT NOT NULL, \
         user_content TEXT NOT NULL, assistant_content TEXT, \
         state TEXT NOT NULL CHECK (state IN ('pending', 'running', 'uncertain', 'blocked', 'completed')), \
         model_route TEXT, thread_id TEXT, run_id TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL, \
         UNIQUE(work_id, client_request_id))",
    )
    .execute(&mut **transaction)
    .await?;
    sqlx::query(
        "INSERT INTO intake_turns_v4 SELECT sequence, id, work_id, client_request_id, \
         user_content, assistant_content, state, NULL, thread_id, run_id, created_at, updated_at FROM intake_turns",
    )
    .execute(&mut **transaction)
    .await?;
    sqlx::query("DROP TABLE intake_turns")
        .execute(&mut **transaction)
        .await?;
    sqlx::query("ALTER TABLE intake_turns_v4 RENAME TO intake_turns")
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
    sqlx::query("PRAGMA user_version = 4")
        .execute(&mut **transaction)
        .await?;
    Ok(())
}

async fn verify_v4(transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    verify_v1(transaction).await?;
    verify_columns(
        transaction,
        "work_drafts",
        &["work_id", "content", "request_id", "revision"],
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
    .await?;
    let invalid_turns: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM intake_turns WHERE state NOT IN \
         ('pending', 'running', 'uncertain', 'blocked', 'completed') \
         OR (state = 'completed' AND assistant_content IS NULL) \
         OR (state != 'completed' AND assistant_content IS NOT NULL)",
    )
    .fetch_one(&mut **transaction)
    .await?;
    let invalid_conversations: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM intake_conversations WHERE graph_id != 'decepticon_intake' \
         OR workflow_revision != 'intake-v1' OR initial_model_route = ''",
    )
    .fetch_one(&mut **transaction)
    .await?;
    if invalid_turns != 0 || invalid_conversations != 0 {
        return Err(WorkStoreError::InvalidStoredState(
            "invalid intake state or conversation binding".into(),
        ));
    }
    Ok(())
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
         state TEXT NOT NULL CHECK (state IN ('provisioning', 'interviewing', 'approval_pending', 'approved', 'needs_attention')), \
             created_at TEXT NOT NULL, owner_nonce TEXT NOT NULL)"
        }
        "works_v1" => {
            "CREATE TABLE works_v1 (id TEXT PRIMARY KEY NOT NULL, \
             create_request_id TEXT NOT NULL UNIQUE, title TEXT NOT NULL, \
             state TEXT NOT NULL CHECK (state IN ('provisioning', 'interviewing', 'needs_attention')), \
             created_at TEXT NOT NULL, owner_nonce TEXT NOT NULL)"
        }
        "works_v5" => {
            "CREATE TABLE works_v5 (id TEXT PRIMARY KEY NOT NULL, \
             create_request_id TEXT NOT NULL UNIQUE, title TEXT NOT NULL, \
             state TEXT NOT NULL CHECK (state IN ('provisioning', 'interviewing', 'approval_pending', 'approved', 'needs_attention')), \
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
        "work_drafts" => "PRAGMA table_info(work_drafts)",
        "intake_conversations" => "PRAGMA table_info(intake_conversations)",
        "roe_candidates" => "PRAGMA table_info(roe_candidates)",
        "roe_approvals" => "PRAGMA table_info(roe_approvals)",
        "roe_publications" => "PRAGMA table_info(roe_publications)",
        "execution_intents" => "PRAGMA table_info(execution_intents)",
        "sandbox_reconciliations" => "PRAGMA table_info(sandbox_reconciliations)",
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
