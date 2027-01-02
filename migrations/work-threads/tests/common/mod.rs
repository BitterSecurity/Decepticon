use std::{fs, path::Path};

use rusqlite::Connection;

pub fn fixture(path: &Path) -> Connection {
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

pub fn source_bytes(path: &Path) -> Vec<(String, Vec<u8>)> {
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
