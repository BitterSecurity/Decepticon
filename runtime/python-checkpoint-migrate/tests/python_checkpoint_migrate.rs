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
    drop(client);
    runtime.block_on(connection).unwrap();
}

fn system_seed_source(source: &std::path::Path) {
    let script = r#"
import pickle, sys
from datetime import datetime, timezone
from pathlib import Path
from uuid import UUID, uuid5
root = Path(sys.argv[1]); root.mkdir()
graph_ids = 'decepticon recon autohunt soundwave exploit finding_verifier finding_reporter postexploit analyst reverser contract_auditor cloud_hunter ad_operator phisher mobile_operator wireless_operator osint_operator iot_operator ics_operator forensicator supply_chain_operator'.split()
namespace = UUID('6ba7b821-9dad-11d1-80b4-00c04fd430c8')
now = datetime.now(timezone.utc)
assistants, versions = [], []
for graph_id in graph_ids:
    name = 'verifier' if graph_id == 'finding_verifier' else graph_id
    seed = {'assistant_id': uuid5(namespace, graph_id), 'graph_id': graph_id,
            'config': {}, 'context': {}, 'metadata': {'created_by': 'system'},
            'name': name, 'created_at': now, 'version': 1, 'description': None}
    assistants.append(dict(seed, updated_at=now))
    versions.append(seed)
files = {name: {} for name in ('.langgraph_checkpoint.1.pckl',
    '.langgraph_checkpoint.2.pckl', '.langgraph_checkpoint.3.pckl',
    '.langgraph_retry_counter.pckl', 'store.pckl', 'store.vectors.pckl')}
files['.langgraph_ops.pckl'] = {'runs': [], 'threads': [],
    'assistants': assistants, 'assistant_versions': versions, 'crons': []}
for name, data in files.items():
    (root / name).write_bytes(pickle.dumps(data, protocol=2))
"#;
    assert!(
        Command::new("python3")
            .args(["-c", script, source.to_str().unwrap()])
            .status()
            .unwrap()
            .success()
    );
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires a disposable empty PostgreSQL database named pcm_reentry_*"]
fn reentry_plan_checks_baseline_and_target_without_import() {
    let uri = std::env::var("DECEPTICON_REENTRY_PG_URI").expect("disposable PostgreSQL URI");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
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
            database.starts_with("pcm_reentry_"),
            "refuse non-fixture database"
        );
        let tables: i64 = client
            .query_one(
                "SELECT count(*) FROM pg_tables WHERE schemaname = 'public'",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(tables, 0, "refuse nonempty target");
        drop(client);
        connection.await.unwrap();
    });

    let dir = tempfile::tempdir().unwrap();
    let baseline = dir.path().join("baseline");
    let current = dir.path().join("current");
    system_seed_source(&baseline);
    let update = r#"
import pickle, sys
from datetime import datetime, timezone
from pathlib import Path
from uuid import UUID
root, thread_id = Path(sys.argv[1]), sys.argv[2]
path = root / '.langgraph_ops.pckl'
ops = pickle.loads(path.read_bytes())
now = datetime(2026, 12, 30, tzinfo=timezone.utc)
ops['threads'].append({'thread_id': thread_id, 'status': 'idle',
    'created_at': now, 'updated_at': now, 'state_updated_at': now,
    'metadata': {}, 'config': {}, 'values': {}, 'interrupts': None, 'error': None})
if len(sys.argv) > 3 and sys.argv[3] == 'with-run':
    baseline_run = thread_id.startswith('22222222-')
    run_id = UUID('44444444-4444-4444-8444-444444444444' if baseline_run else '11111111-1111-4111-8111-111111111111')
    ops['runs'].append({'run_id': run_id, 'thread_id': UUID(thread_id),
        'assistant_id': ops['assistants'][0]['assistant_id'],
        'created_at': now, 'updated_at': now, 'status': 'success',
        'metadata': {}, 'kwargs': {'input': 'fixture'},
        'multitask_strategy': 'reject'})
    retry = root / '.langgraph_retry_counter.pckl'
    counters = pickle.loads(retry.read_bytes())
    counters[run_id] = 3 if baseline_run else 1
    retry.write_bytes(pickle.dumps(counters, protocol=2))
path.write_bytes(pickle.dumps(ops, protocol=2))
"#;
    let original_id = "22222222-2222-4222-8222-222222222222";
    let new_id = "33333333-3333-4333-8333-333333333333";
    let append = |source: &std::path::Path, id: &str, with_run: bool| {
        assert!(
            Command::new("python3")
                .args([
                    "-c",
                    update,
                    source.to_str().unwrap(),
                    id,
                    if with_run { "with-run" } else { "without-run" },
                ])
                .status()
                .unwrap()
                .success()
        );
    };
    append(&baseline, original_id, true);
    let migrated = cli(&["migrate", baseline.to_str().unwrap(), &uri]);
    assert!(
        migrated.status.success(),
        "{}",
        String::from_utf8_lossy(&migrated.stderr)
    );
    fs::create_dir(&current).unwrap();
    for entry in fs::read_dir(&baseline).unwrap() {
        let entry = entry.unwrap();
        fs::copy(entry.path(), current.join(entry.file_name())).unwrap();
    }
    let separator = if uri.contains('?') { '&' } else { '?' };
    let read_only = format!("{uri}{separator}options=-cdefault_transaction_read_only%3Don");
    let recovery = [
        "check-retry-recovery",
        baseline.to_str().unwrap(),
        current.to_str().unwrap(),
        &read_only,
    ];
    let retry_path = current.join(".langgraph_retry_counter.pckl");
    let saved_counts = fs::read(&retry_path).unwrap();
    use std::os::unix::fs::{PermissionsExt, symlink};
    let output = tempfile::tempdir().unwrap();
    fs::set_permissions(output.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let stage = |parent: &std::path::Path| {
        cli(&[
            "stage-retry-recovery",
            recovery[1],
            recovery[2],
            recovery[3],
            parent.to_str().unwrap(),
        ])
    };
    let refused = |parent: &std::path::Path| {
        let result = stage(parent);
        assert!(!result.status.success() && result.stdout.is_empty());
    };
    refused(output.path());
    let present = cli(&recovery);
    assert!(!present.status.success());
    assert!(present.stdout.is_empty());
    let empty = b"\x80\x02}.";
    fs::write(&retry_path, empty).unwrap();
    let baseline_retry = baseline.join(".langgraph_retry_counter.pckl");
    // A perfectly decodable backup with a different attempt is not the
    // authenticated generation. A count of one must never be guessed.
    assert!(
        Command::new("python3")
            .args([
                "-c",
                r#"
import pickle, sys
from pathlib import Path
p=Path(sys.argv[1])
counts=pickle.loads(p.read_bytes())
assert list(counts.values()) == [3]
counts[next(iter(counts))]=1
p.write_bytes(pickle.dumps(counts,protocol=2))
"#,
                baseline_retry.to_str().unwrap()
            ])
            .status()
            .unwrap()
            .success()
    );
    refused(output.path());
    let wrong_backup = cli(&recovery);
    assert!(!wrong_backup.status.success() && wrong_backup.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&wrong_backup.stderr)
            .contains("SOURCE differs from migration receipt")
    );
    fs::write(&baseline_retry, &saved_counts).unwrap();
    let alias = dir.path().join("alias");
    symlink(output.path(), &alias).unwrap();
    refused(&alias);
    for parent in [&baseline, &current] {
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).unwrap();
        refused(parent);
    }
    fs::set_permissions(output.path(), fs::Permissions::from_mode(0o755)).unwrap();
    refused(output.path());
    fs::set_permissions(output.path(), fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(fs::read_dir(output.path()).unwrap().count(), 0);
    let mut copies = Vec::new();
    for _ in 0..2 {
        let result = stage(output.path());
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let relative = String::from_utf8(result.stdout).unwrap();
        assert!(
            relative.starts_with("python-checkpoint-migrate-")
                && relative.ends_with("/recovered\n")
        );
        let copy = output.path().join(relative.trim());
        assert!(cli(&["preflight", copy.to_str().unwrap()]).status.success());
        copies.push(copy);
    }
    assert_ne!(copies[0], copies[1]);
    for copy in &copies {
        assert_eq!(
            fs::metadata(copy).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::read_dir(copy).unwrap().count(),
            fs::read_dir(&current).unwrap().count()
        );
        for entry in fs::read_dir(&current).unwrap() {
            let entry = entry.unwrap();
            let expected = if entry.path() == retry_path {
                &baseline
            } else {
                &current
            };
            let file = copy.join(entry.file_name());
            assert_eq!(
                fs::metadata(&file).unwrap().permissions().mode() & 0o777,
                0o600
            );
            assert_eq!(
                fs::read(file).unwrap(),
                fs::read(expected.join(entry.file_name())).unwrap()
            );
        }
    }
    let recovered = cli(&recovery);
    assert!(
        recovered.status.success(),
        "{}",
        String::from_utf8_lossy(&recovered.stderr)
    );
    assert_eq!(
        recovered.stdout,
        b"temporary copy passed preflight with 1 baseline counter(s); no source or target writes\n"
    );
    assert_eq!(fs::read(&retry_path).unwrap(), empty);
    assert_eq!(
        fs::read(baseline.join(".langgraph_retry_counter.pckl")).unwrap(),
        saved_counts
    );
    assert!(
        !cli(&["preflight", current.to_str().unwrap()])
            .status
            .success()
    );
    fs::write(&retry_path, saved_counts).unwrap();
    append(&current, new_id, true);
    let args = [
        "plan-reentry",
        baseline.to_str().unwrap(),
        current.to_str().unwrap(),
        &read_only,
    ];
    let retry = current.join(".langgraph_retry_counter.pckl");
    let edit = |code: &str| {
        assert!(
            Command::new("python3")
                .args(["-c", code, current.to_str().unwrap()])
                .status()
                .unwrap()
                .success()
        );
    };
    edit(
        r#"
import pickle, sys
from pathlib import Path
from uuid import UUID
p = Path(sys.argv[1]) / '.langgraph_retry_counter.pckl'
counts = pickle.loads(p.read_bytes())
del counts[UUID('44444444-4444-4444-8444-444444444444')]
p.write_bytes(pickle.dumps(counts, protocol=2))
"#,
    );
    let current_bytes = fs::read(&retry).unwrap();
    let standalone = cli(&["preflight", current.to_str().unwrap()]);
    assert!(!standalone.status.success());
    assert!(String::from_utf8_lossy(&standalone.stderr).contains("no saved claim counter"));
    fs::write(&retry, b"\x80\x02}.").unwrap();
    refused(output.path());
    assert_eq!(fs::read_dir(output.path()).unwrap().count(), 2);
    let unrecoverable = cli(&recovery);
    assert!(!unrecoverable.status.success() && unrecoverable.stdout.is_empty());
    let missing_new = cli(&args);
    assert!(!missing_new.status.success());
    assert!(String::from_utf8_lossy(&missing_new.stderr).contains("no saved claim counter"));
    fs::write(&retry, &current_bytes).unwrap();
    let path = current.join(".langgraph_ops.pckl");
    let original_bytes = fs::read(&path).unwrap();
    edit(
        r#"
import pickle, sys
from pathlib import Path
from uuid import UUID
p = Path(sys.argv[1]) / '.langgraph_retry_counter.pckl'
counts = pickle.loads(p.read_bytes())
counts[UUID('44444444-4444-4444-8444-444444444444')] = 1
p.write_bytes(pickle.dumps(counts, protocol=2))
"#,
    );
    let conflict = cli(&args);
    assert!(!conflict.status.success());
    assert!(String::from_utf8_lossy(&conflict.stderr).contains("baseline run changed"));
    fs::write(&retry, &current_bytes).unwrap();
    edit(
        r#"
import pickle, sys
from pathlib import Path
p = Path(sys.argv[1]) / '.langgraph_ops.pckl'
ops = pickle.loads(p.read_bytes())
ops['runs'][0]['metadata'] = {'changed': True}
p.write_bytes(pickle.dumps(ops, protocol=2))
"#,
    );
    let changed_recovery = cli(&recovery);
    assert!(!changed_recovery.status.success() && changed_recovery.stdout.is_empty());
    assert!(String::from_utf8_lossy(&changed_recovery.stderr).contains("baseline run changed"));
    let changed = cli(&args);
    assert!(!changed.status.success());
    assert!(String::from_utf8_lossy(&changed.stderr).contains("baseline run changed"));
    assert!(changed.stdout.is_empty());
    fs::write(&path, &original_bytes).unwrap();
    // Reproduce one restart of v2.2.2's in-memory store. Its start_pool
    // removes system rows during iteration, leaving every second seed.
    // Registration appends a fresh version 1 for each absent assistant.
    edit(
        r#"
import pickle, sys
from datetime import timedelta
from pathlib import Path
p = Path(sys.argv[1]) / '.langgraph_ops.pckl'
ops = pickle.loads(p.read_bytes())
rows = ops['assistants']
recreated = rows[::2]
rows[:] = rows[1::2]
for old in recreated:
    when = old['created_at'] + timedelta(days=1)
    new = dict(old, created_at=when, updated_at=when)
    rows.append(new)
    ops['assistant_versions'].append({k:v for k,v in new.items() if k != 'updated_at'})
p.write_bytes(pickle.dumps(ops, protocol=2))
"#,
    );
    let regenerated = fs::read(&path).unwrap();
    let restarted = cli(&args);
    assert!(
        restarted.status.success(),
        "{}",
        String::from_utf8_lossy(&restarted.stderr)
    );
    assert!(
        String::from_utf8_lossy(&restarted.stdout)
            .contains("preserve 11 re-registered system version(s) separately")
    );
    assert_eq!(fs::read(&path).unwrap(), regenerated);
    for mutation in [
        "rows[-1]['config'] = {'secret': True}; versions[-1]['config'] = {'secret': True}",
        "versions[0]['name'] = 'private'",
        "versions[-1]['description'] = 'private'",
        "versions.reverse()",
        "rows[0], rows[1] = rows[1], rows[0]",
        "rows[-1]['updated_at'] = rows[0]['created_at']",
    ] {
        fs::write(&path, &regenerated).unwrap();
        edit(&format!(
            r#"
import pickle, sys
from pathlib import Path
p = Path(sys.argv[1]) / '.langgraph_ops.pckl'
ops = pickle.loads(p.read_bytes())
rows, versions = ops['assistants'], ops['assistant_versions']
{mutation}
p.write_bytes(pickle.dumps(ops, protocol=2))
"#
        ));
        let invalid = cli(&args);
        assert!(!invalid.status.success());
        assert!(invalid.stdout.is_empty());
        let error = String::from_utf8_lossy(&invalid.stderr);
        assert!(error.contains("outside independent threads"), "{error}");
        assert!(!error.contains("secret") && !error.contains("private"));
    }
    fs::write(&path, &original_bytes).unwrap();
    let eligible = cli(&args);
    assert!(
        eligible.status.success(),
        "{}",
        String::from_utf8_lossy(&eligible.stderr)
    );
    assert!(String::from_utf8_lossy(&eligible.stdout).contains("no re-entry writes"));
    assert!(String::from_utf8_lossy(&eligible.stdout).contains("1 terminal run(s)"));
    assert!(!String::from_utf8_lossy(&eligible.stdout).contains("migration receipt verified"));
    assert_eq!(fs::read(&retry).unwrap(), current_bytes);
    assert_eq!(fs::read(&path).unwrap(), original_bytes);
    let verified = cli(&["verify", baseline.to_str().unwrap(), &read_only]);
    assert!(verified.status.success(), "planner changed target");

    runtime.block_on(async {
        let (client, connection) = tokio_postgres::connect(&uri, tokio_postgres::NoTls)
            .await
            .unwrap();
        let connection = tokio::spawn(async move { connection.await.unwrap() });
        client
            .execute(
                "INSERT INTO lgs_run (run_id, thread_id, status, data) VALUES ($1, $2, 'success', '{}'::jsonb)",
                &[&"11111111-1111-4111-8111-111111111111", &original_id],
            )
            .await
            .unwrap();
        drop(client);
        connection.await.unwrap();
    });
    let run_collision = cli(&args);
    assert!(!run_collision.status.success());
    assert!(
        run_collision.stdout.is_empty(),
        "failed plan must not print success"
    );
    assert!(
        String::from_utf8_lossy(&run_collision.stderr)
            .contains("new SOURCE run collides with target data")
    );

    runtime.block_on(async {
        let (client, connection) = tokio_postgres::connect(&uri, tokio_postgres::NoTls)
            .await
            .unwrap();
        let connection = tokio::spawn(async move { connection.await.unwrap() });
        client
            .execute(
                "DELETE FROM lgs_run WHERE run_id=$1",
                &[&"11111111-1111-4111-8111-111111111111"],
            )
            .await
            .unwrap();
        client
            .execute(
                "INSERT INTO lgs_thread (thread_id, data, vals) SELECT $1, data, vals FROM lgs_thread WHERE thread_id=$2",
                &[&new_id, &original_id],
            )
            .await
            .unwrap();
        drop(client);
        connection.await.unwrap();
    });
    let collision = cli(&args);
    assert!(!collision.status.success());
    assert!(
        collision.stdout.is_empty(),
        "failed plan must not print success"
    );
    assert!(
        String::from_utf8_lossy(&collision.stderr)
            .contains("new SOURCE thread collides with target data")
    );

    // A journal-authenticated target change is valid for normal verification,
    // but must not silently merge with a second registration history.
    fs::write(&path, &regenerated).unwrap();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            use quantum_agent_api::meta::MetaStore;
            use quantum_agent_api::pg::PgMeta;
            let meta = PgMeta::connect_existing(&uri, 1).await.unwrap();
            let id = quantum_agent_api::state::default_assistant_id("decepticon");
            let changed = meta
                .assistant_update(&id, &mut |assistant| {
                    assistant.description = Some("private-target-marker".to_owned());
                    true
                })
                .await
                .unwrap()
                .unwrap();
            assert_eq!(changed.version, 2);
        });
    // Disjoint histories cannot excuse a colliding thread.
    let blocked = cli(&args);
    assert!(!blocked.status.success() && blocked.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&blocked.stderr)
            .contains("new SOURCE thread collides with target data"),
        "{}",
        String::from_utf8_lossy(&blocked.stderr)
    );
    runtime.block_on(async {
        let (client, connection) = tokio_postgres::connect(&uri, tokio_postgres::NoTls)
            .await
            .unwrap();
        let connection = tokio::spawn(async move { connection.await.unwrap() });
        assert_eq!(
            client
                .execute("DELETE FROM lgs_thread WHERE thread_id=$1", &[&new_id])
                .await
                .unwrap(),
            1
        );
        drop(client);
        connection.await.unwrap();
    });
    let separate = cli(&args);
    assert!(
        separate.status.success(),
        "{}",
        String::from_utf8_lossy(&separate.stderr)
    );
    assert_eq!(separate.stdout,b"keep 1 target description version(s) separately; no shared current selection\npreserve 11 re-registered system version(s) separately\nre-entry plan: 1 independent new thread(s), 1 terminal run(s); no re-entry writes\n");
    assert_eq!(fs::read(&path).unwrap(), regenerated);
    assert_eq!(fs::read(&retry).unwrap(), current_bytes);
    // A signed settings change is still a conflict, even if the description
    // extension on a different assistant was eligible for preservation.
    // Drop the pool's runtime and its connection tasks before requiring an idle database.
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            use quantum_agent_api::meta::MetaStore;
            use quantum_agent_api::pg::PgMeta;
            let meta = PgMeta::connect_existing(&uri, 1).await.unwrap();
            let id = quantum_agent_api::state::default_assistant_id("recon");
            let changed = meta
                .assistant_update(&id, &mut |a| {
                    a.config = serde_json::json!({"private-setting":true});
                    true
                })
                .await
                .unwrap()
                .unwrap();
            assert_eq!(changed.version, 2);
        });
    let target_conflict = cli(&args);
    assert!(!target_conflict.status.success());
    assert!(target_conflict.stdout.is_empty());
    let diagnostic = String::from_utf8_lossy(&target_conflict.stderr);
    assert!(
        !diagnostic.contains("private-target-marker") && !diagnostic.contains("private-setting")
    );
    assert!(
        diagnostic.contains(
            "target assistants=21/21/2[config,description,history_length,updated_at,version,versions] versions added=2 missing=0 modified=0"
        ),
        "{diagnostic}"
    );
    let verified = cli(&["verify", baseline.to_str().unwrap(), &read_only]);
    assert!(
        verified.status.success(),
        "target journal must remain valid"
    );

    // Use the framework writer and a separate read-only CLI process so a
    // stale catalog row cannot substitute for the actual checkpoint blobs.
    let chat = "22222222-2222-4222-8222-333333333333";
    let messages = serde_json::json!([{"type":"human","content":"private-probe"}]);
    let skills = serde_json::json!([{"name":"private-skill"}]);
    let id = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            use quantum_agent_checkpoint::base::{CheckpointConfig, Saver, empty_checkpoint};
            use quantum_agent_checkpoint::serde::Typed;
            use quantum_agent_checkpoint::value::CVal;
            use quantum_agent_checkpoint_postgres::PgSaver;
            let saver = Saver::new(PgSaver::connect(&uri, 1).await.unwrap());
            let mut cp = empty_checkpoint();
            for (key, val) in [("messages", &messages), ("skills_metadata", &skills)] {
                cp.channel_values
                    .insert(key.into(), Typed::channel(key, &CVal::json(val.clone())));
                cp.channel_versions
                    .insert(key.into(), serde_json::json!("1"));
            }
            let versions = cp.channel_versions.clone();
            saver
                .put_checkpoint(
                    &CheckpointConfig::new(chat, "", None),
                    cp,
                    &serde_json::json!({}),
                    &versions,
                )
                .await
                .unwrap()
                .checkpoint_id
                .unwrap()
        });
    let reference = serde_json::json!({"thread_id":chat,"checkpoint_id":id,"messages":quantum_agent_api::jsonfmt::lc(messages),"skills_metadata":skills});
    let check = |value: &serde_json::Value| {
        use std::io::Write;
        use std::process::Stdio;
        let mut child = Command::new(binary())
            .args(["check-retained-chat", &read_only])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(value.to_string().as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    };
    let retained = check(&reference);
    assert!(
        retained.status.success(),
        "{}",
        String::from_utf8_lossy(&retained.stderr)
    );
    assert_eq!(
        retained.stdout,
        b"retained root checkpoint matches candidate messages and skill metadata\n"
    );
    for (pointer, value) in [
        ("/messages/0/content", "private-edited"),
        ("/skills_metadata/0/name", "private-edited"),
        ("/checkpoint_id", original_id),
        ("/thread_id", new_id),
    ] {
        let mut changed = reference.clone();
        *changed.pointer_mut(pointer).unwrap() = serde_json::json!(value);
        let refused = check(&changed);
        assert!(!refused.status.success() && refused.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&refused.stderr).contains("private-"));
    }

    runtime.block_on(async {
        let (client, connection) = tokio_postgres::connect(&uri, tokio_postgres::NoTls)
            .await
            .unwrap();
        let connection = tokio::spawn(async move { connection.await.unwrap() });
        client
            .execute("INSERT INTO lgs_migrations (v) VALUES (41)", &[])
            .await
            .unwrap();
        drop(client);
        connection.await.unwrap();
    });
    for command in [
        vec!["verify", baseline.to_str().unwrap(), &uri],
        args.to_vec(),
    ] {
        let newer_schema = cli(&command);
        assert!(!newer_schema.status.success());
        assert!(
            newer_schema.stdout.is_empty(),
            "failed check must not print success"
        );
        assert!(
            String::from_utf8_lossy(&newer_schema.stderr)
                .contains("target schema has unpinned migrations")
        );
    }
    runtime.block_on(async {
        let (client, connection) = tokio_postgres::connect(&uri, tokio_postgres::NoTls)
            .await
            .unwrap();
        let connection = tokio::spawn(async move { connection.await.unwrap() });
        assert_eq!(
            client
                .execute("DELETE FROM lgs_migrations WHERE v=41", &[])
                .await
                .unwrap(),
            1
        );
        drop(client);
        connection.await.unwrap();
    });

    runtime.block_on(async {
        let (client, connection) = tokio_postgres::connect(&uri, tokio_postgres::NoTls)
            .await
            .unwrap();
        let connection = tokio::spawn(async move { connection.await.unwrap() });
        assert_eq!(
            client
                .execute("DELETE FROM lgs_migrations WHERE v=40", &[])
                .await
                .unwrap(),
            1
        );
        drop(client);
        connection.await.unwrap();
    });
    let older_verify = cli(&["verify", baseline.to_str().unwrap(), &uri]);
    assert!(!older_verify.status.success());
    assert!(
        String::from_utf8_lossy(&older_verify.stderr).contains("verification cannot upgrade it")
    );
    let older_schema = cli(&args);
    assert!(!older_schema.status.success());
    assert!(
        String::from_utf8_lossy(&older_schema.stderr).contains("verification cannot upgrade it")
    );
    runtime.block_on(async {
        let (client, connection) = tokio_postgres::connect(&uri, tokio_postgres::NoTls)
            .await
            .unwrap();
        let connection = tokio::spawn(async move { connection.await.unwrap() });
        let count: i64 = client
            .query_one("SELECT count(*) FROM lgs_migrations WHERE v=40", &[])
            .await
            .unwrap()
            .get(0);
        assert_eq!(
            count, 0,
            "verification must not apply the missing migration"
        );
        drop(client);
        connection.await.unwrap();
    });
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires a disposable empty PostgreSQL database named pcm_run_*"]
fn successful_v222_run_migrates_and_verifies_in_postgres() {
    use quantum_agent_api::meta::MetaStore;
    use quantum_agent_api::pg::PgMeta;
    use sha2::{Digest, Sha256};

    let uri = std::env::var("DECEPTICON_TERMINAL_RUN_PG_URI").expect("disposable PostgreSQL URI");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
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
            database.starts_with("pcm_run_"),
            "refuse non-fixture database"
        );
        let tables: i64 = client
            .query_one(
                "SELECT count(*) FROM pg_tables WHERE schemaname = 'public'",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(tables, 0, "refuse nonempty target");
        drop(client);
        connection.await.unwrap();
    });

    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    system_seed_source(&source);
    let fixture = r#"
import pickle, sys
from datetime import datetime, timezone
from pathlib import Path
from types import ModuleType
from uuid import UUID, uuid5
root = Path(sys.argv[1])
package = ModuleType('langgraph_api'); package.__path__ = []
metadata = ModuleType('langgraph_api.metadata')
exec('def incr_nodes(_, *, incr=1): pass', metadata.__dict__)
package.metadata = metadata
sys.modules['langgraph_api'] = package
sys.modules['langgraph_api.metadata'] = metadata
run_id = UUID('11111111-1111-4111-8111-111111111111')
thread_id = UUID('22222222-2222-4222-8222-222222222222')
assistant_id = uuid5(UUID('6ba7b821-9dad-11d1-80b4-00c04fd430c8'), 'decepticon')
now = datetime(2026, 12, 29, tzinfo=timezone.utc)
ops_path = root / '.langgraph_ops.pckl'
ops = pickle.loads(ops_path.read_bytes())
ops['threads'] = [{'thread_id': str(thread_id), 'status': 'idle',
                   'created_at': now, 'updated_at': now, 'state_updated_at': now,
                   'metadata': {}, 'config': {}, 'values': {},
                   'interrupts': None, 'error': None}]
ops['runs'] = [{'run_id': run_id, 'thread_id': thread_id,
                'assistant_id': assistant_id, 'created_at': now,
                'updated_at': now, 'status': 'success', 'metadata': {},
                'kwargs': {'input': 'fixture', 'config': {'configurable': {
                    '__pregel_node_finished': metadata.incr_nodes,
                    'thread_id': str(thread_id)}}},
                'multitask_strategy': 'reject'}]
ops_path.write_bytes(pickle.dumps(ops, protocol=2))
(root / '.langgraph_retry_counter.pckl').write_bytes(
    pickle.dumps({run_id: 2}, protocol=2))
"#;
    assert!(
        Command::new("python3")
            .args(["-c", fixture, source.to_str().unwrap()])
            .status()
            .unwrap()
            .success()
    );
    let names = [
        ".langgraph_checkpoint.1.pckl",
        ".langgraph_checkpoint.2.pckl",
        ".langgraph_checkpoint.3.pckl",
        ".langgraph_ops.pckl",
        ".langgraph_retry_counter.pckl",
        "store.pckl",
        "store.vectors.pckl",
    ];
    let source_hashes =
        names.map(|name| Sha256::digest(fs::read(source.join(name)).unwrap()).to_vec());
    let preflight = cli(&["preflight", source.to_str().unwrap()]);
    assert!(
        preflight.status.success(),
        "{}",
        String::from_utf8_lossy(&preflight.stderr)
    );
    let migrated = cli(&["migrate", source.to_str().unwrap(), &uri]);
    assert!(
        migrated.status.success(),
        "{}",
        String::from_utf8_lossy(&migrated.stderr)
    );
    assert!(String::from_utf8_lossy(&migrated.stdout).contains("empty-written 1"));
    let verified = cli(&["verify", source.to_str().unwrap(), &uri]);
    assert!(
        verified.status.success(),
        "{}",
        String::from_utf8_lossy(&verified.stderr)
    );
    assert_eq!(
        source_hashes,
        names.map(|name| Sha256::digest(fs::read(source.join(name)).unwrap()).to_vec())
    );
    runtime.block_on(async {
        let meta = PgMeta::connect(&uri, 1).await.unwrap();
        let run = meta
            .run_of_thread(
                "22222222-2222-4222-8222-222222222222",
                "11111111-1111-4111-8111-111111111111",
            )
            .await
            .unwrap()
            .expect("migrated run");
        assert_eq!(run.status.as_str(), "success");
        assert_eq!(run.attempt, 2);
        assert_eq!(run.kwargs["input"], "fixture");
        assert_eq!(
            run.kwargs["config"]["configurable"]["thread_id"],
            "22222222-2222-4222-8222-222222222222"
        );
        assert!(
            run.kwargs["config"]["configurable"]
                .get("__pregel_node_finished")
                .is_none()
        );
    });
    runtime.block_on(async {
        let (client, connection) = tokio_postgres::connect(&uri, tokio_postgres::NoTls)
            .await
            .unwrap();
        let connection = tokio::spawn(async move { connection.await.unwrap() });
        let changed = client
            .execute(
                "UPDATE lgs_run SET data = jsonb_set(data, '{attempt}', '9'::jsonb) WHERE run_id = $1",
                &[&"11111111-1111-4111-8111-111111111111"],
            )
            .await
            .unwrap();
        assert_eq!(changed, 1);
        drop(client);
        connection.await.unwrap();
    });
    let tampered = cli(&["verify", source.to_str().unwrap(), &uri]);
    assert!(!tampered.status.success());
    assert!(
        String::from_utf8_lossy(&tampered.stderr)
            .contains("migrated terminal run differs from SOURCE"),
        "{}",
        String::from_utf8_lossy(&tampered.stderr)
    );
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires a disposable empty PostgreSQL database named pcm_chat_*"]
fn readable_v222_thread_preserves_history_and_bridge_in_postgres() {
    use quantum_agent_api::meta::MetaStore;
    use quantum_agent_api::pg::PgMeta;
    use quantum_agent_checkpoint::base::{CheckpointConfig, Saver};
    use quantum_agent_checkpoint_postgres::PgSaver;
    use sha2::{Digest, Sha256};

    let uri =
        std::env::var("DECEPTICON_READABLE_THREAD_PG_URI").expect("disposable PostgreSQL URI");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let (client, connection) = tokio_postgres::connect(&uri, tokio_postgres::NoTls)
            .await
            .unwrap();
        let connection = tokio::spawn(async move { connection.await.unwrap() });
        let database: String = client
            .query_one("SELECT current_database()", &[])
            .await
            .unwrap()
            .get(0);
        assert!(database.starts_with("pcm_chat_"));
        let tables: i64 = client
            .query_one(
                "SELECT count(*) FROM pg_tables WHERE schemaname = 'public'",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(tables, 0, "refuse nonempty target");
        drop(client);
        connection.await.unwrap();
    });

    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    system_seed_source(&source);
    let fixture = r#"
import json, pickle, sys
from datetime import datetime, timezone
from pathlib import Path
root = Path(sys.argv[1])
thread_id = '22222222-2222-4222-8222-222222222222'
checkpoint_id = '1f201fb6-c942-62f5-8000-7d084ef00f1f'
now = datetime(2026, 12, 29, tzinfo=timezone.utc)
messages = [{'type':'human','content':'synthetic question','name':None},
            {'type':'ai','content':'synthetic answer','name':None}]
typed = lambda value: ('json', json.dumps(value, separators=(',', ':')).encode())
ops_path = root / '.langgraph_ops.pckl'
ops = pickle.loads(ops_path.read_bytes())
ops['threads'] = [{'thread_id':thread_id,'status':'idle','created_at':now,
                   'updated_at':now,'state_updated_at':now,
                   'metadata':{'graph_id':'decepticon'},'config':{},
                   'values':{'messages':messages,'engagement_name':'fixture'},
                   'interrupts':None,'error':None}]
ops_path.write_bytes(pickle.dumps(ops, protocol=2))
body = {'v':4,'id':checkpoint_id,'ts':now.isoformat(),
        'channel_values':{},'channel_versions':{'messages':'1','__pregel_tasks':'2'},
        'versions_seen':{},'updated_channels':[]}
metadata = {'source':'loop','step':2,'writes':{'fixture':{'messages':messages}}}
(root / '.langgraph_checkpoint.1.pckl').write_bytes(pickle.dumps({
    thread_id:{'':{checkpoint_id:(typed(body),typed(metadata),None)}}}, protocol=2))
(root / '.langgraph_checkpoint.3.pckl').write_bytes(pickle.dumps({
    (thread_id,'','messages','1'):typed(messages),
    (thread_id,'','__pregel_tasks','2'):('empty',b'')}, protocol=2))
"#;
    assert!(
        Command::new("python3")
            .args(["-c", fixture, source.to_str().unwrap()])
            .status()
            .unwrap()
            .success()
    );
    let names = [
        ".langgraph_checkpoint.1.pckl",
        ".langgraph_checkpoint.2.pckl",
        ".langgraph_checkpoint.3.pckl",
        ".langgraph_ops.pckl",
        ".langgraph_retry_counter.pckl",
        "store.pckl",
        "store.vectors.pckl",
    ];
    let source_hashes =
        names.map(|name| Sha256::digest(fs::read(source.join(name)).unwrap()).to_vec());
    for (action, args) in [
        ("preflight", vec!["preflight", source.to_str().unwrap()]),
        ("migrate", vec!["migrate", source.to_str().unwrap(), &uri]),
        ("verify", vec!["verify", source.to_str().unwrap(), &uri]),
    ] {
        let result = cli(&args);
        assert!(
            result.status.success(),
            "{action}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    assert_eq!(
        source_hashes,
        names.map(|name| Sha256::digest(fs::read(source.join(name)).unwrap()).to_vec())
    );
    let bridge_id = runtime.block_on(async {
        let meta = PgMeta::connect(&uri, 1).await.unwrap();
        let thread = meta
            .thread_get("22222222-2222-4222-8222-222222222222")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(thread.values.unwrap()["engagement_name"], "fixture");
        let saver = Saver::new(PgSaver::connect(&uri, 1).await.unwrap());
        let historical = saver
            .get_tuple(&CheckpointConfig::new(
                "22222222-2222-4222-8222-222222222222",
                "",
                Some("1f201fb6-c942-62f5-8000-7d084ef00f1f"),
            ))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            historical.metadata["writes"]["fixture"]["messages"][0]["content"],
            "synthetic question"
        );
        let current = saver
            .get_tuple(&CheckpointConfig::new(
                "22222222-2222-4222-8222-222222222222",
                "",
                None,
            ))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(current.metadata["decepticon_migration_bridge"], true);
        assert!(current.metadata.get("writes").is_none());
        assert_eq!(
            current.checkpoint.channel_values["engagement_name"].to_value(),
            "fixture"
        );
        assert!(
            !current
                .checkpoint
                .channel_values
                .contains_key("__pregel_tasks")
        );
        current.checkpoint.id
    });
    runtime.block_on(async {
        let (client, connection) = tokio_postgres::connect(&uri, tokio_postgres::NoTls)
            .await
            .unwrap();
        let connection = tokio::spawn(async move { connection.await.unwrap() });
        let row = client
            .query_one(
                "SELECT type, blob FROM checkpoint_blobs WHERE thread_id=$1 AND checkpoint_ns='' AND channel='__pregel_tasks' AND version='2'",
                &[&"22222222-2222-4222-8222-222222222222"],
            )
            .await
            .unwrap();
        assert_eq!(row.get::<_, String>(0), "empty");
        assert_eq!(row.get::<_, Vec<u8>>(1), Vec::<u8>::new());
        client
            .execute(
                "UPDATE checkpoint_blobs SET blob=$1 WHERE thread_id=$2 AND checkpoint_ns='' AND channel='__pregel_tasks' AND version='2'",
                &[&vec![1u8], &"22222222-2222-4222-8222-222222222222"],
            )
            .await
            .unwrap();
        drop(client);
        connection.await.unwrap();
    });
    let marker_tampered = cli(&["verify", source.to_str().unwrap(), &uri]);
    assert!(!marker_tampered.status.success());
    assert!(
        String::from_utf8_lossy(&marker_tampered.stderr)
            .contains("migrated empty channel marker differs from SOURCE")
    );
    runtime.block_on(async {
        let (client, connection) = tokio_postgres::connect(&uri, tokio_postgres::NoTls)
            .await
            .unwrap();
        let connection = tokio::spawn(async move { connection.await.unwrap() });
        client
            .execute(
                "UPDATE checkpoint_blobs SET blob=$1 WHERE thread_id=$2 AND checkpoint_ns='' AND channel='__pregel_tasks' AND version='2'",
                &[&Vec::<u8>::new(), &"22222222-2222-4222-8222-222222222222"],
            )
            .await
            .unwrap();
        drop(client);
        connection.await.unwrap();
    });
    let restored = cli(&["verify", source.to_str().unwrap(), &uri]);
    assert!(restored.status.success());
    runtime.block_on(async {
        let (client, connection) = tokio_postgres::connect(&uri, tokio_postgres::NoTls)
            .await
            .unwrap();
        let connection = tokio::spawn(async move { connection.await.unwrap() });
        let changed = client
            .execute(
                "UPDATE checkpoints SET metadata = metadata - 'decepticon_migration_bridge' WHERE thread_id=$1 AND checkpoint_ns='' AND checkpoint_id=$2",
                &[&"22222222-2222-4222-8222-222222222222", &bridge_id],
            )
            .await
            .unwrap();
        assert_eq!(changed, 1);
        drop(client);
        connection.await.unwrap();
    });
    let tampered = cli(&["verify", source.to_str().unwrap(), &uri]);
    assert!(!tampered.status.success());
    assert!(
        String::from_utf8_lossy(&tampered.stderr)
            .contains("migration bridge checkpoint differs from SOURCE plan")
    );

    let bad_source = dir.path().join("bad-source");
    fs::create_dir(&bad_source).unwrap();
    for name in names {
        fs::copy(source.join(name), bad_source.join(name)).unwrap();
    }
    let inject_nul = r#"
import json, pickle, sys
from pathlib import Path
path = Path(sys.argv[1]) / '.langgraph_checkpoint.1.pckl'
store = pickle.loads(path.read_bytes())
thread = store['22222222-2222-4222-8222-222222222222']['']
checkpoint_id = '1f201fb6-c942-62f5-8000-7d084ef00f1f'
body, metadata, parent = thread[checkpoint_id]
value = json.loads(metadata[1]); value['writes']['fixture']['invalid'] = '\x00'
thread[checkpoint_id] = (body, ('json', json.dumps(value).encode()), parent)
path.write_bytes(pickle.dumps(store, protocol=2))
"#;
    assert!(
        Command::new("python3")
            .args(["-c", inject_nul, bad_source.to_str().unwrap()])
            .status()
            .unwrap()
            .success()
    );
    let refused = cli(&["preflight", bad_source.to_str().unwrap()]);
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr)
            .contains("checkpoint metadata is not representable in target JSONB")
    );
    let refused = cli(&[
        "migrate",
        bad_source.to_str().unwrap(),
        "postgresql://synthetic@127.0.0.1:1/absent",
    ]);
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr)
            .contains("checkpoint metadata is not representable in target JSONB")
    );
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
fn v222_orphan_retry_count_is_refused_before_target_connection() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    system_seed_source(&source);
    let retry = include_bytes!("fixtures/v222_retry_uuid_protocol2.pckl");
    fs::write(source.join(".langgraph_retry_counter.pckl"), retry).unwrap();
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
fn v222_incomplete_run_is_refused_after_supported_pickle_shapes() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    system_seed_source(&source);
    let script = r#"
import pickle, sys, uuid
from pathlib import Path
root = Path(sys.argv[1])
run = {'run_id': uuid.UUID('12345678-1234-5678-1234-567812345678'),
       'status': 'pending', 'kwargs': {'input': b''}}
ops = pickle.loads((root / '.langgraph_ops.pckl').read_bytes())
ops['runs'] = [run]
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
            .contains("terminal run has unknown or missing fields"),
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
