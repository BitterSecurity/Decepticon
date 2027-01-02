use std::{fs, path::Path, process::Command};

use decepticon_work_thread_inventory::{
    MappingCandidate, ThreadReadback, compare_readback_fields, inventory,
};
use rusqlite::{Connection, params};

const FIRST: &str = "work-11111111-1111-4111-8111-111111111111";
const RUN: &str = "22222222-2222-4222-8222-222222222222";
const SAVER: &str = "33333333-3333-4333-8333-333333333333";
const INTAKE: &str = "44444444-4444-4444-8444-444444444444";
const TARGET: &str = "55555555-5555-4555-8555-555555555555";

fn fixture(path: &Path) -> Connection {
    let connection = Connection::open(path).unwrap();
    connection
        .pragma_update(None, "journal_mode", "WAL")
        .unwrap();
    connection
        .execute_batch(
            "CREATE TABLE works (id TEXT PRIMARY KEY, title TEXT, state TEXT);
             CREATE TABLE messages (work_id TEXT REFERENCES works(id));
             CREATE TABLE work_drafts (work_id TEXT PRIMARY KEY, content TEXT, revision INTEGER);
             CREATE TABLE intake_turns (work_id TEXT, thread_id TEXT, state TEXT);
             CREATE TABLE intake_conversations (work_id TEXT PRIMARY KEY, conversation_id TEXT);
             CREATE TABLE roe_candidates (work_id TEXT);
             CREATE TABLE roe_approvals (work_id TEXT);
             CREATE TABLE roe_publications (work_id TEXT);
             CREATE TABLE execution_intents (work_id TEXT);
             CREATE TABLE sandbox_reconciliations (work_id TEXT);
             CREATE TABLE sandbox_bindings (work_id TEXT);
             CREATE TABLE quantum_runs (id TEXT PRIMARY KEY, work_id TEXT, state TEXT,
                checkpoint_thread_id TEXT, resume_checkpoint_id TEXT);
             CREATE TABLE quantum_run_attempts (run_id TEXT);
             CREATE TABLE quantum_run_events (run_id TEXT);
             CREATE TABLE quantum_run_checkpoints (run_id TEXT);
             CREATE TABLE quantum_saver_manifests (run_id TEXT);
             CREATE TABLE quantum_saver_manifest_entries (run_id TEXT);
             CREATE TABLE quantum_observation_commits (run_id TEXT);
             CREATE TABLE checkpoints (thread_id TEXT);
             CREATE TABLE writes (thread_id TEXT);
             PRAGMA user_version = 10;",
        )
        .unwrap();
    connection
}

fn source_bytes(path: &Path) -> Vec<(String, Vec<u8>)> {
    ["", "-wal", "-shm"]
        .into_iter()
        .filter_map(|suffix| {
            let mut name = path.as_os_str().to_os_string();
            name.push(suffix);
            let bytes = fs::read(name).ok()?;
            Some((suffix.to_owned(), bytes))
        })
        .collect()
}

#[test]
fn wal_snapshot_keeps_every_work_and_never_exposes_unsent_text() {
    let home = tempfile::tempdir().unwrap();
    let source = home.path().join("index.sqlite");
    let connection = fixture(&source);
    for index in 0..102 {
        let work_id = if index == 0 {
            FIRST.to_owned()
        } else {
            format!("work-00000000-0000-4000-8000-{index:012}")
        };
        let title = if index < 2 {
            "same title".to_owned()
        } else {
            format!("title {index}")
        };
        connection
            .execute(
                "INSERT INTO works VALUES (?1, ?2, 'interviewing')",
                params![work_id, title],
            )
            .unwrap();
    }
    connection
        .execute(
            "INSERT INTO work_drafts VALUES (?1, '비공개 미제출 초안', 7)",
            [FIRST],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO intake_conversations VALUES (?1, ?2)",
            [FIRST, INTAKE],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO intake_turns VALUES (?1, NULL, 'uncertain')",
            [FIRST],
        )
        .unwrap();
    connection
        .execute("INSERT INTO roe_approvals VALUES (?1)", [FIRST])
        .unwrap();
    connection
        .execute("INSERT INTO execution_intents VALUES (?1)", [FIRST])
        .unwrap();
    connection
        .execute(
            "INSERT INTO quantum_runs VALUES (?1, ?2, 'paused', ?3, 'checkpoint-1')",
            [RUN, FIRST, SAVER],
        )
        .unwrap();
    connection
        .execute("INSERT INTO quantum_run_attempts VALUES (?1)", [RUN])
        .unwrap();
    connection
        .execute("INSERT INTO quantum_run_checkpoints VALUES (?1)", [RUN])
        .unwrap();
    connection
        .execute(
            "INSERT INTO quantum_saver_manifest_entries VALUES (?1)",
            [RUN],
        )
        .unwrap();
    connection
        .execute("INSERT INTO checkpoints VALUES (?1)", [SAVER])
        .unwrap();

    // Keep the connection open so the new rows exist in the source WAL.
    let before = source_bytes(&source);
    assert!(
        before
            .iter()
            .any(|(suffix, bytes)| suffix == "-wal" && !bytes.is_empty())
    );
    let result = inventory(&source).unwrap();
    assert_eq!(source_bytes(&source), before);
    assert_eq!(result.works.len(), 102); // Never stop at a 100-row history page.
    assert_eq!(result.duplicate_title_groups, 1);
    assert!(!result.source_needs_review);
    assert_eq!(result.table_counts["works"], 102);
    assert_eq!(result.table_counts["quantum_run_checkpoints"], 1);
    assert_eq!(result.table_counts["quantum_saver_manifest_entries"], 1);
    assert!(result.unexpected_tables.is_empty());
    assert!(result.unlinked_rows.is_empty());
    let first = result
        .works
        .iter()
        .find(|work| work.work_id == FIRST)
        .unwrap();
    assert_eq!(first.draft_revision, Some(7));
    assert_eq!(first.legacy_intake_conversation_id.as_deref(), Some(INTAKE));
    assert_eq!(first.counts["intake_turns"], 1);
    assert_eq!(first.counts["roe_approvals"], 1);
    assert_eq!(first.counts["execution_intents"], 1);
    assert_eq!(first.api_thread_mapping, "unresolved");
    assert_eq!(first.runs.len(), 1);
    assert_eq!(first.runs[0].legacy_checkpoint_thread_id, SAVER);
    assert!(first.runs[0].has_resume_checkpoint);
    assert_eq!(first.runs[0].counts["saver_checkpoints"], 1);
    assert_eq!(first.runs[0].counts["attested_checkpoints"], 1);
    assert_eq!(first.runs[0].counts["saver_manifest_entries"], 1);
    let rendered = serde_json::to_string(&result).unwrap();
    assert!(!rendered.contains("비공개 미제출 초안"));
    assert!(!rendered.contains("draft_sha256"));
    assert!(!rendered.contains("same title"));
    assert!(!rendered.contains("owner_nonce"));

    let cli = Command::new(env!("CARGO_BIN_EXE_work_thread_inventory"))
        .args(["--source", source.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        cli.status.success(),
        "{}",
        String::from_utf8_lossy(&cli.stderr)
    );
    assert_eq!(source_bytes(&source), before);
    let from_cli: serde_json::Value = serde_json::from_slice(&cli.stdout).unwrap();
    assert_eq!(from_cli["works"].as_array().unwrap().len(), 102);
    drop(connection);
}

#[test]
fn requires_exact_v10_and_regular_files_without_touching_source() {
    let home = tempfile::tempdir().unwrap();
    let source = home.path().join("index.sqlite");
    let connection = fixture(&source);
    connection.pragma_update(None, "user_version", 9).unwrap();
    let before = source_bytes(&source);
    let error = inventory(&source).unwrap_err();
    assert!(error.to_string().contains("schema v10"));
    assert_eq!(source_bytes(&source), before);
    connection.pragma_update(None, "user_version", 10).unwrap();
    connection.execute_batch("DROP TABLE writes").unwrap();
    let incomplete = source_bytes(&source);
    assert!(
        inventory(&source)
            .unwrap_err()
            .to_string()
            .contains("writes")
    );
    assert_eq!(source_bytes(&source), incomplete);
    drop(connection);
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let linked = home.path().join("linked.sqlite");
        symlink(&source, &linked).unwrap();
        assert!(
            inventory(&linked)
                .unwrap_err()
                .to_string()
                .contains("regular, unlinked")
        );
    }
}

#[test]
fn keeps_unknown_and_unlinked_rows_visible_instead_of_claiming_mapping() {
    let home = tempfile::tempdir().unwrap();
    let source = home.path().join("index.sqlite");
    let connection = fixture(&source);
    // Simulate an older or externally modified source with broken ownership.
    connection
        .pragma_update(None, "foreign_keys", false)
        .unwrap();
    connection
        .execute(
            "INSERT INTO works VALUES (?1, 'same title', 'interviewing')",
            [FIRST],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO messages VALUES ('work-99999999-9999-4999-8999-999999999999')",
            [],
        )
        .unwrap();
    connection
        .execute("INSERT INTO quantum_run_events VALUES (?1)", [RUN])
        .unwrap();
    connection
        .execute(
            "INSERT INTO quantum_saver_manifest_entries VALUES (?1)",
            [RUN],
        )
        .unwrap();
    connection
        .execute("INSERT INTO checkpoints VALUES (?1)", [SAVER])
        .unwrap();
    connection
        .execute_batch("CREATE TABLE contributor_data (record TEXT); INSERT INTO contributor_data VALUES ('private payload');")
        .unwrap();
    let result = inventory(&source).unwrap();
    assert!(result.source_needs_review);
    assert_eq!(result.table_counts["contributor_data"], 1);
    assert_eq!(result.unexpected_tables, ["contributor_data"]);
    assert_eq!(result.unlinked_rows["messages"], 1);
    assert_eq!(result.foreign_key_violations, 1);
    assert_eq!(result.unlinked_rows["quantum_run_events"], 1);
    assert_eq!(result.unlinked_rows["quantum_saver_manifest_entries"], 1);
    assert_eq!(result.unlinked_rows["checkpoints"], 1);
    assert_eq!(result.works[0].api_thread_mapping, "unresolved");
    let candidate = MappingCandidate {
        source_set_sha256: result.source.source_set_sha256.clone(),
        work_id: FIRST.into(),
        server_id: "server-a".into(),
        account_id: "account-a".into(),
        target_thread_id: TARGET.into(),
    };
    let readback = ThreadReadback {
        server_id: "server-a".into(),
        account_id: "account-a".into(),
        thread_id: TARGET.into(),
    };
    assert!(compare_readback_fields(&result, &candidate, Some(&readback)).is_err());
    assert!(
        !serde_json::to_string(&result)
            .unwrap()
            .contains("private payload")
    );
}

#[test]
fn explicit_readback_fields_reject_missing_or_cross_account_threads() {
    let home = tempfile::tempdir().unwrap();
    let source = home.path().join("index.sqlite");
    let connection = fixture(&source);
    connection
        .execute(
            "INSERT INTO works VALUES (?1, 'same title', 'interviewing')",
            [FIRST],
        )
        .unwrap();
    let result = inventory(&source).unwrap();
    let candidate = MappingCandidate {
        source_set_sha256: result.source.source_set_sha256.clone(),
        work_id: FIRST.into(),
        server_id: "server-a".into(),
        account_id: "account-a".into(),
        target_thread_id: TARGET.into(),
    };
    let readback = ThreadReadback {
        server_id: "server-a".into(),
        account_id: "account-a".into(),
        thread_id: TARGET.into(),
    };
    assert!(compare_readback_fields(&result, &candidate, Some(&readback)).is_ok());
    assert!(compare_readback_fields(&result, &candidate, None).is_err());
    let wrong_account = ThreadReadback {
        account_id: "account-b".into(),
        ..readback.clone()
    };
    assert!(compare_readback_fields(&result, &candidate, Some(&wrong_account)).is_err());
    let wrong_server = ThreadReadback {
        server_id: "server-b".into(),
        ..readback.clone()
    };
    assert!(compare_readback_fields(&result, &candidate, Some(&wrong_server)).is_err());
    let wrong_id = ThreadReadback {
        thread_id: INTAKE.into(),
        ..readback.clone()
    };
    assert!(compare_readback_fields(&result, &candidate, Some(&wrong_id)).is_err());
    let stale = MappingCandidate {
        source_set_sha256: "0".repeat(64),
        ..candidate.clone()
    };
    assert!(compare_readback_fields(&result, &stale, Some(&readback)).is_err());
    let nonexistent = MappingCandidate {
        work_id: "work-77777777-7777-4777-8777-777777777777".into(),
        ..candidate
    };
    assert!(compare_readback_fields(&result, &nonexistent, Some(&readback)).is_err());
    drop(connection);
}
