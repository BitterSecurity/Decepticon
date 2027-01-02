//! Read-only inventory of a stopped v3 WorkStore before a Thread migration.
//!
//! This crate never opens the source SQLite database with SQLite. It copies
//! the database and its WAL sidecars into a private temporary directory,
//! checks source bytes before and after, and queries only that copy.

#[cfg(feature = "http-readback")]
pub mod readback;

use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fmt, fs,
    io::{self, Read},
    path::{Path, PathBuf},
};

use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use uuid::Uuid;

const SCHEMA_VERSION: i64 = 10;
const WORK_COUNT_TABLES: &[&str] = &[
    "messages",
    "intake_turns",
    "roe_candidates",
    "roe_approvals",
    "roe_publications",
    "execution_intents",
    "sandbox_reconciliations",
    "sandbox_bindings",
];
const RUN_COUNT_TABLES: &[(&str, &str)] = &[
    ("quantum_run_attempts", "attempts"),
    ("quantum_run_events", "events"),
    ("quantum_run_checkpoints", "attested_checkpoints"),
    ("quantum_saver_manifests", "saver_manifests"),
    ("quantum_saver_manifest_entries", "saver_manifest_entries"),
    ("quantum_observation_commits", "observation_commits"),
];
const OTHER_KNOWN_TABLES: &[&str] = &[
    "works",
    "work_drafts",
    "intake_conversations",
    "quantum_runs",
    "checkpoints",
    "writes",
];

#[derive(Debug)]
pub enum InventoryError {
    Io(io::Error),
    Sql(rusqlite::Error),
    Invalid(String),
}

impl fmt::Display for InventoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "file access failed: {error}"),
            Self::Sql(error) => write!(f, "SQLite snapshot is invalid: {error}"),
            Self::Invalid(message) => f.write_str(message),
        }
    }
}

impl Error for InventoryError {}

impl From<io::Error> for InventoryError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<rusqlite::Error> for InventoryError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sql(error)
    }
}

pub type Result<T> = std::result::Result<T, InventoryError>;

fn invalid(message: impl Into<String>) -> InventoryError {
    InventoryError::Invalid(message.into())
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct SourceFingerprint {
    pub database_sha256: String,
    pub wal_sha256: Option<String>,
    pub shm_sha256: Option<String>,
    pub source_set_sha256: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct RunSummary {
    pub run_id: String,
    pub state: String,
    /// This is a local checkpoint-saver key, not an API Thread record.
    pub legacy_checkpoint_thread_id: String,
    pub has_resume_checkpoint: bool,
    pub counts: BTreeMap<String, u64>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct WorkSummary {
    pub work_id: String,
    pub state: String,
    pub draft_revision: Option<i64>,
    /// This UUID was created by WorkStore; it is not an API Thread record.
    pub legacy_intake_conversation_id: Option<String>,
    pub counts: BTreeMap<String, u64>,
    pub runs: Vec<RunSummary>,
    pub api_thread_mapping: &'static str,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Inventory {
    pub schema_version: i64,
    pub source: SourceFingerprint,
    /// Every SQLite user table is counted, including an unexpected table.
    pub table_counts: BTreeMap<String, u64>,
    pub unexpected_tables: Vec<String>,
    /// Rows whose Work, run or saver thread identity has no recorded owner.
    pub unlinked_rows: BTreeMap<String, u64>,
    pub foreign_key_violations: u64,
    pub source_needs_review: bool,
    pub duplicate_title_groups: u64,
    pub works: Vec<WorkSummary>,
}

fn sidecar(source: &Path, suffix: &str) -> PathBuf {
    let mut path = source.as_os_str().to_os_string();
    path.push(suffix);
    PathBuf::from(path)
}

fn digest_file(path: &Path, required: bool) -> Result<Option<String>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound && !required => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if !metadata.file_type().is_file() {
        return Err(invalid(
            "SQLite source and sidecars must be regular, unlinked files",
        ));
    }
    let mut file = fs::File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let size = file.read(&mut buffer)?;
        if size == 0 {
            break;
        }
        hash.update(&buffer[..size]);
    }
    Ok(Some(format!("{:x}", hash.finalize())))
}

fn fingerprint(source: &Path) -> Result<SourceFingerprint> {
    if fs::symlink_metadata(sidecar(source, "-journal")).is_ok() {
        return Err(invalid(
            "a rollback journal is present; stop the Work service first",
        ));
    }
    let database_sha256 = digest_file(source, true)?.expect("required database digest");
    let wal_sha256 = digest_file(&sidecar(source, "-wal"), false)?;
    let shm_sha256 = digest_file(&sidecar(source, "-shm"), false)?;
    let mut hash = Sha256::new();
    for (label, digest) in [
        ("database", Some(database_sha256.as_str())),
        ("wal", wal_sha256.as_deref()),
        ("shm", shm_sha256.as_deref()),
    ] {
        hash.update(label.as_bytes());
        hash.update([0]);
        hash.update(digest.unwrap_or("absent").as_bytes());
        hash.update([0]);
    }
    Ok(SourceFingerprint {
        database_sha256,
        wal_sha256,
        shm_sha256,
        source_set_sha256: format!("{:x}", hash.finalize()),
    })
}

fn verify_unchanged(source: &Path, expected: &SourceFingerprint) -> Result<()> {
    if fingerprint(source)? != *expected {
        return Err(invalid(
            "SQLite source changed during inventory; stop writers and retry",
        ));
    }
    Ok(())
}

fn copy_snapshot(source: &Path) -> Result<(TempDir, PathBuf, SourceFingerprint)> {
    let before = fingerprint(source)?;
    let directory = tempfile::tempdir()?;
    let copy = directory.path().join("index.sqlite");
    fs::copy(source, &copy)?;
    for (suffix, present) in [
        ("-wal", before.wal_sha256.is_some()),
        ("-shm", before.shm_sha256.is_some()),
    ] {
        if present {
            fs::copy(sidecar(source, suffix), sidecar(&copy, suffix))?;
        }
    }
    if fingerprint(&copy)? != before {
        return Err(invalid(
            "SQLite source changed while making the private snapshot",
        ));
    }
    verify_unchanged(source, &before)?;
    Ok((directory, copy, before))
}

fn require_table(connection: &Connection, name: &str, columns: &[&str]) -> Result<()> {
    // Every caller supplies a fixed compile-time table name.
    let mut statement = connection.prepare(&format!("PRAGMA table_info({name})"))?;
    let present = statement
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<rusqlite::Result<BTreeSet<_>>>()?;
    if columns.iter().any(|column| !present.contains(*column)) {
        return Err(invalid(format!(
            "v10 WorkStore table {name} has missing columns"
        )));
    }
    Ok(())
}

fn require_v10(connection: &Connection) -> Result<()> {
    let version: i64 = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version != SCHEMA_VERSION {
        return Err(invalid(format!(
            "expected WorkStore schema v10, found v{version}"
        )));
    }
    let mut statement = connection.prepare("PRAGMA quick_check")?;
    let checks = statement
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if checks != ["ok"] {
        return Err(invalid("SQLite snapshot failed quick_check"));
    }
    for (table, columns) in [
        ("works", &["id", "title", "state"][..]),
        ("work_drafts", &["work_id", "content", "revision"]),
        ("intake_conversations", &["work_id", "conversation_id"]),
        (
            "quantum_runs",
            &[
                "id",
                "work_id",
                "state",
                "checkpoint_thread_id",
                "resume_checkpoint_id",
            ],
        ),
        ("checkpoints", &["thread_id"]),
        ("writes", &["thread_id"]),
    ] {
        require_table(connection, table, columns)?;
    }
    for table in WORK_COUNT_TABLES {
        require_table(connection, table, &["work_id"])?;
    }
    for (table, _) in RUN_COUNT_TABLES {
        require_table(connection, table, &["run_id"])?;
    }
    Ok(())
}

fn count_for(connection: &Connection, table: &str, column: &str, value: &str) -> Result<u64> {
    // table and column come only from the fixed lists above.
    let count: i64 = connection.query_row(
        &format!("SELECT COUNT(*) FROM {table} WHERE {column} = ?1"),
        [value],
        |row| row.get(0),
    )?;
    u64::try_from(count).map_err(|_| invalid("negative SQLite row count"))
}

fn table_counts(connection: &Connection) -> Result<(BTreeMap<String, u64>, Vec<String>)> {
    let known = WORK_COUNT_TABLES
        .iter()
        .copied()
        .chain(RUN_COUNT_TABLES.iter().map(|(table, _)| *table))
        .chain(OTHER_KNOWN_TABLES.iter().copied())
        .collect::<BTreeSet<_>>();
    let mut statement = connection.prepare(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT GLOB 'sqlite_*' ORDER BY name",
    )?;
    let names = statement
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut counts = BTreeMap::new();
    let mut unexpected = Vec::new();
    for name in names {
        // This identifier is supplied by the database, not our fixed list.
        let escaped = name.replace('"', "\"\"");
        let count: i64 =
            connection.query_row(&format!("SELECT COUNT(*) FROM \"{escaped}\""), [], |row| {
                row.get(0)
            })?;
        counts.insert(
            name.clone(),
            u64::try_from(count).map_err(|_| invalid("negative SQLite row count"))?,
        );
        if !known.contains(name.as_str()) {
            unexpected.push(name);
        }
    }
    Ok((counts, unexpected))
}

fn unlinked_rows(connection: &Connection) -> Result<BTreeMap<String, u64>> {
    let mut counts = BTreeMap::new();
    for table in WORK_COUNT_TABLES.iter().copied().chain([
        "work_drafts",
        "intake_conversations",
        "quantum_runs",
    ]) {
        let count: i64 = connection.query_row(
            &format!(
                "SELECT COUNT(*) FROM {table} AS source \
                 WHERE NOT EXISTS (SELECT 1 FROM works AS owner WHERE owner.id = source.work_id)"
            ),
            [],
            |row| row.get(0),
        )?;
        if count > 0 {
            counts.insert(table.to_owned(), count as u64);
        }
    }
    for (table, _) in RUN_COUNT_TABLES {
        let count: i64 = connection.query_row(
            &format!(
                "SELECT COUNT(*) FROM {table} AS source \
                 WHERE NOT EXISTS (SELECT 1 FROM quantum_runs AS owner WHERE owner.id = source.run_id)"
            ),
            [],
            |row| row.get(0),
        )?;
        if count > 0 {
            counts.insert((*table).to_owned(), count as u64);
        }
    }
    for table in ["checkpoints", "writes"] {
        let count: i64 = connection.query_row(
            &format!(
                "SELECT COUNT(*) FROM {table} AS source \
                 WHERE NOT EXISTS (SELECT 1 FROM quantum_runs AS owner \
                 WHERE owner.checkpoint_thread_id = source.thread_id)"
            ),
            [],
            |row| row.get(0),
        )?;
        if count > 0 {
            counts.insert(table.to_owned(), count as u64);
        }
    }
    Ok(counts)
}

fn foreign_key_violations(connection: &Connection) -> Result<u64> {
    let mut statement = connection.prepare("PRAGMA foreign_key_check")?;
    let mut rows = statement.query([])?;
    let mut count = 0_u64;
    while rows.next()?.is_some() {
        count = count
            .checked_add(1)
            .ok_or_else(|| invalid("too many foreign key violations"))?;
    }
    Ok(count)
}

fn canonical_uuid(value: &str, label: &str) -> Result<()> {
    let id = Uuid::parse_str(value).map_err(|_| invalid(format!("invalid {label}")))?;
    if id.to_string() != value {
        return Err(invalid(format!("noncanonical {label}")));
    }
    Ok(())
}

fn read_inventory(connection: &Connection, source: SourceFingerprint) -> Result<Inventory> {
    require_v10(connection)?;
    let (table_counts, unexpected_tables) = table_counts(connection)?;
    let unlinked_rows = unlinked_rows(connection)?;
    let foreign_key_violations = foreign_key_violations(connection)?;
    let mut works = Vec::new();
    let mut titles = BTreeMap::<String, u64>::new();
    let mut statement = connection.prepare("SELECT id, title, state FROM works ORDER BY id")?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ))
    })?;
    for row in rows {
        let (work_id, title, state) = row?;
        let uuid = work_id
            .strip_prefix("work-")
            .ok_or_else(|| invalid("invalid WorkId prefix"))?;
        canonical_uuid(uuid, "WorkId")?;
        *titles.entry(title).or_default() += 1;
        let draft_revision = connection
            .query_row(
                "SELECT revision FROM work_drafts WHERE work_id = ?1",
                [&work_id],
                |row| row.get::<_, i64>(0),
            )
            .optional()?;
        if draft_revision.is_some_and(|revision| revision <= 0) {
            return Err(invalid("invalid draft revision"));
        }
        let legacy_intake_conversation_id = connection
            .query_row(
                "SELECT conversation_id FROM intake_conversations WHERE work_id = ?1",
                [&work_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        if let Some(id) = &legacy_intake_conversation_id {
            canonical_uuid(id, "legacy intake conversation ID")?;
        }
        let mut counts = BTreeMap::new();
        for table in WORK_COUNT_TABLES {
            counts.insert(
                (*table).to_owned(),
                count_for(connection, table, "work_id", &work_id)?,
            );
        }
        let mut runs = Vec::new();
        let mut run_statement = connection.prepare(
            "SELECT id, state, checkpoint_thread_id, resume_checkpoint_id \
             FROM quantum_runs WHERE work_id = ?1 ORDER BY id",
        )?;
        let run_rows = run_statement.query_map([&work_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
            ))
        })?;
        for run_row in run_rows {
            let (run_id, state, legacy_checkpoint_thread_id, resume_checkpoint_id) = run_row?;
            canonical_uuid(&run_id, "run ID")?;
            canonical_uuid(&legacy_checkpoint_thread_id, "legacy checkpoint thread ID")?;
            let mut run_counts = BTreeMap::new();
            for (table, label) in RUN_COUNT_TABLES {
                run_counts.insert(
                    (*label).to_owned(),
                    count_for(connection, table, "run_id", &run_id)?,
                );
            }
            run_counts.insert(
                "saver_checkpoints".into(),
                count_for(
                    connection,
                    "checkpoints",
                    "thread_id",
                    &legacy_checkpoint_thread_id,
                )?,
            );
            run_counts.insert(
                "saver_writes".into(),
                count_for(
                    connection,
                    "writes",
                    "thread_id",
                    &legacy_checkpoint_thread_id,
                )?,
            );
            runs.push(RunSummary {
                run_id,
                state,
                legacy_checkpoint_thread_id,
                has_resume_checkpoint: resume_checkpoint_id.is_some(),
                counts: run_counts,
            });
        }
        works.push(WorkSummary {
            work_id,
            state,
            draft_revision,
            legacy_intake_conversation_id,
            counts,
            runs,
            api_thread_mapping: "unresolved",
        });
    }
    let duplicate_title_groups = titles.values().filter(|count| **count > 1).count() as u64;
    Ok(Inventory {
        schema_version: SCHEMA_VERSION,
        source,
        source_needs_review: !unexpected_tables.is_empty()
            || !unlinked_rows.is_empty()
            || foreign_key_violations > 0,
        table_counts,
        unexpected_tables,
        unlinked_rows,
        foreign_key_violations,
        duplicate_title_groups,
        works,
    })
}

/// Inventory only a stopped WorkStore database. No API Thread is inferred.
pub fn inventory(source: &Path) -> Result<Inventory> {
    let (_directory, copy, before) = copy_snapshot(source)?;
    let result = (|| {
        let connection = Connection::open_with_flags(
            &copy,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        connection.pragma_update(None, "query_only", true)?;
        read_inventory(&connection, before.clone())
    })();
    // Verify the original even if the temporary copy was unreadable.
    verify_unchanged(source, &before)?;
    result
}

/// A proposed mapping is compared only with a read-back supplied by an
/// authenticated API caller. This pure check does not authenticate its input,
/// write a receipt, or mark any WorkStore row as migrated.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MappingCandidate {
    pub source_set_sha256: String,
    pub work_id: String,
    pub server_id: String,
    pub account_id: String,
    pub target_thread_id: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ThreadReadback {
    pub server_id: String,
    pub account_id: String,
    pub thread_id: String,
}

pub fn compare_readback_fields(
    inventory: &Inventory,
    candidate: &MappingCandidate,
    readback: Option<&ThreadReadback>,
) -> Result<()> {
    if inventory.source_needs_review {
        return Err(invalid(
            "source has unresolved rows, schema or integrity findings",
        ));
    }
    if candidate.source_set_sha256 != inventory.source.source_set_sha256
        || !inventory
            .works
            .iter()
            .any(|work| work.work_id == candidate.work_id)
    {
        return Err(invalid("mapping proposal does not name this source Work"));
    }
    if candidate.server_id.is_empty() || candidate.account_id.is_empty() {
        return Err(invalid("mapping requires a server and account identity"));
    }
    canonical_uuid(&candidate.target_thread_id, "target API Thread ID")?;
    let readback = readback.ok_or_else(|| invalid("target Thread read-back is unavailable"))?;
    if readback.server_id != candidate.server_id
        || readback.account_id != candidate.account_id
        || readback.thread_id != candidate.target_thread_id
    {
        return Err(invalid(
            "target Thread read-back does not match identity and account",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_a_changed_source_or_a_new_wal() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("index.sqlite");
        fs::write(&source, b"before").unwrap();
        let before = fingerprint(&source).unwrap();
        fs::write(&source, b"after").unwrap();
        assert!(verify_unchanged(&source, &before).is_err());

        fs::write(&source, b"before").unwrap();
        fs::write(sidecar(&source, "-wal"), b"new WAL").unwrap();
        assert!(verify_unchanged(&source, &before).is_err());
        fs::write(sidecar(&source, "-journal"), b"transaction").unwrap();
        assert!(fingerprint(&source).is_err());
    }
}
