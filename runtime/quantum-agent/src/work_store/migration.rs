use sqlx::{Connection, Row, SqliteConnection, sqlite::SqliteConnectOptions};
use uuid::Uuid;

use super::{PinnedSandboxImage, Result, WorkState, WorkStoreError};

const SCHEMA_VERSION: i64 = 7;

const SANDBOX_BINDINGS_V7: &str = "CREATE TABLE sandbox_bindings (work_id TEXT PRIMARY KEY NOT NULL, intent_id TEXT NOT NULL UNIQUE, workspace_id TEXT NOT NULL, workspace_name TEXT NOT NULL, sandbox_id TEXT NOT NULL UNIQUE, sandbox_name TEXT NOT NULL, runtime_generation TEXT NOT NULL, effective_policy_version INTEGER NOT NULL CHECK (effective_policy_version > 0), effective_policy_sha256 TEXT NOT NULL CHECK (length(effective_policy_sha256) = 64 AND effective_policy_sha256 NOT GLOB '*[^0-9a-f]*'), image_evidence TEXT, binding_digest TEXT NOT NULL UNIQUE CHECK ((length(binding_digest) = 64 AND binding_digest NOT GLOB '*[^0-9a-f]*') OR (length(binding_digest) = 52 AND binding_digest NOT GLOB '*[^a-z2-7]*')), admitted_at TEXT NOT NULL, UNIQUE(intent_id, work_id), FOREIGN KEY(intent_id, work_id) REFERENCES execution_intents(id, work_id) ON DELETE CASCADE, FOREIGN KEY(intent_id, work_id) REFERENCES sandbox_reconciliations(intent_id, work_id) ON DELETE CASCADE)";

const RECONCILIATION_TRIGGERS: &[&str] = &[
    "CREATE TRIGGER reconciliation_admitted_requires_binding_insert BEFORE INSERT ON sandbox_reconciliations WHEN NEW.state = 'admitted' AND NOT EXISTS (SELECT 1 FROM sandbox_bindings WHERE intent_id = NEW.intent_id AND work_id = NEW.work_id) BEGIN SELECT RAISE(ABORT, 'admitted reconciliation requires binding'); END",
    "CREATE TRIGGER reconciliation_admitted_requires_binding_update BEFORE UPDATE OF state ON sandbox_reconciliations WHEN NEW.state = 'admitted' AND NOT EXISTS (SELECT 1 FROM sandbox_bindings WHERE intent_id = NEW.intent_id AND work_id = NEW.work_id) BEGIN SELECT RAISE(ABORT, 'admitted reconciliation requires binding'); END",
    "CREATE TRIGGER reconciliation_binding_prevents_demotion BEFORE UPDATE OF state ON sandbox_reconciliations WHEN OLD.state = 'admitted' AND NEW.state != 'admitted' BEGIN SELECT RAISE(ABORT, 'admitted reconciliation is final'); END",
    "CREATE TRIGGER sandbox_bindings_admit_reconciliation AFTER INSERT ON sandbox_bindings BEGIN UPDATE sandbox_reconciliations SET state = 'admitted', reason_code = NULL, updated_at = NEW.admitted_at WHERE intent_id = NEW.intent_id AND work_id = NEW.work_id AND state = 'reconciling'; SELECT CASE WHEN changes() != 1 THEN RAISE(ABORT, 'binding requires reconciling owner') END; END",
    "CREATE TRIGGER sandbox_bindings_no_update BEFORE UPDATE ON sandbox_bindings BEGIN SELECT RAISE(ABORT, 'sandbox bindings are immutable'); END",
    "CREATE TRIGGER sandbox_bindings_no_delete BEFORE DELETE ON sandbox_bindings WHEN EXISTS (SELECT 1 FROM works WHERE id = OLD.work_id) BEGIN SELECT RAISE(ABORT, 'sandbox bindings are immutable'); END",
];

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
        }
        1 => {
            verify_v1(&mut transaction).await?;
            migrate_v2(&mut transaction).await?;
            migrate_v3(&mut transaction).await?;
            migrate_v4(&mut transaction).await?;
            migrate_v5(&mut transaction).await?;
            migrate_v6(&mut transaction).await?;
            migrate_v7(&mut transaction).await?;
        }
        2 => {
            verify_v2(&mut transaction).await?;
            migrate_v3(&mut transaction).await?;
            migrate_v4(&mut transaction).await?;
            migrate_v5(&mut transaction).await?;
            migrate_v6(&mut transaction).await?;
            migrate_v7(&mut transaction).await?;
        }
        3 => {
            verify_drafts_v3(&mut transaction).await?;
            migrate_v4(&mut transaction).await?;
            migrate_v5(&mut transaction).await?;
            migrate_v6(&mut transaction).await?;
            migrate_v7(&mut transaction).await?;
        }
        4 => {
            verify_v4(&mut transaction).await?;
            migrate_v5(&mut transaction).await?;
            migrate_v6(&mut transaction).await?;
            migrate_v7(&mut transaction).await?;
        }
        5 => {
            verify_v5(&mut transaction).await?;
            migrate_v6(&mut transaction).await?;
            migrate_v7(&mut transaction).await?;
        }
        6 => {
            verify_v6(&mut transaction).await?;
            migrate_v7(&mut transaction).await?;
        }
        SCHEMA_VERSION => {}
        other => return Err(WorkStoreError::UnsupportedSchema(other)),
    }
    verify_v7(&mut transaction).await?;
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
         created_at TEXT NOT NULL, updated_at TEXT NOT NULL, UNIQUE(intent_id, work_id), \
         FOREIGN KEY(intent_id, work_id) REFERENCES execution_intents(id, work_id) ON DELETE CASCADE)",
    )
    .execute(&mut **transaction)
    .await?;
    sqlx::query(
        "CREATE TABLE sandbox_bindings (\
         work_id TEXT PRIMARY KEY NOT NULL, intent_id TEXT NOT NULL UNIQUE, \
         workspace_id TEXT NOT NULL, workspace_name TEXT NOT NULL, \
         sandbox_id TEXT NOT NULL UNIQUE, sandbox_name TEXT NOT NULL, \
         runtime_generation TEXT NOT NULL, \
         effective_policy_version INTEGER NOT NULL CHECK (effective_policy_version > 0), \
         effective_policy_sha256 TEXT NOT NULL CHECK (length(effective_policy_sha256) = 64 \
             AND effective_policy_sha256 NOT GLOB '*[^0-9a-f]*'), \
         image_evidence TEXT, binding_digest TEXT NOT NULL UNIQUE \
             CHECK (length(binding_digest) = 64 AND binding_digest NOT GLOB '*[^0-9a-f]*'), \
         admitted_at TEXT NOT NULL, UNIQUE(intent_id, work_id), \
         FOREIGN KEY(intent_id, work_id) REFERENCES execution_intents(id, work_id) ON DELETE CASCADE, \
         FOREIGN KEY(intent_id, work_id) REFERENCES sandbox_reconciliations(intent_id, work_id) ON DELETE CASCADE)",
    )
    .execute(&mut **transaction)
    .await?;
    sqlx::query(
        "CREATE TRIGGER execution_intents_no_update BEFORE UPDATE ON execution_intents \
         BEGIN SELECT RAISE(ABORT, 'execution intents are immutable'); END",
    )
    .execute(&mut **transaction)
    .await?;
    for statement in [
        "CREATE TRIGGER reconciliation_admitted_requires_binding_insert BEFORE INSERT ON sandbox_reconciliations WHEN NEW.state = 'admitted' AND NOT EXISTS (SELECT 1 FROM sandbox_bindings WHERE intent_id = NEW.intent_id AND work_id = NEW.work_id) BEGIN SELECT RAISE(ABORT, 'admitted reconciliation requires binding'); END",
        "CREATE TRIGGER reconciliation_admitted_requires_binding_update BEFORE UPDATE OF state ON sandbox_reconciliations WHEN NEW.state = 'admitted' AND NOT EXISTS (SELECT 1 FROM sandbox_bindings WHERE intent_id = NEW.intent_id AND work_id = NEW.work_id) BEGIN SELECT RAISE(ABORT, 'admitted reconciliation requires binding'); END",
        "CREATE TRIGGER reconciliation_binding_prevents_demotion BEFORE UPDATE OF state ON sandbox_reconciliations WHEN OLD.state = 'admitted' AND NEW.state != 'admitted' BEGIN SELECT RAISE(ABORT, 'admitted reconciliation is final'); END",
        "CREATE TRIGGER sandbox_bindings_admit_reconciliation AFTER INSERT ON sandbox_bindings BEGIN UPDATE sandbox_reconciliations SET state = 'admitted', reason_code = NULL, updated_at = NEW.admitted_at WHERE intent_id = NEW.intent_id AND work_id = NEW.work_id AND state = 'reconciling'; SELECT CASE WHEN changes() != 1 THEN RAISE(ABORT, 'binding requires reconciling owner') END; END",
        "CREATE TRIGGER sandbox_bindings_no_update BEFORE UPDATE ON sandbox_bindings BEGIN SELECT RAISE(ABORT, 'sandbox bindings are immutable'); END",
        "CREATE TRIGGER sandbox_bindings_no_delete BEFORE DELETE ON sandbox_bindings WHEN EXISTS (SELECT 1 FROM works WHERE id = OLD.work_id) BEGIN SELECT RAISE(ABORT, 'sandbox bindings are immutable'); END",
    ] {
        sqlx::query(statement).execute(&mut **transaction).await?;
    }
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

async fn migrate_v7(transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    for statement in [
        "DROP TRIGGER reconciliation_admitted_requires_binding_insert",
        "DROP TRIGGER reconciliation_admitted_requires_binding_update",
        "DROP TRIGGER reconciliation_binding_prevents_demotion",
        "DROP TRIGGER sandbox_bindings_admit_reconciliation",
        "DROP TRIGGER sandbox_bindings_no_update",
        "DROP TRIGGER sandbox_bindings_no_delete",
    ] {
        sqlx::query(statement).execute(&mut **transaction).await?;
    }
    sqlx::query("ALTER TABLE sandbox_bindings RENAME TO sandbox_bindings_v6")
        .execute(&mut **transaction)
        .await?;
    sqlx::query(SANDBOX_BINDINGS_V7)
        .execute(&mut **transaction)
        .await?;
    sqlx::query(
        "INSERT INTO sandbox_bindings \
         (work_id, intent_id, workspace_id, workspace_name, sandbox_id, sandbox_name, \
          runtime_generation, effective_policy_version, effective_policy_sha256, image_evidence, \
          binding_digest, admitted_at) \
         SELECT work_id, intent_id, workspace_id, workspace_name, sandbox_id, sandbox_name, \
          runtime_generation, effective_policy_version, effective_policy_sha256, image_evidence, \
          binding_digest, admitted_at FROM sandbox_bindings_v6",
    )
    .execute(&mut **transaction)
    .await?;
    sqlx::query("DROP TABLE sandbox_bindings_v6")
        .execute(&mut **transaction)
        .await?;
    for statement in RECONCILIATION_TRIGGERS.iter().copied() {
        sqlx::query(statement).execute(&mut **transaction).await?;
    }
    sqlx::query("PRAGMA user_version = 7")
        .execute(&mut **transaction)
        .await?;
    Ok(())
}

async fn verify_v7(transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    verify_v6(transaction).await?;
    let definition: Option<String> = sqlx::query_scalar(
        "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'sandbox_bindings'",
    )
    .fetch_optional(&mut **transaction)
    .await?;
    if definition.as_deref() != Some(SANDBOX_BINDINGS_V7) {
        return Err(WorkStoreError::InvalidStoredState(
            "sandbox binding receipt constraint is invalid".into(),
        ));
    }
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
    verify_columns(
        transaction,
        "sandbox_bindings",
        &[
            "work_id",
            "intent_id",
            "workspace_id",
            "workspace_name",
            "sandbox_id",
            "sandbox_name",
            "runtime_generation",
            "effective_policy_version",
            "effective_policy_sha256",
            "image_evidence",
            "binding_digest",
            "admitted_at",
        ],
    )
    .await?;
    verify_v6_schema_contract(transaction).await?;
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
         OR i.sandbox_image = ''",
    )
    .fetch_one(&mut **transaction)
    .await?;
    let invalid_reconciliations: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sandbox_reconciliations r \
         LEFT JOIN execution_intents i ON i.id = r.intent_id AND i.work_id = r.work_id \
         WHERE i.id IS NULL \
         OR r.state NOT IN ('pending', 'reconciling', 'admitted', 'needs_attention') \
         OR r.attempt_token = '' \
         OR (r.reason_code IS NOT NULL AND (length(r.reason_code) NOT BETWEEN 1 AND 64 \
             OR r.reason_code GLOB '*[^a-z0-9_]*'))",
    )
    .fetch_one(&mut **transaction)
    .await?;
    let missing_reconciliations: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM execution_intents i LEFT JOIN sandbox_reconciliations r \
         ON r.intent_id = i.id AND r.work_id = i.work_id WHERE r.intent_id IS NULL",
    )
    .fetch_one(&mut **transaction)
    .await?;
    let invalid_bindings: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sandbox_bindings b \
         LEFT JOIN execution_intents i ON i.id = b.intent_id AND i.work_id = b.work_id \
         LEFT JOIN sandbox_reconciliations r ON r.intent_id = b.intent_id AND r.work_id = b.work_id \
         WHERE i.id IS NULL OR r.intent_id IS NULL OR r.state != 'admitted' \
         OR b.workspace_id = '' OR b.workspace_name = '' OR b.sandbox_id = '' \
         OR b.sandbox_name = '' OR b.runtime_generation = '' OR b.effective_policy_version <= 0 \
         OR length(b.effective_policy_sha256) != 64 \
         OR b.effective_policy_sha256 GLOB '*[^0-9a-f]*' \
         OR NOT ((length(b.binding_digest) = 64 AND b.binding_digest NOT GLOB '*[^0-9a-f]*') \
              OR (length(b.binding_digest) = 52 AND b.binding_digest NOT GLOB '*[^a-z2-7]*'))",
    )
    .fetch_one(&mut **transaction)
    .await?;
    let admitted_mismatch: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sandbox_reconciliations r LEFT JOIN sandbox_bindings b \
         ON b.intent_id = r.intent_id AND b.work_id = r.work_id \
         WHERE (r.state = 'admitted') != (b.intent_id IS NOT NULL)",
    )
    .fetch_one(&mut **transaction)
    .await?;
    let stored_images =
        sqlx::query_scalar::<_, String>("SELECT sandbox_image FROM execution_intents")
            .fetch_all(&mut **transaction)
            .await?;
    if invalid_intents != 0
        || invalid_reconciliations != 0
        || missing_reconciliations != 0
        || invalid_bindings != 0
        || admitted_mismatch != 0
        || stored_images
            .iter()
            .any(|image| PinnedSandboxImage::parse(image).is_err())
    {
        return Err(WorkStoreError::InvalidStoredState(
            "invalid execution intent or reconciliation state".into(),
        ));
    }
    Ok(())
}

async fn verify_v6_schema_contract(
    transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
) -> Result<()> {
    let expected_triggers = [
        (
            "execution_intents_no_update",
            "CREATE TRIGGER execution_intents_no_update BEFORE UPDATE ON execution_intents BEGIN SELECT RAISE(ABORT, 'execution intents are immutable'); END",
        ),
        (
            "execution_intents_no_delete",
            "CREATE TRIGGER execution_intents_no_delete BEFORE DELETE ON execution_intents WHEN EXISTS (SELECT 1 FROM works WHERE id = OLD.work_id) BEGIN SELECT RAISE(ABORT, 'execution intents are immutable'); END",
        ),
        (
            "reconciliation_admitted_requires_binding_insert",
            "CREATE TRIGGER reconciliation_admitted_requires_binding_insert BEFORE INSERT ON sandbox_reconciliations WHEN NEW.state = 'admitted' AND NOT EXISTS (SELECT 1 FROM sandbox_bindings WHERE intent_id = NEW.intent_id AND work_id = NEW.work_id) BEGIN SELECT RAISE(ABORT, 'admitted reconciliation requires binding'); END",
        ),
        (
            "reconciliation_admitted_requires_binding_update",
            "CREATE TRIGGER reconciliation_admitted_requires_binding_update BEFORE UPDATE OF state ON sandbox_reconciliations WHEN NEW.state = 'admitted' AND NOT EXISTS (SELECT 1 FROM sandbox_bindings WHERE intent_id = NEW.intent_id AND work_id = NEW.work_id) BEGIN SELECT RAISE(ABORT, 'admitted reconciliation requires binding'); END",
        ),
        (
            "reconciliation_binding_prevents_demotion",
            "CREATE TRIGGER reconciliation_binding_prevents_demotion BEFORE UPDATE OF state ON sandbox_reconciliations WHEN OLD.state = 'admitted' AND NEW.state != 'admitted' BEGIN SELECT RAISE(ABORT, 'admitted reconciliation is final'); END",
        ),
        (
            "sandbox_bindings_admit_reconciliation",
            "CREATE TRIGGER sandbox_bindings_admit_reconciliation AFTER INSERT ON sandbox_bindings BEGIN UPDATE sandbox_reconciliations SET state = 'admitted', reason_code = NULL, updated_at = NEW.admitted_at WHERE intent_id = NEW.intent_id AND work_id = NEW.work_id AND state = 'reconciling'; SELECT CASE WHEN changes() != 1 THEN RAISE(ABORT, 'binding requires reconciling owner') END; END",
        ),
        (
            "sandbox_bindings_no_update",
            "CREATE TRIGGER sandbox_bindings_no_update BEFORE UPDATE ON sandbox_bindings BEGIN SELECT RAISE(ABORT, 'sandbox bindings are immutable'); END",
        ),
        (
            "sandbox_bindings_no_delete",
            "CREATE TRIGGER sandbox_bindings_no_delete BEFORE DELETE ON sandbox_bindings WHEN EXISTS (SELECT 1 FROM works WHERE id = OLD.work_id) BEGIN SELECT RAISE(ABORT, 'sandbox bindings are immutable'); END",
        ),
    ];
    for (name, expected) in expected_triggers {
        let actual: Option<String> =
            sqlx::query_scalar("SELECT sql FROM sqlite_master WHERE type = 'trigger' AND name = ?")
                .bind(name)
                .fetch_optional(&mut **transaction)
                .await?;
        if actual.as_deref() != Some(expected) {
            return Err(WorkStoreError::InvalidStoredState(
                "execution admission trigger definition is invalid".into(),
            ));
        }
    }
    verify_foreign_key_groups(transaction, "execution_intents").await?;
    verify_foreign_key_groups(transaction, "sandbox_reconciliations").await?;
    verify_foreign_key_groups(transaction, "sandbox_bindings").await?;
    Ok(())
}

async fn verify_foreign_key_groups(
    transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    table: &str,
) -> Result<()> {
    use std::collections::BTreeMap;
    let rows = match table {
        "execution_intents" => sqlx::query("PRAGMA foreign_key_list(execution_intents)"),
        "sandbox_reconciliations" => {
            sqlx::query("PRAGMA foreign_key_list(sandbox_reconciliations)")
        }
        "sandbox_bindings" => sqlx::query("PRAGMA foreign_key_list(sandbox_bindings)"),
        _ => unreachable!(),
    }
    .fetch_all(&mut **transaction)
    .await?;
    let mut groups = BTreeMap::<i64, Vec<(String, String, String, String, String, String)>>::new();
    for row in rows {
        groups.entry(row.try_get("id")?).or_default().push((
            row.try_get("table")?,
            row.try_get("from")?,
            row.try_get("to")?,
            row.try_get("on_update")?,
            row.try_get("on_delete")?,
            row.try_get("match")?,
        ));
    }
    let mut actual = groups.into_values().collect::<Vec<_>>();
    for group in &mut actual {
        group.sort();
    }
    actual.sort();
    let row = |target: &str, from: &str, to: &str, on_delete: &str| {
        (
            target.into(),
            from.into(),
            to.into(),
            "NO ACTION".into(),
            on_delete.into(),
            "NONE".into(),
        )
    };
    let mut expected = match table {
        "execution_intents" => vec![
            vec![row("works", "work_id", "id", "CASCADE")],
            vec![
                row("roe_candidates", "candidate_id", "id", "NO ACTION"),
                row("roe_candidates", "work_id", "work_id", "NO ACTION"),
            ],
        ],
        "sandbox_reconciliations" => vec![vec![
            row("execution_intents", "intent_id", "id", "CASCADE"),
            row("execution_intents", "work_id", "work_id", "CASCADE"),
        ]],
        "sandbox_bindings" => vec![
            vec![
                row("execution_intents", "intent_id", "id", "CASCADE"),
                row("execution_intents", "work_id", "work_id", "CASCADE"),
            ],
            vec![
                row(
                    "sandbox_reconciliations",
                    "intent_id",
                    "intent_id",
                    "CASCADE",
                ),
                row("sandbox_reconciliations", "work_id", "work_id", "CASCADE"),
            ],
        ],
        _ => unreachable!(),
    };
    for group in &mut expected {
        group.sort();
    }
    expected.sort();
    if actual != expected {
        return Err(WorkStoreError::InvalidStoredState(
            "execution admission foreign keys are invalid".into(),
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
        "sandbox_bindings" => "PRAGMA table_info(sandbox_bindings)",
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
