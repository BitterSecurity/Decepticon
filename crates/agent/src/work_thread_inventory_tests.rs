//! Check the offline inventory against the product's actual v10 writer.
//! This file stays outside the immutable Work graph source inventory.

use std::{collections::BTreeMap, path::PathBuf};

use quantum_agent_checkpoint::{
    base::{Checkpoint, CheckpointConfig, Saver},
    indexmap::IndexMap,
};
use serde_json::json;

use crate::work_store::{
    ClaimDecision, ClaimOperation, DraftSave, PendingQuantumAttestation, ProcessInstanceId,
    QuantumCheckpointSelection, RunRequestId, Sha256Digest, TerminalAuthority,
    TerminalCommitResolution, TerminalIntent, quantum_run_fixture,
};

#[tokio::test]
#[ignore = "run tests/qualification/verify_work_thread_readback.py"]
async fn produce_actual_v10_paused_work_for_offline_inventory() {
    let output = PathBuf::from(
        std::env::var_os("DECEPTICON_WORK_THREAD_FIXTURE_OUTPUT")
            .expect("qualification script supplies an empty private fixture directory"),
    );
    assert!(output.is_dir());
    assert_eq!(std::fs::read_dir(&output).unwrap().count(), 0);
    let fixture = quantum_run_fixture().await;
    let work_id = fixture.authorization.intent.work_id.clone();
    assert!(matches!(
        fixture
            .store
            .save_draft(&work_id, "비공개 미제출 초안", None, 0)
            .await
            .unwrap(),
        DraftSave::Saved(1)
    ));
    let run = fixture
        .store
        .ensure_quantum_run(&fixture.authorization, &fixture.graph)
        .await
        .unwrap();
    let prepared = fixture.store.prepare_quantum_saver(&run).await.unwrap();
    let claim = match fixture
        .store
        .claim_quantum_attempt(
            &run.id,
            run.revision,
            &RunRequestId::new(),
            ClaimOperation::Start,
            &ProcessInstanceId::new(),
            &Sha256Digest::of_bytes(b"readback-inventory-fixture"),
        )
        .await
        .unwrap()
    {
        ClaimDecision::Claimed(claim) => claim,
        other => panic!("expected a fresh claim: {other:?}"),
    };
    let mut dispatch_request = claim.into_pending_dispatch();
    let mut dispatch = fixture
        .store
        .commit_quantum_dispatch(&mut dispatch_request)
        .await
        .unwrap();
    let active = prepared.activate(&mut dispatch).await.unwrap();
    active
        .saver()
        .put_checkpoint(
            &CheckpointConfig::new(&run.checkpoint_thread_id, "", None),
            Checkpoint {
                id: "readback-checkpoint".into(),
                ..Default::default()
            },
            &json!({}),
            &IndexMap::new(),
        )
        .await
        .unwrap();
    let selection = QuantumCheckpointSelection::new(
        "",
        "readback-checkpoint",
        BTreeMap::from([("".into(), "readback-checkpoint".into())]),
    )
    .unwrap();
    let mut attestation = PendingQuantumAttestation::begin(active, dispatch, selection, 2);
    fixture
        .store
        .commit_quantum_attestation(&mut attestation)
        .await
        .unwrap();
    let (dispatch, attested) = attestation.finish().unwrap().into_parts();
    let receipt = attested.receipt().clone();
    let mut terminal = TerminalAuthority::Running(dispatch)
        .prepare_terminal(TerminalIntent::Paused(Box::new(receipt.clone())))
        .unwrap();
    fixture
        .store
        .commit_quantum_terminal(&mut terminal)
        .await
        .unwrap();
    let paused = match terminal.finish().unwrap() {
        TerminalCommitResolution::Closed(run) => *run,
        other => panic!("expected paused terminal: {other:?}"),
    };
    let source = fixture._home.path().join("state/engagements/index.sqlite");

    // A read transaction retains the actual WAL after the writer closes.
    let reader =
        rusqlite::Connection::open_with_flags(&source, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    reader.execute_batch("BEGIN").unwrap();
    let schema: i64 = reader
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(schema, 10);
    let draft_revision: i64 = reader
        .query_row(
            "SELECT revision FROM work_drafts WHERE work_id = ?1",
            [work_id.as_str()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(draft_revision, 1);
    let (state, resume_checkpoint_id, checkpoint_thread_id): (String, String, String) = reader
        .query_row(
            "SELECT state, resume_checkpoint_id, checkpoint_thread_id FROM quantum_runs WHERE work_id = ?1",
            [work_id.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(state, "paused");
    assert_eq!(resume_checkpoint_id, receipt.checkpoint_id);
    assert_eq!(checkpoint_thread_id, paused.checkpoint_thread_id);
    for table in [
        "quantum_run_checkpoints",
        "quantum_saver_manifests",
        "quantum_saver_manifest_entries",
    ] {
        let count: i64 = reader
            .query_row(
                &format!("SELECT COUNT(*) FROM {table} WHERE run_id = ?1"),
                [paused.id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert!(count > 0, "{table} was not populated");
    }
    let home = fixture._home;
    drop(fixture.store);
    let wal = source.with_file_name("index.sqlite-wal");
    assert!(wal.is_file(), "the product fixture must retain its WAL");
    let database_before = std::fs::read(&source).unwrap();
    let wal_before = std::fs::read(&wal).unwrap();
    std::fs::copy(&source, output.join("index.sqlite")).unwrap();
    std::fs::copy(&wal, output.join("index.sqlite-wal")).unwrap();
    let shm = source.with_file_name("index.sqlite-shm");
    if shm.is_file() {
        std::fs::copy(shm, output.join("index.sqlite-shm")).unwrap();
    }
    assert_eq!(std::fs::read(&source).unwrap(), database_before);
    assert_eq!(std::fs::read(&wal).unwrap(), wal_before);
    std::fs::write(
        output.join("fixture.json"),
        serde_json::to_vec(&json!({
            "work_id": work_id.as_str(),
            "run_id": paused.id.to_string(),
            "legacy_checkpoint_thread_id": paused.checkpoint_thread_id,
            "draft_revision": draft_revision,
        }))
        .unwrap(),
    )
    .unwrap();
    drop(reader);
    drop(home);
}
