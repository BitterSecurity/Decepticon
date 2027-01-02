"""Drive the built quantum_checkpoint_backup binary against a disposable Postgres.

Set QCKPT_ADMIN_URI to a postgres URI whose database can CREATE DATABASE.
Build first with scripts/dev-rust.sh +1.100 build --locked --bin quantum_checkpoint_backup.
"""

from __future__ import annotations

import json
import os
import subprocess
import tempfile
import time
import unittest
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
ADMIN = os.environ.get("QCKPT_ADMIN_URI", "")
TABLES = (
    "checkpoint_blobs",
    "checkpoint_writes",
    "checkpoints",
    "lgs_thread",
    "store",
)


def binary() -> Path:
    target = (
        os.environ.get("CARGO_TARGET_DIR")
        or subprocess.check_output(
            ["scripts/dev-rust.sh", "--print-target-dir"], cwd=ROOT, text=True
        ).strip()
    )
    path = Path(target)
    if not path.is_absolute():
        path = (ROOT / "runtime/quantum-agent" / path).resolve()
    return path / "debug/quantum_checkpoint_backup"


def db_uri(name: str) -> str:
    base, _, query = ADMIN.partition("?")
    prefix = base.rsplit("/", 1)[0]
    return f"{prefix}/{name}" + (f"?{query}" if query else "")


def psql(uri: str, sql: str) -> str:
    result = subprocess.run(
        ["psql", "--no-psqlrc", "-v", "ON_ERROR_STOP=1", "-At", "-d", uri, "-c", sql],
        capture_output=True,
        text=True,
        check=False,
    )
    if result.returncode:
        raise RuntimeError(result.stderr)
    return result.stdout.strip()


def create_database(name: str) -> None:
    psql(ADMIN, f'CREATE DATABASE "{name}"')


def drop_database(name: str) -> None:
    psql(ADMIN, f'DROP DATABASE IF EXISTS "{name}" WITH (FORCE)')


def seed(uri: str, marker: str) -> None:
    for table in TABLES:
        psql(uri, f'CREATE TABLE "{table}" (id TEXT PRIMARY KEY, body TEXT NOT NULL)')
        psql(uri, f"INSERT INTO \"{table}\" VALUES ('row', '{marker}')")


def archive_rows(uri: str, level: int) -> dict[str, str]:
    keys = {"snapshots": "revision", "originals": "revision, path"}
    if level >= 3:
        keys["source_copies"] = "revision, copy_id"
    return {
        table: psql(
            uri,
            f"SELECT row_to_json(t) FROM document_archive.{table} t ORDER BY {order}",
        )
        for table, order in keys.items()
    }


@unittest.skipUnless(ADMIN, "QCKPT_ADMIN_URI is required")
@unittest.skipUnless(os.uname().sysname == "Linux", "Linux only")
class QuantumCheckpointBackupTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.bin = binary()
        if not cls.bin.is_file():
            raise FileNotFoundError(f"missing {cls.bin}")

    def setUp(self) -> None:
        self.scratch = tempfile.TemporaryDirectory()
        self.addCleanup(self.scratch.cleanup)
        self.root = Path(self.scratch.name)
        suffix = uuid.uuid4().hex[:8]
        self.src = f"qckpt_src_{suffix}"
        self.dst = f"qckpt_dst_{suffix}"
        self.live = f"qckpt_live_{suffix}"
        create_database(self.src)
        self.addCleanup(drop_database, self.src)
        self.addCleanup(drop_database, self.dst)
        self.addCleanup(drop_database, self.live)
        seed(db_uri(self.src), "original")
        self.snapshot = self.root / "snap"

    def cli(self, *args: str, status: int = 0) -> subprocess.CompletedProcess[str]:
        result = subprocess.run(
            [self.bin, *args], capture_output=True, text=True, timeout=60, check=False
        )
        self.assertEqual(result.returncode, status, result.stderr + result.stdout)
        return result

    def test_backup_restore_keeps_source_and_refuses_unsafe_targets(self) -> None:
        src = db_uri(self.src)
        self.cli("backup", src, str(self.snapshot))
        inspect = self.cli("inspect", str(self.snapshot))
        payload = json.loads(inspect.stdout)
        self.assertEqual(payload["status"], "verified")
        self.assertEqual(payload["verified_scope"], "manifest_structure_and_dump_checksum")
        self.assertIs(payload["database_content_checked"], False)
        self.assertEqual(payload["source_database"], self.src)
        self.assertNotIn("original", inspect.stdout)
        self.cli("validate", src, str(self.snapshot))
        create_database(self.dst)
        restore = self.cli("restore", str(self.snapshot), db_uri(self.dst))
        self.assertIn(f"restored database {self.dst}", restore.stdout)
        self.assertIn("session checkpoints restored", restore.stdout)
        self.assertIn("Not restored:", restore.stdout)
        self.assertEqual(
            psql(db_uri(self.dst), "SELECT body FROM lgs_thread WHERE id = 'row'"),
            "original",
        )
        self.assertEqual(
            psql(src, "SELECT body FROM lgs_thread WHERE id = 'row'"),
            "original",
        )
        again = self.cli("restore", str(self.snapshot), db_uri(self.dst), status=1)
        self.assertIn("already has tables", again.stderr)
        self.cli("backup", src, str(self.snapshot), status=1)
        create_database(self.live)
        holder = subprocess.Popen(
            ["psql", "--no-psqlrc", "-d", db_uri(self.live), "-c", "SELECT pg_sleep(30)"],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        self.addCleanup(holder.kill)
        time.sleep(0.4)
        busy = self.cli("restore", str(self.snapshot), db_uri(self.live), status=1)
        self.assertIn("another session", busy.stderr)
        holder.kill()
        holder.wait(timeout=5)
        psql(
            db_uri(self.live),
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = current_database() AND pid <> pg_backend_pid()",
        )

    def test_v1_digest_tracks_public_rows_across_search_paths(self) -> None:
        src, dst = db_uri(self.src), db_uri(self.dst)
        psql(src, "CREATE SCHEMA archive")
        psql(src, "CREATE TABLE archive.store AS SELECT 'archived'::text AS body")
        psql(ADMIN, f'ALTER DATABASE "{self.src}" SET search_path = archive, public')
        self.cli("backup", src, str(self.snapshot))
        self.cli("validate", src, str(self.snapshot))

        # Restore with the default search path. Both schemas are in the dump.
        create_database(self.dst)
        self.cli("restore", str(self.snapshot), dst)
        self.assertEqual(psql(dst, "SELECT body FROM public.store"), "original")
        self.assertEqual(psql(dst, "SELECT body FROM archive.store"), "archived")

        # V1 only promises row checks for the public tables in its inventory.
        psql(src, "UPDATE archive.store SET body = 'other'")
        self.cli("validate", src, str(self.snapshot))
        psql(src, "UPDATE public.store SET body = 'changed'")
        failed = self.cli("validate", src, str(self.snapshot), status=1)
        self.assertIn("content digest", failed.stderr)

    def test_restore_refuses_tables_outside_public_before_writing(self) -> None:
        src, dst = db_uri(self.src), db_uri(self.dst)
        self.cli("backup", src, str(self.snapshot))
        create_database(self.dst)
        psql(dst, "CREATE SCHEMA pgnotes; CREATE TABLE pgnotes.saved AS SELECT 42 AS marker")
        failed = self.cli("restore", str(self.snapshot), dst, status=1)
        self.assertIn("already has tables", failed.stderr)
        self.assertNotIn("pgnotes", failed.stderr)
        self.assertEqual(failed.stdout, "")
        self.assertEqual(psql(dst, "SELECT marker FROM pgnotes.saved"), "42")
        self.assertEqual(
            psql(dst, "SELECT count(*) FROM pg_catalog.pg_tables WHERE schemaname = 'public'"), "0"
        )

    def test_restore_refuses_empty_partitioned_table_outside_public(self) -> None:
        dst = db_uri(self.dst)
        self.cli("backup", db_uri(self.src), str(self.snapshot))
        create_database(self.dst)
        psql(dst, "CREATE SCHEMA logs; CREATE TABLE logs.events (id int) PARTITION BY RANGE (id)")
        failed = self.cli("restore", str(self.snapshot), dst, status=1)
        self.assertIn("already has tables", failed.stderr)
        self.assertEqual(psql(dst, "SELECT count(*) FROM logs.events"), "0")
        self.assertEqual(psql(dst, "SELECT to_regclass('public.store') IS NULL"), "t")

    def test_document_archive_rows_survive_restore_at_each_migration(self) -> None:
        src, dst = db_uri(self.src), db_uri(self.dst)
        migrations = ROOT / "migrations/document-archive"
        inserts = (
            """
            INSERT INTO document_archive.snapshots (revision, document_count)
            VALUES (repeat('a', 40), 1);
            INSERT INTO document_archive.originals (revision, path, body)
            VALUES (repeat('a', 40), decode('ff0a', 'hex'), decode('000aff', 'hex'));
            """,
            """
            INSERT INTO document_archive.snapshots (revision, document_count, source_id)
            VALUES (repeat('b', 64), 1, '11111111-1111-1111-1111-111111111111');
            INSERT INTO document_archive.originals (revision, path, body)
            VALUES (repeat('b', 64), 'empty', '');
            """,
            """
            INSERT INTO document_archive.source_copies (revision, source_id, copy_id)
            SELECT revision, source_id, '22222222-2222-2222-2222-222222222222'
            FROM document_archive.snapshots WHERE source_id IS NOT NULL
            """,
        )
        for level, insert in enumerate(inserts, start=1):
            psql(src, (migrations / f"{level:03}.sql").read_text(encoding="utf-8"))
            psql(src, insert)
            snapshot = str(self.root / f"snap-{level}")
            before = archive_rows(src, level)
            self.cli("backup", src, snapshot)
            create_database(self.dst)
            self.cli("restore", snapshot, dst)
            self.assertEqual(archive_rows(dst, level), before, f"migration {level:03}")
            drop_database(self.dst)

        # V1 hashes public rows only. This independent comparison also sees archive changes.
        psql(src, "UPDATE document_archive.originals SET body = 'changed'")
        self.cli("validate", src, snapshot)
        self.assertNotEqual(archive_rows(src, level), before)

    def test_missing_database_does_not_echo_private_connection_details(self) -> None:
        # The disposable target does not exist yet. PostgreSQL names it on stderr.
        failed = self.cli("backup", db_uri(self.dst), str(self.snapshot), status=1)
        self.assertIn("psql failed", failed.stderr)
        self.assertNotIn(self.dst, failed.stderr)
        self.assertEqual(failed.stdout, "")
        self.assertFalse(self.snapshot.exists())

    def test_invalid_manifest_never_writes_or_echoes_input(self) -> None:
        src, dst = db_uri(self.src), db_uri(self.dst)
        self.cli("backup", src, str(self.snapshot))
        create_database(self.dst)
        path = self.snapshot / "manifest.json"
        original = json.loads(path.read_text())
        marker = "private-fixture-value"
        for field, value in (
            ("content_digest", "unknown"),
            ("tables", [*original["tables"], "store"]),
            ("dump_bytes", marker),
        ):
            with self.subTest(field=field):
                path.write_text(json.dumps({**original, field: value}))
                for args in (
                    ("inspect", self.snapshot),
                    ("validate", src, self.snapshot),
                    ("restore", self.snapshot, dst),
                ):
                    failed = self.cli(*map(str, args), status=1)
                    self.assertNotIn(marker, failed.stderr)
                    self.assertEqual(failed.stdout, "")
                self.assertEqual(
                    psql(dst, "SELECT count(*) FROM pg_tables WHERE schemaname = 'public'"), "0"
                )

    def test_restore_reports_content_mismatch_after_commit(self) -> None:
        src, dst = db_uri(self.src), db_uri(self.dst)
        self.cli("backup", src, str(self.snapshot))
        create_database(self.dst)
        path = self.snapshot / "manifest.json"
        manifest = json.loads(path.read_text())
        manifest["content_digest"] = "0" * 64
        path.write_text(json.dumps(manifest))
        failed = self.cli("restore", str(self.snapshot), dst, status=1)
        self.assertIn("after commit", failed.stderr)
        self.assertIn("new empty database", failed.stderr)
        self.assertNotIn("restored database", failed.stdout)
        self.assertEqual(psql(dst, "SELECT body FROM store"), "original")

    def test_restore_reports_inventory_mismatch_after_commit(self) -> None:
        src, dst = db_uri(self.src), db_uri(self.dst)
        self.cli("backup", src, str(self.snapshot))
        create_database(self.dst)
        path = self.snapshot / "manifest.json"
        manifest = json.loads(path.read_text())
        manifest["tables"].append("unrecorded_fixture")
        path.write_text(json.dumps(manifest))
        failed = self.cli("restore", str(self.snapshot), dst, status=1)
        self.assertIn("after commit", failed.stderr)
        self.assertNotIn("restored database", failed.stdout)
        self.assertEqual(psql(dst, "SELECT body FROM store"), "original")
        self.assertIn(
            "already has tables", self.cli("restore", str(self.snapshot), dst, status=1).stderr
        )

    def test_restore_rejects_lossy_snapshot_path_before_writing(self) -> None:
        src, dst = db_uri(self.src), db_uri(self.dst)
        self.cli("backup", src, str(self.snapshot))
        # A UTF-8 replacement character names a different, valid backup.
        other = self.root / "snap-\ufffd"
        psql(src, "UPDATE store SET body = 'other'")
        self.cli("backup", src, str(other))
        original = self.root / os.fsdecode(b"snap-\xff")
        self.snapshot.rename(original)
        create_database(self.dst)
        failed = self.cli("restore", str(original), dst, status=1)
        self.assertEqual(
            psql(dst, "SELECT count(*) FROM pg_tables WHERE schemaname = 'public'"), "0"
        )
        self.assertIn("UTF-8", failed.stderr)
        original.rename(self.snapshot)
        self.cli("restore", str(self.snapshot), dst)
        self.assertEqual(psql(dst, "SELECT body FROM store"), "original")

    def test_restore_error_rolls_back_created_tables_and_allows_retry(self) -> None:
        src, dst = db_uri(self.src), db_uri(self.dst)
        self.cli("backup", src, str(self.snapshot))
        create_database(self.dst)
        # A view passes the public-table preflight but conflicts with the last
        # table in this dump, after pg_restore has created earlier tables.
        psql(dst, "CREATE VIEW store AS SELECT 42 AS marker")
        failed = self.cli("restore", str(self.snapshot), dst, status=1)
        self.assertIn("pg_restore failed", failed.stderr)
        self.assertNotIn("restored database", failed.stdout)
        self.assertEqual(psql(dst, "SELECT marker FROM store"), "42")
        self.assertEqual(
            psql(dst, "SELECT count(*) FROM pg_tables WHERE schemaname = 'public'"), "0"
        )
        self.cli("validate", src, str(self.snapshot))

        psql(dst, "DROP VIEW store")
        self.cli("restore", str(self.snapshot), dst)
        for table in TABLES:
            self.assertEqual(psql(dst, f'SELECT body FROM "{table}"'), "original")

    def test_backup_refuses_a_live_source_and_validate_detects_change(self) -> None:
        src = db_uri(self.src)
        holder = subprocess.Popen(
            ["psql", "--no-psqlrc", "-d", src, "-c", "SELECT pg_sleep(30)"],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        self.addCleanup(holder.kill)
        time.sleep(0.4)
        busy = self.cli("backup", src, str(self.snapshot), status=1)
        self.assertIn("another session", busy.stderr)
        holder.kill()
        holder.wait(timeout=5)
        psql(
            src,
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = current_database() AND pid <> pg_backend_pid()",
        )
        self.cli("backup", src, str(self.snapshot))
        psql(src, "UPDATE lgs_thread SET body = 'changed' WHERE id = 'row'")
        changed = self.cli("validate", src, str(self.snapshot), status=1)
        self.assertIn("content digest", changed.stderr)
        dump = self.snapshot / "decepticon_quantum.dump"
        dump.write_bytes(dump.read_bytes() + b"x")
        corrupt = self.cli("inspect", str(self.snapshot), status=1)
        self.assertTrue(corrupt.stderr)


if __name__ == "__main__":
    unittest.main()
