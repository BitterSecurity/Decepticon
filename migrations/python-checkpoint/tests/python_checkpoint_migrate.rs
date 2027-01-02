//! CLI behavior of python_checkpoint_migrate that does not need Postgres.

use std::fs;
#[cfg(target_os = "linux")]
use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::process::Command;

fn binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_python_checkpoint_migrate"))
}

fn cli(args: &[&str]) -> std::process::Output {
    Command::new(binary())
        .args(args)
        .env("QUANTUM_ASSISTANT_JOURNAL_KEY_HEX", "11".repeat(32))
        .env("QUANTUM_STORE_JOURNAL_KEY_HEX", "22".repeat(32))
        .env("QUANTUM_CRON_AUTH_KEY_HEX", "33".repeat(32))
        .output()
        .expect("run python_checkpoint_migrate")
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires a disposable empty PostgreSQL database named pcm_schema_*"]
fn verify_rejects_schema_drift_without_applying_migrations() {
    let uri = std::env::var("DECEPTICON_SCHEMA_PG_URI").expect("disposable PostgreSQL URI");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (client, connection) = runtime.block_on(async {
        let (client, connection) = tokio_postgres::connect(&uri, tokio_postgres::NoTls)
            .await
            .unwrap();
        let connection = tokio::spawn(async move { connection.await.unwrap() });
        let database: String = client
            .query_one("SELECT current_database()", &[])
            .await
            .unwrap()
            .get(0);
        assert!(
            database.starts_with("pcm_schema_"),
            "refuse non-fixture database"
        );
        (client, connection)
    });
    let source = tempfile::tempdir().unwrap();
    for name in [
        ".langgraph_checkpoint.1.pckl",
        ".langgraph_checkpoint.2.pckl",
        ".langgraph_checkpoint.3.pckl",
        ".langgraph_ops.pckl",
        ".langgraph_retry_counter.pckl",
        "store.pckl",
        "store.vectors.pckl",
    ] {
        fs::write(source.path().join(name), b"\x80\x02}q\x00.").unwrap();
    }
    let verify = || cli(&["verify", source.path().to_str().unwrap(), &uri]);

    let missing = verify();
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("migration history is missing"));
    let table: Option<String> = runtime
        .block_on(client.query_one("SELECT to_regclass('public.lgs_migrations')::text", &[]))
        .unwrap()
        .get(0);
    assert!(table.is_none(), "verification created the migration table");

    runtime
        .block_on(client.batch_execute(
            "CREATE TABLE public.lgs_migrations (v integer PRIMARY KEY); \
             INSERT INTO public.lgs_migrations (v) SELECT generate_series(0, 39)",
        ))
        .unwrap();
    let older = verify();
    assert!(!older.status.success());
    assert!(String::from_utf8_lossy(&older.stderr).contains("verification cannot upgrade it"));
    let count: i64 = runtime
        .block_on(client.query_one("SELECT count(*) FROM public.lgs_migrations", &[]))
        .unwrap()
        .get(0);
    assert_eq!(count, 40, "verification applied the missing migration");

    runtime
        .block_on(client.batch_execute("INSERT INTO public.lgs_migrations (v) VALUES (40), (41)"))
        .unwrap();
    let newer = verify();
    assert!(!newer.status.success());
    assert!(String::from_utf8_lossy(&newer.stderr).contains("unpinned migrations"));
    let count: i64 = runtime
        .block_on(client.query_one("SELECT count(*) FROM public.lgs_migrations", &[]))
        .unwrap()
        .get(0);
    assert_eq!(count, 42, "verification altered the newer schema history");

    runtime
        .block_on(client.execute("DELETE FROM public.lgs_migrations WHERE v=41", &[]))
        .unwrap();
    let current = verify();
    assert!(
        !current.status.success(),
        "fixture has no migration receipt"
    );
    assert!(!String::from_utf8_lossy(&current.stderr).contains("target schema"));

    // A damaged table may no longer enforce the singleton receipt constraint.
    runtime
        .block_on(client.batch_execute(
            "CREATE TABLE public.decepticon_python_migration_receipt (\
                id integer, format_version integer, source_files jsonb); \
             INSERT INTO public.decepticon_python_migration_receipt VALUES \
                (1, 1, '[]'), (2, 2, '[]')",
        ))
        .unwrap();
    let reject_receipt = || {
        let result = verify();
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert_eq!(result.status.code(), Some(1), "verification must not panic");
        assert!(stderr.contains("migration receipt is malformed"));
        assert!(!stderr.contains("private-marker"));
    };
    reject_receipt();
    let count: i64 = runtime
        .block_on(client.query_one(
            "SELECT count(*) FROM public.decepticon_python_migration_receipt",
            &[],
        ))
        .unwrap()
        .get(0);
    assert_eq!(count, 2, "verification changed the receipt table");
    for sql in [
        "DELETE FROM public.decepticon_python_migration_receipt WHERE id = 1",
        "UPDATE public.decepticon_python_migration_receipt SET id=1",
        "UPDATE public.decepticon_python_migration_receipt SET id=2, format_version=1",
        "UPDATE public.decepticon_python_migration_receipt SET id=1, source_files=NULL",
        r#"UPDATE public.decepticon_python_migration_receipt SET source_files='"private-marker"'"#,
        "ALTER TABLE public.decepticon_python_migration_receipt ALTER COLUMN source_files TYPE text USING source_files::text",
    ] {
        runtime.block_on(client.batch_execute(sql)).unwrap();
        reject_receipt();
    }

    runtime
        .block_on(client.batch_execute(
            "ALTER TABLE public.lgs_migrations DROP CONSTRAINT lgs_migrations_pkey; \
             DELETE FROM public.lgs_migrations WHERE v=40; \
             INSERT INTO public.lgs_migrations (v) VALUES (39)",
        ))
        .unwrap();
    let duplicate = verify();
    assert!(!duplicate.status.success());
    assert!(
        String::from_utf8_lossy(&duplicate.stderr).contains("verification cannot upgrade it"),
        "a duplicate version must not hide a missing migration"
    );
    let counts: (i64, i64) = runtime
        .block_on(client.query_one(
            "SELECT count(*), count(DISTINCT v) FROM public.lgs_migrations",
            &[],
        ))
        .map(|row| (row.get(0), row.get(1)))
        .unwrap();
    assert_eq!(counts, (41, 40), "verification changed malformed history");
    runtime
        .block_on(client.batch_execute("INSERT INTO public.lgs_migrations (v) VALUES (40)"))
        .unwrap();
    let duplicate_only = verify();
    assert!(!duplicate_only.status.success());
    assert!(String::from_utf8_lossy(&duplicate_only.stderr).contains("duplicate versions"));
    let counts: (i64, i64) = runtime
        .block_on(client.query_one(
            "SELECT count(*), count(DISTINCT v) FROM public.lgs_migrations",
            &[],
        ))
        .map(|row| (row.get(0), row.get(1)))
        .unwrap();
    assert_eq!(counts, (42, 41), "verification changed duplicate history");
    runtime
        .block_on(client.batch_execute(
            "DELETE FROM public.lgs_migrations WHERE v=39; \
             INSERT INTO public.lgs_migrations (v) VALUES (39); \
             ALTER TABLE public.lgs_migrations ADD PRIMARY KEY (v)",
        ))
        .unwrap();

    runtime
        .block_on(client.batch_execute(
            "CREATE TABLE public.decepticon_python_migration_intent (\
                 id integer PRIMARY KEY, format_version integer NOT NULL, \
                 operation_id text NOT NULL, source_sha256 text NOT NULL, \
                 source_files jsonb NOT NULL, cluster_system_id text NOT NULL, \
                 database_oid text NOT NULL, database_name text NOT NULL, \
                 completed boolean NOT NULL); \
             INSERT INTO public.decepticon_python_migration_intent \
                 VALUES (1, 1, 'fixture', 'fixture', '[]'::jsonb, \
                         'fixture', 'fixture', 'fixture', false)",
        ))
        .unwrap();
    let incomplete = verify();
    assert!(!incomplete.status.success());
    assert!(
        String::from_utf8_lossy(&incomplete.stderr)
            .contains("migration intent is incomplete; preserve the original and partial target")
    );
    runtime
        .block_on(client.batch_execute(
            "UPDATE public.decepticon_python_migration_intent \
             SET completed = true, operation_id = 'private-test-marker'",
        ))
        .unwrap();
    let malformed = verify();
    assert!(!malformed.status.success());
    let error = String::from_utf8_lossy(&malformed.stderr);
    assert!(error.contains("migration intent is missing or malformed"));
    assert!(!error.contains("private-test-marker"));
    drop(client);
    runtime.block_on(connection).unwrap();
}

#[test]
fn inspect_refuses_a_missing_store() {
    let output = cli(&["inspect", "/tmp/pcm-missing-store-does-not-exist"]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("SOURCE is not a stopped .langgraph_api store")
            || stderr.contains("missing"),
        "{stderr}"
    );
}

#[test]
fn inspect_refuses_a_missing_ops_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(dir.path().join(".langgraph_checkpoint.1.pckl"), b"x").unwrap();
    let output = cli(&["inspect", dir.path().to_str().unwrap()]);
    assert!(!output.status.success());
}

#[test]
fn inspect_refuses_a_missing_checkpoint_shard() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(dir.path().join(".langgraph_ops.pckl"), b"x").unwrap();
    let output = cli(&["inspect", dir.path().to_str().unwrap()]);
    assert!(!output.status.success());
}

#[test]
fn inspect_requires_a_known_shard_even_for_a_partial_store() {
    let root = tempfile::tempdir().unwrap();
    let store = root.path().join(".langgraph_api");
    fs::create_dir(&store).unwrap();
    fs::write(store.join(".langgraph_ops.pckl"), b"ops").unwrap();
    for suffix in ["backup", "", "0", "01", "4", "2.old", "1", "2", "3"] {
        let path = store.join(format!(".langgraph_checkpoint.{suffix}.pckl"));
        fs::write(&path, b"checkpoint").unwrap();
        for dir in [root.path(), store.as_path()] {
            let output = cli(&["inspect", dir.to_str().unwrap()]);
            if matches!(suffix, "1" | "2" | "3") {
                assert!(output.status.success());
            } else {
                assert!(!output.status.success(), "accepted shard {suffix}");
                assert!(output.stdout.is_empty());
            }
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn inspect_prints_hashes_and_no_pickle_values() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join(".langgraph_checkpoint.1.pckl"),
        b"secret-bytes",
    )
    .unwrap();
    fs::write(dir.path().join(".langgraph_ops.pckl"), b"ops-bytes").unwrap();
    let output = cli(&["inspect", dir.path().to_str().unwrap()]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains(".langgraph_ops.pckl"));
    assert!(stdout.contains("sha256"));
    assert!(!stdout.contains("secret-bytes"));
    assert!(!stdout.contains("ops-bytes"));
}

#[cfg(target_os = "linux")]
#[test]
fn v222_orphan_retry_uuid_count_is_refused_before_target_connection() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    fs::create_dir(&source).unwrap();
    let empty_dict = b"\x80\x02}q\x00.";
    for name in [
        ".langgraph_checkpoint.1.pckl",
        ".langgraph_checkpoint.2.pckl",
        ".langgraph_checkpoint.3.pckl",
        "store.pckl",
        "store.vectors.pckl",
    ] {
        fs::write(source.join(name), empty_dict).unwrap();
    }
    let retry = include_bytes!("fixtures/v222_retry_uuid_protocol2.pckl");
    fs::write(source.join(".langgraph_retry_counter.pckl"), retry).unwrap();
    fs::write(
        source.join(".langgraph_ops.pckl"),
        include_bytes!("fixtures/v222_custom_disabled_cron_ops.pckl"),
    )
    .unwrap();
    let preflight = cli(&["preflight", source.to_str().unwrap()]);
    assert!(!preflight.status.success());
    assert!(
        String::from_utf8_lossy(&preflight.stderr)
            .contains("orphan retry counter needs a separate preservation mapping"),
        "{}",
        String::from_utf8_lossy(&preflight.stderr)
    );
    let output = cli(&[
        "migrate",
        source.to_str().unwrap(),
        "postgresql://synthetic@127.0.0.1:1/absent",
    ]);
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("orphan retry counter needs a separate preservation mapping"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fs::read(source.join(".langgraph_retry_counter.pckl")).unwrap(),
        retry
    );
}

#[cfg(target_os = "linux")]
#[test]
fn preflight_decodes_a_stopped_official_source_without_a_target() {
    let dir = tempfile::tempdir().unwrap();
    let empty_dict = b"\x80\x02}q\x00.";
    let ops = include_bytes!("fixtures/v222_custom_disabled_cron_ops.pckl");
    for name in [
        ".langgraph_checkpoint.1.pckl",
        ".langgraph_checkpoint.2.pckl",
        ".langgraph_checkpoint.3.pckl",
        ".langgraph_retry_counter.pckl",
        "store.pckl",
        "store.vectors.pckl",
    ] {
        fs::write(dir.path().join(name), empty_dict).unwrap();
    }
    fs::write(dir.path().join(".langgraph_ops.pckl"), ops).unwrap();
    let output = cli(&["preflight", dir.path().to_str().unwrap()]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("target was not contacted"));
    assert_eq!(
        fs::read(dir.path().join(".langgraph_ops.pckl")).unwrap(),
        ops
    );
}

#[test]
fn v222_nonempty_run_with_incomplete_roster_is_refused_before_target_connection() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    let script = r#"
import pickle, sys, uuid
from pathlib import Path
root = Path(sys.argv[1]); root.mkdir()
empty = pickle.dumps({}, protocol=2)
for name in ('.langgraph_checkpoint.1.pckl', '.langgraph_checkpoint.2.pckl',
             '.langgraph_checkpoint.3.pckl', '.langgraph_retry_counter.pckl',
             'store.pckl', 'store.vectors.pckl'):
    (root / name).write_bytes(empty)
run = {'run_id': uuid.UUID('12345678-1234-5678-1234-567812345678'),
       'status': 'pending', 'kwargs': {'input': b''}}
ops = {'runs': [run], 'threads': [], 'assistants': [],
       'assistant_versions': [], 'crons': []}
(root / '.langgraph_ops.pckl').write_bytes(pickle.dumps(ops, protocol=2))
"#;
    assert!(
        Command::new("python3")
            .args(["-c", script, source.to_str().unwrap()])
            .status()
            .unwrap()
            .success()
    );
    let original = fs::read(source.join(".langgraph_ops.pckl")).unwrap();
    let output = cli(&[
        "migrate",
        source.to_str().unwrap(),
        "postgresql://synthetic@127.0.0.1:1/absent",
    ]);
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("ops assistants or versions differ from the v2.2.2 system seeds"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fs::read(source.join(".langgraph_ops.pckl")).unwrap(),
        original
    );
}

#[test]
fn run_catalog_keeps_orphan_retry_attempts_without_exposing_payloads() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    let script = r#"
import pickle, sys, uuid
from datetime import datetime, timezone
from pathlib import Path
root = Path(sys.argv[1]); root.mkdir()
empty = pickle.dumps({}, protocol=2)
for name in ('.langgraph_checkpoint.1.pckl', '.langgraph_checkpoint.2.pckl',
             '.langgraph_checkpoint.3.pckl', 'store.pckl', 'store.vectors.pckl'):
    (root / name).write_bytes(empty)
live = uuid.UUID('12345678-1234-5678-1234-567812345678')
orphan = uuid.UUID('87654321-4321-8765-4321-876543218765')
thread = uuid.UUID('aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee')
assistant = uuid.UUID('11111111-2222-3333-4444-555555555555')
created = datetime(2026, 12, 29, tzinfo=timezone.utc)
ops = {'runs': [{'run_id': live, 'thread_id': thread,
                 'assistant_id': assistant, 'created_at': created,
                 'updated_at': created, 'status': 'pending',
                 'metadata': {'private': 'private-synthetic-metadata'},
                 'kwargs': {'input': 'private-synthetic-payload', 'empty': b''},
                 'multitask_strategy': 'reject'}],
       'threads': [], 'assistants': [], 'assistant_versions': [], 'crons': []}
(root / '.langgraph_ops.pckl').write_bytes(pickle.dumps(ops, protocol=2))
(root / '.langgraph_retry_counter.pckl').write_bytes(
    pickle.dumps({live: 2, orphan: 1}, protocol=2))
"#;
    assert!(
        Command::new("python3")
            .args(["-c", script, source.to_str().unwrap()])
            .status()
            .unwrap()
            .success()
    );
    let originals = fs::read_dir(&source)
        .unwrap()
        .map(|entry| {
            let path = entry.unwrap().path();
            (path.clone(), fs::read(path).unwrap())
        })
        .collect::<Vec<_>>();
    let output = cli(&["run-catalog", source.to_str().unwrap()]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["format"], "decepticon-v2.2.2-run-inventory-v1");
    assert_eq!(report["run_rows"][0]["status"], "pending");
    assert_eq!(report["run_rows"][0]["claimed_attempts"], 2);
    assert_eq!(report["counter_rows"][0]["present_in_runs"], true);
    assert_eq!(report["counter_rows"][1]["present_in_runs"], false);
    assert_eq!(report["counter_rows"][1]["claimed_attempts"], 1);
    assert!(!String::from_utf8_lossy(&output.stdout).contains("private-synthetic-payload"));
    assert!(!String::from_utf8_lossy(&output.stdout).contains("private-synthetic-metadata"));
    for (path, bytes) in originals {
        assert_eq!(fs::read(path).unwrap(), bytes);
    }
    let invalid = r#"
import pickle, sys
from pathlib import Path
path = Path(sys.argv[1]) / '.langgraph_ops.pckl'
ops = pickle.loads(path.read_bytes())
ops['runs'][0]['status'] = 'private-synthetic-status'
path.write_bytes(pickle.dumps(ops, protocol=2))
"#;
    assert!(
        Command::new("python3")
            .args(["-c", invalid, source.to_str().unwrap()])
            .status()
            .unwrap()
            .success()
    );
    let output = cli(&["run-catalog", source.to_str().unwrap()]);
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("run status is invalid"));
    assert!(!String::from_utf8_lossy(&output.stderr).contains("private-synthetic-status"));
    let invalid_retry = r#"
import pickle, sys
from pathlib import Path
root = Path(sys.argv[1])
ops_path = root / '.langgraph_ops.pckl'
ops = pickle.loads(ops_path.read_bytes())
ops['runs'][0]['status'] = 'pending'
ops_path.write_bytes(pickle.dumps(ops, protocol=2))
(root / '.langgraph_retry_counter.pckl').write_bytes(
    pickle.dumps({'private-synthetic-key': 1}, protocol=2))
"#;
    assert!(
        Command::new("python3")
            .args(["-c", invalid_retry, source.to_str().unwrap()])
            .status()
            .unwrap()
            .success()
    );
    let output = cli(&["run-catalog", source.to_str().unwrap()]);
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("retry key is not a UUID"));
    assert!(!String::from_utf8_lossy(&output.stderr).contains("private-synthetic-key"));

    let incomplete_run = r#"
import pickle, sys
from pathlib import Path
root = Path(sys.argv[1])
ops_path = root / '.langgraph_ops.pckl'
ops = pickle.loads(ops_path.read_bytes())
ops['runs'][0].pop('assistant_id')
ops_path.write_bytes(pickle.dumps(ops, protocol=2))
(root / '.langgraph_retry_counter.pckl').write_bytes(pickle.dumps({}, protocol=2))
"#;
    assert!(
        Command::new("python3")
            .args(["-c", incomplete_run, source.to_str().unwrap()])
            .status()
            .unwrap()
            .success()
    );
    let output = cli(&["run-catalog", source.to_str().unwrap()]);
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("run row is incomplete"));
}

#[cfg(target_os = "linux")]
#[test]
fn official_item_store_preflights_before_target_connection() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    let script = r#"
import pickle, sys
from pathlib import Path
root = Path(sys.argv[1]); root.mkdir()
for name in ('.langgraph_checkpoint.1.pckl', '.langgraph_checkpoint.2.pckl',
             '.langgraph_checkpoint.3.pckl', '.langgraph_retry_counter.pckl',
             'store.vectors.pckl'):
    (root / name).write_bytes(pickle.dumps({}, protocol=2))
(root / '.langgraph_ops.pckl').write_bytes(pickle.dumps({
    'runs': [], 'threads': [], 'assistants': [], 'assistant_versions': [], 'crons': []
}, protocol=2))
"#;
    assert!(
        Command::new("python3")
            .args(["-c", script, source.to_str().unwrap()])
            .status()
            .unwrap()
            .success()
    );
    let item_bytes = include_bytes!("fixtures/v222_item_store_protocol2.pckl");
    fs::write(source.join("store.pckl"), item_bytes).unwrap();
    let source_bytes = || {
        fs::read_dir(&source)
            .unwrap()
            .map(|entry| {
                let path = entry.unwrap().path();
                (
                    path.file_name().unwrap().to_owned(),
                    fs::read(path).unwrap(),
                )
            })
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    let before = source_bytes();
    let output = cli(&[
        "migrate",
        source.to_str().unwrap(),
        "postgresql://synthetic@127.0.0.1:1/absent",
    ]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    // Valid Item data passed auxiliary preflight; this minimal test's empty
    // assistant roster is deliberately insufficient for a full migration.
    assert!(
        stderr.contains("ops assistants or versions differ from the v2.2.2 system seeds"),
        "{stderr}"
    );
    assert_eq!(source_bytes(), before);

    let nonempty = Command::new("python3").args(["-c", "import pickle,sys; open(sys.argv[1], 'wb').write(pickle.dumps({'unknown': 1}, protocol=2))", source.join("store.vectors.pckl").to_str().unwrap()]).status().unwrap();
    assert!(nonempty.success());
    let vector_before = source_bytes();
    let refused = cli(&[
        "migrate",
        source.to_str().unwrap(),
        "postgresql://synthetic@127.0.0.1:1/absent",
    ]);
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr)
            .contains("store.vectors.pckl contains unmapped data")
    );
    assert_eq!(source_bytes(), vector_before);
    fs::write(
        source.join("store.vectors.pckl"),
        before
            .get(&std::ffi::OsString::from("store.vectors.pckl"))
            .unwrap(),
    )
    .unwrap();

    let nonempty = Command::new("python3").args(["-c", "import pickle,sys; open(sys.argv[1], 'wb').write(pickle.dumps({'unknown': 1}, protocol=2))", source.join(".langgraph_retry_counter.pckl").to_str().unwrap()]).status().unwrap();
    assert!(nonempty.success());
    let retry_before = source_bytes();
    let refused = cli(&[
        "migrate",
        source.to_str().unwrap(),
        "postgresql://synthetic@127.0.0.1:1/absent",
    ]);
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr)
            .contains("retry counter key is not a UUID; migration refused")
    );
    assert_eq!(source_bytes(), retry_before);
    fs::write(
        source.join(".langgraph_retry_counter.pckl"),
        before
            .get(&std::ffi::OsString::from(".langgraph_retry_counter.pckl"))
            .unwrap(),
    )
    .unwrap();

    let mut malformed = item_bytes.to_vec();
    let key_field = malformed
        .windows(3)
        .position(|part| part == b"key")
        .unwrap();
    malformed[key_field + 2] = b'z';
    fs::write(source.join("store.pckl"), &malformed).unwrap();
    let refused = cli(&[
        "migrate",
        source.to_str().unwrap(),
        "postgresql://synthetic@127.0.0.1:1/absent",
    ]);
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr)
            .contains("store.pckl Item slots are not the published five fields")
    );
    assert_eq!(fs::read(source.join("store.pckl")).unwrap(), malformed);
}

#[cfg(target_os = "linux")]
#[test]
fn catalog_reports_every_source_ordinal_without_raw_fields() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    let fixture = r#"
import pickle, sys
from datetime import datetime, timezone
from pathlib import Path
from uuid import UUID
root = Path(sys.argv[1]); root.mkdir()
aid = UUID('b4beb031-4e87-5408-99e1-66c7ab19cfeb')
now = datetime(2026, 12, 28, tzinfo=timezone.utc)
seed = {'assistant_id': aid, 'graph_id': 'decepticon',
        'config': {'api_key': 'secret-do-not-print'}, 'context': {},
        'metadata': {'created_by': 'system'}, 'name': 'decepticon',
        'description': None, 'version': 1, 'created_at': now}
current = dict(seed, updated_at=now)
edited = dict(seed, version=2, name='edited')
ops = {'runs': [], 'threads': [], 'assistants': [current],
       'assistant_versions': [seed, edited, dict(seed)], 'crons': []}
for name, data in {'.langgraph_ops.pckl': ops,
                   '.langgraph_checkpoint.1.pckl': {},
                   '.langgraph_checkpoint.2.pckl': {},
                   '.langgraph_checkpoint.3.pckl': {},
                   '.langgraph_retry_counter.pckl': {},
                   'store.pckl': {}, 'store.vectors.pckl': {}}.items():
    (root / name).write_bytes(pickle.dumps(data, protocol=2))
"#;
    assert!(
        Command::new("python3")
            .args(["-c", fixture, source.to_str().unwrap()])
            .status()
            .unwrap()
            .success()
    );
    let before = fs::read(source.join(".langgraph_ops.pckl")).unwrap();
    let output = cli(&["catalog", source.to_str().unwrap()]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!String::from_utf8_lossy(&output.stdout).contains("secret-do-not-print"));
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let versions = report["assistant_version_rows"].as_array().unwrap();
    assert_eq!(versions.len(), 3);
    assert_eq!(versions[0]["source_index"], 0);
    assert_eq!(versions[1]["source_index"], 1);
    assert_eq!(versions[2]["source_index"], 2);
    assert_eq!(versions[1]["old_api_get_versions_rank_unfiltered"], 0);
    assert_eq!(versions[0]["old_api_get_versions_rank_unfiltered"], 1);
    assert_eq!(versions[2]["old_api_get_versions_rank_unfiltered"], 2);
    assert_eq!(versions[0]["old_api_set_latest_first_match"], true);
    assert_eq!(versions[2]["old_api_set_latest_first_match"], false);
    assert_eq!(
        fs::read(source.join(".langgraph_ops.pckl")).unwrap(),
        before
    );
    fs::write(source.join("unknown.pckl"), b"unexpected").unwrap();
    let refused = cli(&["catalog", source.to_str().unwrap()]);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("exactly seven"));
    fs::remove_file(source.join("unknown.pckl")).unwrap();
    let mut writer = Command::new("sleep")
        .arg("30")
        .current_dir(&source)
        .spawn()
        .unwrap();
    let live = cli(&["catalog", source.to_str().unwrap()]);
    let _ = writer.kill();
    let _ = writer.wait();
    assert!(!live.status.success());
    assert!(String::from_utf8_lossy(&live.stderr).contains("SOURCE is live"));
}

#[cfg(target_os = "linux")]
#[test]
fn inspect_refuses_symlink_and_directory_entries() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::NamedTempFile::new().unwrap();
    fs::write(dir.path().join(".langgraph_ops.pckl"), b"ops").unwrap();
    symlink(
        outside.path(),
        dir.path().join(".langgraph_checkpoint.1.pckl"),
    )
    .unwrap();
    let linked = cli(&["inspect", dir.path().to_str().unwrap()]);
    assert!(!linked.status.success());
    assert!(String::from_utf8_lossy(&linked.stderr).contains("non-regular"));
    fs::remove_file(dir.path().join(".langgraph_checkpoint.1.pckl")).unwrap();
    fs::write(
        dir.path().join(".langgraph_checkpoint.1.pckl"),
        b"checkpoint",
    )
    .unwrap();
    fs::create_dir(dir.path().join("unreadable-subdir")).unwrap();
    let nested = cli(&["inspect", dir.path().to_str().unwrap()]);
    assert!(!nested.status.success());
    assert!(String::from_utf8_lossy(&nested.stderr).contains("non-regular"));
    fs::remove_dir(dir.path().join("unreadable-subdir")).unwrap();
    let alias = dir.path().join("alias");
    symlink(dir.path(), &alias).unwrap();
    let linked_directory = cli(&["inspect", alias.to_str().unwrap()]);
    assert!(!linked_directory.status.success());
    assert!(String::from_utf8_lossy(&linked_directory.stderr).contains("symlink"));
}

#[test]
fn migrate_refuses_a_live_writer_cwd() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(dir.path().join(".langgraph_checkpoint.1.pckl"), b"x").unwrap();
    fs::write(dir.path().join(".langgraph_ops.pckl"), b"ops").unwrap();
    let mut child = Command::new("sleep")
        .arg("30")
        .current_dir(dir.path())
        .spawn()
        .expect("live writer");
    let output = cli(&[
        "migrate",
        dir.path().to_str().unwrap(),
        "postgresql://pcm:pcm-local@127.0.0.1:1/absent",
    ]);
    let _ = child.kill();
    let _ = child.wait();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("SOURCE is live"), "{stderr}");
}

#[cfg(target_os = "linux")]
#[test]
fn migrate_decodes_duplicate_versions_before_target_connection() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    let fixture = r#"
import pickle, sys
from datetime import datetime, timezone
from pathlib import Path
from uuid import UUID, uuid5
root = Path(sys.argv[1]); root.mkdir()
graphs = 'decepticon recon autohunt soundwave exploit finding_verifier finding_reporter postexploit analyst reverser contract_auditor cloud_hunter ad_operator phisher mobile_operator wireless_operator osint_operator iot_operator ics_operator forensicator supply_chain_operator'.split()
namespace = UUID('6ba7b821-9dad-11d1-80b4-00c04fd430c8')
now = datetime(2026, 12, 28, tzinfo=timezone.utc)
assistants, versions = [], []
for graph in graphs:
    name = 'verifier' if graph == 'finding_verifier' else graph
    row = {'assistant_id': uuid5(namespace, graph), 'graph_id': graph,
           'config': {}, 'context': {}, 'metadata': {'created_by': 'system'},
           'name': name, 'description': None, 'version': 1, 'created_at': now}
    versions.append(row)
    assistants.append(dict(row, updated_at=now))
versions.append(dict(versions[0]))
ops = {'runs': [], 'threads': [], 'assistants': assistants,
       'assistant_versions': versions, 'crons': []}
for name, value in {'.langgraph_ops.pckl': ops,
                    '.langgraph_checkpoint.1.pckl': {},
                    '.langgraph_checkpoint.2.pckl': {},
                    '.langgraph_checkpoint.3.pckl': {},
                    '.langgraph_retry_counter.pckl': {},
                    'store.pckl': {}, 'store.vectors.pckl': {}}.items():
    (root / name).write_bytes(pickle.dumps(value, protocol=2))
"#;
    assert!(
        Command::new("python3")
            .args(["-c", fixture, source.to_str().unwrap()])
            .status()
            .unwrap()
            .success()
    );
    let before = fs::read(source.join(".langgraph_ops.pckl")).unwrap();
    let output = cli(&[
        "migrate",
        source.to_str().unwrap(),
        "postgresql://pcm:pcm@127.0.0.1:1/absent",
    ]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("decode failed"), "{stderr}");
    assert!(stderr.contains("error connecting to server"), "{stderr}");
    assert_eq!(
        fs::read(source.join(".langgraph_ops.pckl")).unwrap(),
        before
    );
}

#[cfg(target_os = "linux")]
#[test]
fn migrate_refuses_nested_assistant_nul_before_target_connection() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = r#"
import pickle, sys
from datetime import datetime, timezone
from pathlib import Path
from uuid import UUID, uuid5
root = Path(sys.argv[1]); root.mkdir()
graphs = 'decepticon recon autohunt soundwave exploit finding_verifier finding_reporter postexploit analyst reverser contract_auditor cloud_hunter ad_operator phisher mobile_operator wireless_operator osint_operator iot_operator ics_operator forensicator supply_chain_operator'.split()
namespace = UUID('6ba7b821-9dad-11d1-80b4-00c04fd430c8')
now = datetime(2026, 12, 28, tzinfo=timezone.utc)
assistants, versions = [], []
for graph in graphs:
    name = 'verifier' if graph == 'finding_verifier' else graph
    row = {'assistant_id': uuid5(namespace, graph), 'graph_id': graph,
           'config': {}, 'context': {}, 'metadata': {'created_by': 'system'},
           'name': name, 'description': None, 'version': 1, 'created_at': now}
    versions.append(row)
    assistants.append(dict(row, updated_at=now))
if sys.argv[2] == 'current':
    assistants[0]['config'] = {'nested': [{'key\x00name': 'value'}]}
else:
    versions[0]['name'] = 'name\x00suffix'
ops = {'runs': [], 'threads': [], 'assistants': assistants,
       'assistant_versions': versions, 'crons': []}
for name, value in {'.langgraph_ops.pckl': ops,
                    '.langgraph_checkpoint.1.pckl': {},
                    '.langgraph_checkpoint.2.pckl': {},
                    '.langgraph_checkpoint.3.pckl': {},
                    '.langgraph_retry_counter.pckl': {},
                    'store.pckl': {}, 'store.vectors.pckl': {}}.items():
    (root / name).write_bytes(pickle.dumps(value, protocol=2))
"#;
    for kind in ["current", "version"] {
        let source = dir.path().join(kind);
        assert!(
            Command::new("python3")
                .args(["-c", fixture, source.to_str().unwrap(), kind])
                .status()
                .unwrap()
                .success()
        );
        let before = fs::read(source.join(".langgraph_ops.pckl")).unwrap();
        let output = cli(&[
            "migrate",
            source.to_str().unwrap(),
            "postgresql://pcm:pcm@127.0.0.1:1/absent",
        ]);
        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("assistant JSON contains NUL unsupported by PostgreSQL JSONB"),
            "{kind}: {stderr}"
        );
        assert!(
            !stderr.contains("error connecting to server"),
            "{kind}: {stderr}"
        );
        assert_eq!(
            fs::read(source.join(".langgraph_ops.pckl")).unwrap(),
            before
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn migrate_refuses_unsupported_thread_before_writing_target() {
    let dir = tempfile::tempdir().expect("tempdir");
    let source = dir.path().join("source");
    let fixture = r#"
import pickle, sys
from collections import defaultdict
from datetime import datetime, timezone
from pathlib import Path
from uuid import UUID, uuid5
root = Path(sys.argv[1]); root.mkdir()
record = {'thread_id': 'synthetic-busy', 'status': 'busy',
          'created_at': '2026-12-27T00:00:00+00:00',
          'updated_at': '2026-12-27T00:00:00+00:00',
          'state_updated_at': '2026-12-27T00:00:00+00:00',
          'metadata': {}, 'config': {}, 'values': {},
          'interrupts': {}, 'error': None}
graph_ids = 'decepticon recon autohunt soundwave exploit finding_verifier finding_reporter postexploit analyst reverser contract_auditor cloud_hunter ad_operator phisher mobile_operator wireless_operator osint_operator iot_operator ics_operator forensicator supply_chain_operator'.split()
namespace = UUID('6ba7b821-9dad-11d1-80b4-00c04fd430c8')
now = datetime.now(timezone.utc)
assistants = []
versions = []
for graph_id in graph_ids:
    name = 'verifier' if graph_id == 'finding_verifier' else graph_id
    seed = {'assistant_id': uuid5(namespace, graph_id), 'graph_id': graph_id,
            'config': {}, 'context': {}, 'metadata': {'created_by': 'system'},
            'name': name, 'created_at': now, 'version': 1, 'description': None}
    assistants.append(dict(seed, updated_at=now))
    versions.append(seed)
factory = dict if sys.argv[2] == 'dict' else list
for name, data in {'.langgraph_ops.pckl': {'runs': [], 'threads': [record],
                      'assistants': assistants, 'assistant_versions': versions,
                      'crons': []},
                   '.langgraph_checkpoint.1.pckl': {'synthetic-busy': defaultdict(factory)},
                   '.langgraph_checkpoint.2.pckl': {},
                   '.langgraph_checkpoint.3.pckl': {},
                   '.langgraph_retry_counter.pckl': {},
                   'store.pckl': {},
                   'store.vectors.pckl': {}}.items():
    (root / name).write_bytes(pickle.dumps(data))
"#;
    assert!(
        Command::new("python3")
            .args(["-c", fixture, source.to_str().unwrap(), "dict"])
            .status()
            .expect("write synthetic pickle store")
            .success()
    );
    let before = fs::read(source.join(".langgraph_ops.pckl")).unwrap();
    let output = Command::new(binary())
        .args([
            "migrate",
            source.to_str().unwrap(),
            "postgresql://synthetic@127.0.0.1:1/unused",
        ])
        .output()
        .expect("run migrator");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("unsupported thread"), "{stderr}");
    assert!(stderr.contains("synthetic-busy: busy"), "{stderr}");
    assert_eq!(
        fs::read(source.join(".langgraph_ops.pckl")).unwrap(),
        before
    );
    let unsupported = dir.path().join("unsupported-factory");
    assert!(
        Command::new("python3")
            .args(["-c", fixture, unsupported.to_str().unwrap(), "list"])
            .status()
            .unwrap()
            .success()
    );
    let rejected = cli(&[
        "migrate",
        unsupported.to_str().unwrap(),
        "postgresql://synthetic@127.0.0.1:1/unused",
    ]);
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("unsupported defaultdict factory"));
}
