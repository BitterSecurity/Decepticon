"""Drive python_checkpoint_migrate against a disposable Postgres.

Set PCM_ADMIN_URI to a postgres URI whose database can CREATE DATABASE.
Set PYTHON_CHECKPOINT_MIGRATE_PYTHON to a Python that can import langgraph
when writing the fixture store. The migrate binary itself does not start Python.
Build first with scripts/dev-rust.sh +1.100 build --locked
--manifest-path ../python-checkpoint-migrate/Cargo.toml --bin python_checkpoint_migrate.
"""

from __future__ import annotations

import os
import pickle
import subprocess
import tempfile
import time
import unittest
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
ADMIN = os.environ.get("PCM_ADMIN_URI", "")
PYTHON = os.environ.get("PYTHON_CHECKPOINT_MIGRATE_PYTHON", os.environ.get("PYTHON", "python3"))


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
    return path / "debug/python_checkpoint_migrate"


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


def file_hashes(root: Path) -> dict[str, str]:
    import hashlib

    out = {}
    for path in sorted(root.iterdir()):
        if path.is_file():
            out[path.name] = hashlib.sha256(path.read_bytes()).hexdigest()
    return out


WRITE_STORE = r"""
import pickle
import sys
from datetime import datetime, timezone
from pathlib import Path
from uuid import UUID, uuid5

from langchain_core.messages import AIMessage, HumanMessage
from langgraph.checkpoint.serde.jsonplus import JsonPlusSerializer

root = Path(sys.argv[1])
thread_id = sys.argv[2]
checkpoint_id = sys.argv[3]
serde = JsonPlusSerializer()
version = "00000000000000000000000000000001.0.1"
messages = [HumanMessage(content="fixture question"), AIMessage(content="fixture answer")]
search_state = {"query": "fixture search"}
checkpoint = {
    "v": 4,
    "id": checkpoint_id,
    "ts": "2026-12-26T00:00:00+00:00",
    "channel_versions": {"messages": version, "search_state": version},
    "versions_seen": {"SearchRuntimeMiddleware.after_model": {"messages": version}},
    "updated_channels": None,
}
metadata = {
    "source": "update",
    "step": 0,
    "thread_id": thread_id,
    "graph_id": "decepticon",
}
storage = {
    thread_id: {
        "": {
            checkpoint_id: (serde.dumps_typed(checkpoint), serde.dumps_typed(metadata), None)
        }
    }
}
blobs = {
    (thread_id, "", "messages", version): serde.dumps_typed(messages),
    (thread_id, "", "search_state", version): serde.dumps_typed(search_state),
}
graph_ids = "decepticon recon autohunt soundwave exploit finding_verifier finding_reporter postexploit analyst reverser contract_auditor cloud_hunter ad_operator phisher mobile_operator wireless_operator osint_operator iot_operator ics_operator forensicator supply_chain_operator".split()
namespace = UUID("6ba7b821-9dad-11d1-80b4-00c04fd430c8")
now = datetime.now(timezone.utc)
assistants = []
versions = []
for graph_id in graph_ids:
    name = "verifier" if graph_id == "finding_verifier" else graph_id
    seed = {"assistant_id": uuid5(namespace, graph_id), "graph_id": graph_id,
            "config": {}, "context": {}, "metadata": {"created_by": "system"},
            "name": name, "created_at": now, "version": 1, "description": None}
    assistants.append(dict(seed, updated_at=now))
    versions.append(seed)
ops = {
    "runs": [],
    "threads": [
        {
            "thread_id": thread_id,
            "created_at": "2026-12-26T00:00:00+00:00",
            "updated_at": "2026-12-26T00:00:00+00:00",
            "state_updated_at": "2026-12-26T00:00:00+00:00",
            "metadata": {"graph_id": "decepticon"},
            "status": "idle",
            "config": {},
            "values": {
                "messages": messages,
                "search_state": search_state,
                "authorization_confirmed": False,
            },
            "interrupts": {},
            "error": None,
        }
    ],
    "assistants": assistants,
    "assistant_versions": versions,
    "crons": [],
}
root.mkdir(parents=True, exist_ok=True)
(root / ".langgraph_checkpoint.1.pckl").write_bytes(pickle.dumps(storage))
(root / ".langgraph_checkpoint.2.pckl").write_bytes(pickle.dumps({}))
(root / ".langgraph_checkpoint.3.pckl").write_bytes(pickle.dumps(blobs))
(root / ".langgraph_ops.pckl").write_bytes(pickle.dumps(ops))
(root / ".langgraph_retry_counter.pckl").write_bytes(pickle.dumps({}))
(root / "store.pckl").write_bytes(pickle.dumps({}))
(root / "store.vectors.pckl").write_bytes(pickle.dumps({}))
"""

MUTATE_OPS = r"""
import pickle
import sys
import uuid
from pathlib import Path

path = Path(sys.argv[1])
suffix = sys.argv[2]
data = pickle.loads(path.read_bytes())
if suffix == "custom_assistant":
    custom = dict(data["assistants"][0])
    custom["assistant_id"] = uuid.uuid4()
    custom["version"] = 2
    custom["name"] = "custom-v2"
    custom["config"] = {"configurable": {"qa": "second"}}
    custom["context"] = {"qa": "second"}
    custom["metadata"] = {"qa": "custom"}
    data["assistants"].append(custom)
    version = dict(data["assistant_versions"][0])
    version["assistant_id"] = custom["assistant_id"]
    version["metadata"] = {"qa": "first"}
    version["name"] = "custom-v1"
    data["assistant_versions"].append(version)
    second = {key: value for key, value in custom.items() if key != "updated_at"}
    second["created_at"] = custom["updated_at"]
    data["assistant_versions"].append(second)
elif suffix == "orphan_custom_version":
    version = dict(data["assistant_versions"][0])
    version["assistant_id"] = uuid.uuid4()
    data["assistant_versions"].append(version)
elif suffix in ("custom_non_json", "custom_missing_version", "custom_v5"):
    custom = dict(data["assistants"][0])
    custom["assistant_id"] = (
        uuid.uuid5(uuid.NAMESPACE_DNS, "not-a-v2-auto-created-id")
        if suffix == "custom_v5" else uuid.uuid4()
    )
    if suffix == "custom_non_json":
        custom["config"] = {"payload": b"not-json"}
    data["assistants"].append(custom)
    if suffix != "custom_missing_version":
        version = dict(data["assistant_versions"][0])
        version["assistant_id"] = custom["assistant_id"]
        data["assistant_versions"].append(version)
elif suffix == "unsupported_custom_graph":
    custom = dict(data["assistants"][0])
    custom["assistant_id"] = uuid.uuid4()
    custom["graph_id"] = "unregistered_graph"
    data["assistants"].append(custom)
    version = dict(data["assistant_versions"][0])
    version["assistant_id"] = custom["assistant_id"]
    version["graph_id"] = "unregistered_graph"
    data["assistant_versions"].append(version)
elif suffix == "modified_default":
    data["assistants"][0]["metadata"]["user_note"] = "preserve"
elif suffix == "modified_version":
    data["assistant_versions"][0]["name"] = "user-edited"
elif suffix in ("cron", "run"):
    data["crons" if suffix == "cron" else "runs"].append({"user": "private-ops-marker"})
elif suffix == "unknown_ops":
    data["unmapped"] = {"user": "record"}
elif suffix == "unknown_empty_thread_value":
    data["threads"][0]["values"]["unknown_empty"] = {}
elif suffix == "row_checkpoint_drift":
    data["threads"][0]["values"]["messages"] = []
elif suffix == "bad_ops_shape":
    data["assistants"] = {}
path.write_bytes(pickle.dumps(data))
"""


def write_store(root: Path, thread_id: str, checkpoint_id: str) -> None:
    subprocess.run(
        [PYTHON, "-c", WRITE_STORE, str(root), thread_id, checkpoint_id],
        check=True,
    )


@unittest.skipUnless(ADMIN, "PCM_ADMIN_URI is required")
@unittest.skipUnless(os.uname().sysname == "Linux", "Linux only")
class PythonCheckpointMigrateTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.bin = binary()
        if not cls.bin.is_file():
            raise FileNotFoundError(f"missing {cls.bin}")
        probe = subprocess.run(
            [PYTHON, "-c", "from langgraph.checkpoint.serde.jsonplus import JsonPlusSerializer"],
            capture_output=True,
            text=True,
            check=False,
        )
        if probe.returncode:
            raise unittest.SkipTest("langgraph JsonPlusSerializer is required")

    def setUp(self) -> None:
        self.scratch = tempfile.TemporaryDirectory()
        self.addCleanup(self.scratch.cleanup)
        self.root = Path(self.scratch.name)
        suffix = uuid.uuid4().hex[:8]
        self.dst = f"pcm_dst_{suffix}"
        self.busy = f"pcm_busy_{suffix}"
        self.addCleanup(drop_database, self.dst)
        self.addCleanup(drop_database, self.busy)
        self.thread_id = str(uuid.uuid4())
        # A fixed valid v6 source ID lets the migrator derive the deterministic
        # next-tick bridge ID; every test uses a fresh database.
        self.checkpoint_id = "1f201fb6-c942-62f5-8000-7d084ef00f1f"
        self.source = self.root / "store"
        write_store(self.source, self.thread_id, self.checkpoint_id)
        self.before = file_hashes(self.source)

    def cli(
        self, *args: str, status: int = 0, hide_python: bool = False
    ) -> subprocess.CompletedProcess[str]:
        env = os.environ.copy()
        env["QUANTUM_ASSISTANT_JOURNAL_KEY_HEX"] = "11" * 32
        env["QUANTUM_STORE_JOURNAL_KEY_HEX"] = "22" * 32
        env["QUANTUM_CRON_AUTH_KEY_HEX"] = "33" * 32
        if hide_python:
            stub = Path(self.scratch.name) / "no-python"
            stub.mkdir(exist_ok=True)
            for name in ("python3", "python"):
                path = stub / name
                path.write_text("#!/bin/sh\necho python started >&2\nexit 99\n")
                path.chmod(0o755)
            env["PATH"] = f"{stub}:/usr/bin:/bin"
            env["PYTHON_CHECKPOINT_MIGRATE_PYTHON"] = str(stub / "python3")
        result = subprocess.run(
            [self.bin, *args], capture_output=True, text=True, timeout=60, check=False, env=env
        )
        self.assertEqual(result.returncode, status, result.stderr + result.stdout)
        return result

    def test_inspect_refuses_missing_files_and_prints_no_values(self) -> None:
        missing = self.cli("inspect", str(self.root / "absent"), status=1)
        self.assertTrue(missing.stderr)
        empty = self.root / "empty"
        empty.mkdir()
        refused = self.cli("inspect", str(empty), status=1)
        self.assertTrue(refused.stderr)
        inspect = self.cli("inspect", str(self.source), hide_python=True)
        self.assertIn(".langgraph_ops.pckl", inspect.stdout)
        self.assertIn("sha256", inspect.stdout)
        self.assertNotIn("fixture question", inspect.stdout)
        self.assertNotIn("fixture search", inspect.stdout)
        self.assertEqual(file_hashes(self.source), self.before)

    def test_migrate_keeps_ids_and_refuses_unsafe_targets(self) -> None:
        create_database(self.dst)
        target = db_uri(self.dst)
        missing_history = self.cli("verify", str(self.source), target, status=1)
        self.assertIn("target schema migration history is missing", missing_history.stderr)
        self.assertNotIn("migration receipt verified", missing_history.stdout)
        self.assertEqual(
            psql(target, "SELECT count(*) FROM pg_tables WHERE schemaname = 'public'"), "0"
        )
        self.assertEqual(file_hashes(self.source), self.before)

        # The same database must still be usable after read-only verification.
        migrated = self.cli("migrate", str(self.source), target, hide_python=True)
        self.assertIn(f"migrated database {self.dst}", migrated.stdout)
        self.assertIn("migrated-readable 1", migrated.stdout)
        self.assertIn("SOURCE not modified", migrated.stdout)
        self.assertIn("default Compose not switched", migrated.stdout)
        self.assertIn("resume uses Quantum POST /threads/{thread_id}/runs", migrated.stdout)
        self.assertNotIn("resume remains unsupported", migrated.stdout)
        self.assertNotIn("fixture question", migrated.stdout)
        self.assertEqual(file_hashes(self.source), self.before)
        self.assertEqual(
            psql(db_uri(self.dst), "SELECT thread_id FROM lgs_thread"),
            self.thread_id,
        )
        self.assertEqual(psql(db_uri(self.dst), "SELECT count(*) FROM checkpoints"), "2")
        bridge_id = psql(
            db_uri(self.dst),
            "SELECT checkpoint_id FROM checkpoints WHERE parent_checkpoint_id = '"
            + self.checkpoint_id
            + "'",
        )
        self.assertGreater(bridge_id, self.checkpoint_id)
        self.assertEqual(
            psql(
                db_uri(self.dst),
                "SELECT checkpoint->'channel_values'->>'authorization_confirmed' "
                "FROM checkpoints WHERE checkpoint_id = '" + bridge_id + "'",
            ),
            "false",
        )
        self.assertFalse((self.source.parent / ".migrations.json").exists())
        self.assertIn(
            "migration receipt verified",
            self.cli("verify", str(self.source), db_uri(self.dst), hide_python=True).stdout,
        )
        psql(
            db_uri(self.dst),
            "INSERT INTO lgs_thread (thread_id, data, vals) "
            "SELECT 'later-quantum-thread', data, vals FROM lgs_thread LIMIT 1",
        )
        self.cli("verify", str(self.source), db_uri(self.dst))
        auxiliary_path = self.source / ".langgraph_retry_counter.pckl"
        original_auxiliary = auxiliary_path.read_bytes()
        auxiliary_path.write_bytes(original_auxiliary + b"changed")
        changed_source = self.cli("verify", str(self.source), db_uri(self.dst), status=1)
        self.assertIn("SOURCE differs", changed_source.stderr)
        auxiliary_path.write_bytes(original_auxiliary)
        self.assertEqual(file_hashes(self.source), self.before)
        self.cli("verify", str(self.source), db_uri(self.dst))
        again = self.cli("migrate", str(self.source), db_uri(self.dst), status=1)
        self.assertIn("already has tables", again.stderr)
        create_database(self.busy)
        holder = subprocess.Popen(
            ["psql", "--no-psqlrc", "-d", db_uri(self.busy), "-c", "SELECT pg_sleep(30)"],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        self.addCleanup(holder.kill)
        deadline = time.monotonic() + 10
        while (
            int(
                psql(
                    db_uri(self.busy),
                    "SELECT count(*) FROM pg_stat_activity "
                    "WHERE datname = current_database() AND pid <> pg_backend_pid() "
                    "AND backend_type = 'client backend'",
                )
            )
            == 0
        ):
            self.assertIsNone(holder.poll(), "session holder exited before connecting")
            self.assertLess(time.monotonic(), deadline, "session holder did not connect")
            time.sleep(0.1)
        busy = self.cli("migrate", str(self.source), db_uri(self.busy), status=1)
        self.assertIn("another session", busy.stderr)
        holder.kill()
        holder.wait(timeout=5)
        live = self.root / "live"
        write_store(live, str(uuid.uuid4()), f"1f20{uuid.uuid4().hex[:20]}")
        (live / ".langgraph_ops.pckl.tmp").write_bytes(b"tmp")
        create_database(self.dst + "b")
        self.addCleanup(drop_database, self.dst + "b")
        refused = self.cli("migrate", str(live), db_uri(self.dst + "b"), status=1)
        self.assertIn("live", refused.stderr)
        writer = self.root / "writer"
        write_store(writer, str(uuid.uuid4()), f"1f20{uuid.uuid4().hex[:20]}")
        holder = subprocess.Popen(["sleep", "30"], cwd=writer)
        self.addCleanup(holder.kill)
        create_database(self.dst + "c")
        self.addCleanup(drop_database, self.dst + "c")
        running = self.cli("migrate", str(writer), db_uri(self.dst + "c"), status=1)
        self.assertIn("live", running.stderr)
        holder.kill()
        holder.wait(timeout=5)

    def test_verify_requires_live_assistant_provenance(self) -> None:
        create_database(self.dst)
        self.cli("migrate", str(self.source), db_uri(self.dst))
        assistant_id = psql(
            db_uri(self.dst), "SELECT assistant_id FROM lgs_assistant ORDER BY assistant_id LIMIT 1"
        )
        before = psql(db_uri(self.dst), "SELECT count(*) FROM lgs_assistant")
        with self.assertRaises(RuntimeError):
            psql(
                db_uri(self.dst), f"DELETE FROM lgs_assistant WHERE assistant_id = '{assistant_id}'"
            )
        self.assertEqual(psql(db_uri(self.dst), "SELECT count(*) FROM lgs_assistant"), before)
        self.cli("verify", str(self.source), db_uri(self.dst))

        # Simulate a privileged SQL writer bypassing the trigger. Once the
        # triggers are restored, a receipt-only verifier would falsely pass.
        psql(
            db_uri(self.dst),
            "ALTER TABLE lgs_assistant DISABLE TRIGGER lgs_assistant_mutation_row; "
            "ALTER TABLE lgs_assistant_version DISABLE TRIGGER lgs_assistant_version_mutation_row; "
            f"DELETE FROM lgs_assistant WHERE assistant_id = '{assistant_id}'; "
            "ALTER TABLE lgs_assistant_version ENABLE TRIGGER lgs_assistant_version_mutation_row; "
            "ALTER TABLE lgs_assistant ENABLE TRIGGER lgs_assistant_mutation_row",
        )
        self.assertEqual(
            int(psql(db_uri(self.dst), "SELECT count(*) FROM lgs_assistant")), int(before) - 1
        )
        refusal = self.cli("verify", str(self.source), db_uri(self.dst), status=1)
        self.assertIn("live assistants differ from mutation journal", refusal.stderr)
        self.assertEqual(file_hashes(self.source), self.before)

    def test_verify_rejects_spoofed_api_cause_from_database_writer(self) -> None:
        # The shipped DB credential can set this custom GUC. Authentication
        # must reject the write even though its cause looks like an API call.
        create_database(self.dst)
        self.cli("migrate", str(self.source), db_uri(self.dst))
        assistant_id = psql(
            db_uri(self.dst), "SELECT assistant_id FROM lgs_assistant ORDER BY assistant_id LIMIT 1"
        )
        before = int(psql(db_uri(self.dst), "SELECT count(*) FROM lgs_assistant"))
        psql(
            db_uri(self.dst),
            "BEGIN; "
            "SELECT set_config('quantum.assistant_mutation_cause', 'api_delete', true); "
            f"DELETE FROM lgs_assistant WHERE assistant_id = '{assistant_id}'; "
            "COMMIT",
        )
        self.assertEqual(
            int(psql(db_uri(self.dst), "SELECT count(*) FROM lgs_assistant")), before - 1
        )
        self.assertEqual(file_hashes(self.source), self.before)
        self.cli("verify", str(self.source), db_uri(self.dst), status=1)

    def test_migrate_requires_signing_key_before_target_writes(self) -> None:
        create_database(self.dst)
        env = os.environ.copy()
        env.pop("QUANTUM_ASSISTANT_JOURNAL_KEY_HEX", None)
        env["QUANTUM_STORE_JOURNAL_KEY_HEX"] = "22" * 32
        result = subprocess.run(
            [self.bin, "migrate", str(self.source), db_uri(self.dst)],
            capture_output=True,
            text=True,
            timeout=60,
            check=False,
            env=env,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("assistant journal signing key is missing", result.stderr)
        self.assertEqual(
            psql(db_uri(self.dst), "SELECT count(*) FROM pg_tables WHERE schemaname='public'"),
            "0",
        )
        self.assertEqual(file_hashes(self.source), self.before)

    def test_migrate_requires_store_signing_key_before_target_writes(self) -> None:
        create_database(self.dst)
        env = os.environ.copy()
        env["QUANTUM_ASSISTANT_JOURNAL_KEY_HEX"] = "11" * 32
        env.pop("QUANTUM_STORE_JOURNAL_KEY_HEX", None)
        result = subprocess.run(
            [self.bin, "migrate", str(self.source), db_uri(self.dst)],
            capture_output=True,
            text=True,
            timeout=60,
            check=False,
            env=env,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Store journal signing key is missing", result.stderr)
        self.assertEqual(
            psql(db_uri(self.dst), "SELECT count(*) FROM pg_tables WHERE schemaname='public'"),
            "0",
        )
        self.assertEqual(file_hashes(self.source), self.before)

    def test_migrate_requires_cron_auth_key_before_target_writes(self) -> None:
        create_database(self.dst)
        env = os.environ.copy()
        env["QUANTUM_ASSISTANT_JOURNAL_KEY_HEX"] = "11" * 32
        env["QUANTUM_STORE_JOURNAL_KEY_HEX"] = "22" * 32
        env.pop("QUANTUM_CRON_AUTH_KEY_HEX", None)
        result = subprocess.run(
            [self.bin, "migrate", str(self.source), db_uri(self.dst)],
            capture_output=True,
            text=True,
            timeout=60,
            check=False,
            env=env,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("cron authentication key is missing", result.stderr)
        self.assertEqual(
            psql(db_uri(self.dst), "SELECT count(*) FROM pg_tables WHERE schemaname='public'"),
            "0",
        )
        self.assertEqual(file_hashes(self.source), self.before)

    def test_verify_rejects_replaced_signing_key(self) -> None:
        create_database(self.dst)
        self.cli("migrate", str(self.source), db_uri(self.dst))
        env = os.environ.copy()
        env["QUANTUM_ASSISTANT_JOURNAL_KEY_HEX"] = "22" * 32
        env["QUANTUM_STORE_JOURNAL_KEY_HEX"] = "22" * 32
        result = subprocess.run(
            [self.bin, "verify", str(self.source), db_uri(self.dst)],
            capture_output=True,
            text=True,
            timeout=60,
            check=False,
            env=env,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("assistant authenticated import anchor differs", result.stderr)
        env["QUANTUM_ASSISTANT_JOURNAL_KEY_HEX"] = "11" * 32
        env["QUANTUM_CRON_AUTH_KEY_HEX"] = "44" * 32
        result = subprocess.run(
            [self.bin, "verify", str(self.source), db_uri(self.dst)],
            capture_output=True,
            text=True,
            timeout=60,
            check=False,
            env=env,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("cron state differs from authenticated seal", result.stderr)
        self.assertEqual(file_hashes(self.source), self.before)

    def test_verify_rejects_receipt_without_assistant_baseline(self) -> None:
        create_database(self.dst)
        self.cli("migrate", str(self.source), db_uri(self.dst))
        psql(
            db_uri(self.dst),
            "ALTER TABLE public.decepticon_python_migration_receipt DROP COLUMN assistant_baseline",
        )
        refusal = self.cli("verify", str(self.source), db_uri(self.dst), status=1)
        self.assertIn("assistant import baseline is missing", refusal.stderr)
        self.assertEqual(file_hashes(self.source), self.before)

    def test_unmapped_or_malformed_checkpoint_data_refused_before_target_writes(self) -> None:
        fixtures = (
            ("write", ".langgraph_checkpoint.2.pckl", "checkpoint writes have no matching"),
            ("blob", ".langgraph_checkpoint.3.pckl", "checkpoint blob has no matching"),
            ("checkpoint", ".langgraph_checkpoint.1.pckl", "unmatched thread"),
            ("writes_shape", ".langgraph_checkpoint.2.pckl", "writes pickle is not a dict"),
            ("blobs_shape", ".langgraph_checkpoint.3.pckl", "blobs pickle is not a dict"),
            ("namespace_shape", ".langgraph_checkpoint.1.pckl", "namespace map is not a dict"),
            ("record_shape", ".langgraph_checkpoint.1.pckl", "record is not a tuple"),
            ("missing_blob", ".langgraph_checkpoint.3.pckl", "version has no blob"),
        )
        for suffix, filename, reason in fixtures:
            with self.subTest(suffix=suffix):
                path = self.source / filename
                original = path.read_bytes()
                data = pickle.loads(original)
                if suffix == "write":
                    data[("orphan-thread", "", "orphan-checkpoint")] = {
                        ("orphan-task", 0): (
                            "orphan-task",
                            "messages",
                            ("msgpack", b"fixture-orphan-write"),
                            "fixture-path",
                        )
                    }
                elif suffix == "blob":
                    data[("orphan-thread", "", "messages", "orphan-version")] = (
                        "msgpack",
                        b"fixture-orphan-blob",
                    )
                elif suffix == "checkpoint":
                    data["orphan-thread"] = next(iter(data.values()))
                elif suffix in ("writes_shape", "blobs_shape"):
                    data = []
                elif suffix == "namespace_shape":
                    data[self.thread_id] = []
                elif suffix == "record_shape":
                    data[self.thread_id][""][self.checkpoint_id] = []
                else:
                    data.pop(next(iter(data)))
                path.write_bytes(pickle.dumps(data))
                database = f"{self.dst}_{suffix}"
                create_database(database)
                self.addCleanup(drop_database, database)
                refused = self.cli("migrate", str(self.source), db_uri(database), status=1)
                self.assertIn(reason, refused.stderr)
                self.assertEqual(
                    psql(
                        db_uri(database),
                        "SELECT count(*) FROM pg_tables WHERE schemaname = 'public'",
                    ),
                    "0",
                )
                path.write_bytes(original)
        self.assertEqual(file_hashes(self.source), self.before)

    def test_custom_assistant_and_versions_survive_receipt(self) -> None:
        path = self.source / ".langgraph_ops.pckl"
        subprocess.run([PYTHON, "-c", MUTATE_OPS, str(path), "custom_assistant"], check=True)
        self.before = file_hashes(self.source)
        create_database(self.dst)
        self.cli("migrate", str(self.source), db_uri(self.dst))
        self.cli("verify", str(self.source), db_uri(self.dst))
        self.assertEqual(file_hashes(self.source), self.before)
        assistant_id = psql(
            db_uri(self.dst),
            "SELECT assistant_id FROM lgs_assistant WHERE data->'metadata'->>'qa'='custom'",
        )
        self.assertTrue(assistant_id)
        self.assertEqual(
            psql(
                db_uri(self.dst),
                f"SELECT count(*) FROM lgs_assistant WHERE assistant_id='{assistant_id}'",
            ),
            "1",
        )
        self.assertEqual(
            psql(
                db_uri(self.dst),
                f"SELECT count(*) FROM lgs_assistant_version WHERE assistant_id='{assistant_id}'",
            ),
            "2",
        )
        with self.assertRaises(RuntimeError):
            psql(
                db_uri(self.dst),
                f"UPDATE lgs_assistant_version SET data=jsonb_set(data, '{{name}}', '\"tampered\"'::jsonb) "
                f"WHERE assistant_id='{assistant_id}' AND version=1",
            )
        self.cli("verify", str(self.source), db_uri(self.dst))
        self.assertEqual(file_hashes(self.source), self.before)

    def test_modified_system_assistant_rows_are_preserved(self) -> None:
        path = self.source / ".langgraph_ops.pckl"
        original = path.read_bytes()
        first_id = str(uuid.uuid5(uuid.UUID("6ba7b821-9dad-11d1-80b4-00c04fd430c8"), "decepticon"))
        for suffix, query, expected in (
            (
                "modified_default",
                f"SELECT data->'metadata'->>'user_note' FROM lgs_assistant WHERE assistant_id='{first_id}'",
                "preserve",
            ),
            (
                "modified_version",
                f"SELECT data->>'name' FROM lgs_assistant_version WHERE assistant_id='{first_id}' ORDER BY version DESC, ordinal ASC LIMIT 1",
                "user-edited",
            ),
        ):
            with self.subTest(suffix=suffix):
                try:
                    subprocess.run([PYTHON, "-c", MUTATE_OPS, str(path), suffix], check=True)
                    changed = file_hashes(self.source)
                    database = f"{self.dst}_{suffix}"
                    create_database(database)
                    self.addCleanup(drop_database, database)
                    self.cli("migrate", str(self.source), db_uri(database))
                    self.assertEqual(psql(db_uri(database), query), expected)
                    self.cli("verify", str(self.source), db_uri(database))
                    self.assertEqual(file_hashes(self.source), changed)
                finally:
                    path.write_bytes(original)
        self.assertEqual(file_hashes(self.source), self.before)

    def test_nonempty_item_import_rejects_same_credential_sql_spoof(self) -> None:
        fixture = (
            ROOT / "runtime/python-checkpoint-migrate/tests/fixtures/v222_item_store_protocol2.pckl"
        )
        (self.source / "store.pckl").write_bytes(fixture.read_bytes())
        before = file_hashes(self.source)
        create_database(self.dst)
        self.cli("migrate", str(self.source), db_uri(self.dst))
        self.cli("verify", str(self.source), db_uri(self.dst))
        self.assertGreater(int(psql(db_uri(self.dst), "SELECT count(*) FROM store")), 0)
        psql(
            db_uri(self.dst),
            "BEGIN; SET LOCAL quantum.store_mutation_cause = 'api_batch'; "
            "DELETE FROM store; COMMIT",
        )
        refused = self.cli("verify", str(self.source), db_uri(self.dst), status=1)
        self.assertIn("unsigned mutations", refused.stderr)
        self.assertEqual(file_hashes(self.source), before)

    def test_disabled_cron_import_rejects_same_credential_live_sql_edit(self) -> None:
        fixture = (
            ROOT
            / "runtime/python-checkpoint-migrate/tests/fixtures/v222_custom_disabled_cron_ops.pckl"
        )
        ops_path = self.source / ".langgraph_ops.pckl"
        original_ops = pickle.loads(ops_path.read_bytes())
        cron_ops = pickle.loads(fixture.read_bytes())
        cron_ops["threads"] = original_ops["threads"]
        ops_path.write_bytes(pickle.dumps(cron_ops, protocol=2))
        before = file_hashes(self.source)
        create_database(self.dst)
        self.cli("migrate", str(self.source), db_uri(self.dst))
        self.cli("verify", str(self.source), db_uri(self.dst))
        self.assertEqual(psql(db_uri(self.dst), "SELECT count(*) FROM lgs_cron"), "1")
        psql(
            db_uri(self.dst),
            "UPDATE lgs_cron SET data=jsonb_set(data, '{metadata,qa}', '\"tampered\"'::jsonb)",
        )
        refused = self.cli("verify", str(self.source), db_uri(self.dst), status=1)
        self.assertIn("cron state differs from authenticated seal", refused.stderr)
        self.assertEqual(file_hashes(self.source), before)

    def test_unmapped_ops_and_auxiliary_data_refused_before_target_writes(self) -> None:
        cases = (
            ("orphan_custom_version", ".langgraph_ops.pckl", "orphan assistant version"),
            ("custom_non_json", ".langgraph_ops.pckl", "non-JSON config"),
            (
                "custom_missing_version",
                ".langgraph_ops.pckl",
                "assistant current version is missing",
            ),
            ("custom_v5", ".langgraph_ops.pckl", "unsupported custom assistant identity or graph"),
            (
                "unsupported_custom_graph",
                ".langgraph_ops.pckl",
                "unsupported custom assistant identity or graph",
            ),
            ("cron", ".langgraph_ops.pckl", "ops cron has unknown or non-JSON fields"),
            ("run", ".langgraph_ops.pckl", "terminal run has unknown or missing fields"),
            ("unknown_ops", ".langgraph_ops.pckl", "ops collection"),
            ("unknown_empty_thread_value", ".langgraph_ops.pckl", "unsupported key"),
            (
                "row_checkpoint_drift",
                ".langgraph_ops.pckl",
                "differs from its latest root checkpoint",
            ),
            ("bad_ops_shape", ".langgraph_ops.pckl", "ops assistants"),
            ("store", "store.pckl", "namespace is not a string tuple"),
            ("vectors", "store.vectors.pckl", "contains unmapped data"),
            ("retry", ".langgraph_retry_counter.pckl", "retry counter key is not a UUID"),
        )
        for suffix, filename, reason in cases:
            with self.subTest(suffix=suffix):
                path = self.source / filename
                original = path.read_bytes()
                if filename == ".langgraph_ops.pckl":
                    subprocess.run([PYTHON, "-c", MUTATE_OPS, str(path), suffix], check=True)
                else:
                    data = pickle.loads(original)
                    data["private-key-marker"] = {"payload": "private-value-marker"}
                    path.write_bytes(pickle.dumps(data))
                changed = file_hashes(self.source)
                database = f"{self.dst}_{suffix}"
                create_database(database)
                self.addCleanup(drop_database, database)
                refused = self.cli("migrate", str(self.source), db_uri(database), status=1)
                self.assertEqual(file_hashes(self.source), changed)
                path.write_bytes(original)
                self.assertEqual(
                    psql(
                        db_uri(database),
                        "SELECT count(*) FROM pg_tables WHERE schemaname = 'public'",
                    ),
                    "0",
                )
                self.assertIn(reason, refused.stderr)
                for marker in ("private-key-marker", "private-value-marker", "private-ops-marker"):
                    self.assertNotIn(marker, refused.stdout + refused.stderr)
        extra = self.source / "unknown.pckl"
        extra.write_bytes(pickle.dumps({"user-key": "preserve"}))
        changed = file_hashes(self.source)
        database = f"{self.dst}_unknown_file"
        create_database(database)
        self.addCleanup(drop_database, database)
        refused = self.cli("migrate", str(self.source), db_uri(database), status=1)
        self.assertIn("unknown or missing source file", refused.stderr)
        self.assertEqual(
            psql(db_uri(database), "SELECT count(*) FROM pg_tables WHERE schemaname = 'public'"),
            "0",
        )
        self.assertEqual(file_hashes(self.source), changed)
        extra.unlink()
        missing = self.source / "store.vectors.pckl"
        original = missing.read_bytes()
        missing.unlink()
        changed = file_hashes(self.source)
        database = f"{self.dst}_missing_file"
        create_database(database)
        self.addCleanup(drop_database, database)
        refused = self.cli("migrate", str(self.source), db_uri(database), status=1)
        self.assertIn("unknown or missing source file", refused.stderr)
        self.assertEqual(
            psql(db_uri(database), "SELECT count(*) FROM pg_tables WHERE schemaname = 'public'"),
            "0",
        )
        self.assertEqual(file_hashes(self.source), changed)
        missing.write_bytes(original)
        self.assertEqual(file_hashes(self.source), self.before)

    def test_verify_refuses_missing_blob_and_thread(self) -> None:
        create_database(self.dst)
        self.cli("migrate", str(self.source), db_uri(self.dst))
        bridge_id = psql(
            db_uri(self.dst),
            "SELECT checkpoint_id FROM checkpoints WHERE parent_checkpoint_id = '"
            + self.checkpoint_id
            + "'",
        )
        psql(
            db_uri(self.dst),
            "UPDATE checkpoints SET checkpoint = jsonb_set(checkpoint, "
            "'{channel_values,authorization_confirmed}', 'true'::jsonb) "
            "WHERE checkpoint_id = '" + bridge_id + "'",
        )
        changed_bridge = self.cli("verify", str(self.source), db_uri(self.dst), status=1)
        self.assertIn("migration bridge checkpoint differs", changed_bridge.stderr)
        psql(
            db_uri(self.dst),
            "UPDATE checkpoints SET checkpoint = jsonb_set(checkpoint, "
            "'{channel_values,authorization_confirmed}', 'false'::jsonb) "
            "WHERE checkpoint_id = '" + bridge_id + "'",
        )
        self.cli("verify", str(self.source), db_uri(self.dst))
        psql(
            db_uri(self.dst),
            "UPDATE checkpoint_blobs SET blob = decode('00', 'hex') WHERE channel = 'messages'",
        )
        changed_blob = self.cli("verify", str(self.source), db_uri(self.dst), status=1)
        self.assertIn("checkpoint", changed_blob.stderr)
        psql(db_uri(self.dst), "DELETE FROM checkpoint_blobs WHERE channel = 'messages'")
        missing_blob = self.cli("verify", str(self.source), db_uri(self.dst), status=1)
        self.assertIn("checkpoint", missing_blob.stderr)
        psql(db_uri(self.dst), "DELETE FROM checkpoints")
        missing_checkpoint = self.cli("verify", str(self.source), db_uri(self.dst), status=1)
        self.assertIn("checkpoint", missing_checkpoint.stderr)
        psql(db_uri(self.dst), "DELETE FROM lgs_thread")
        missing_thread = self.cli("verify", str(self.source), db_uri(self.dst), status=1)
        self.assertIn("thread", missing_thread.stderr)
        psql(db_uri(self.dst), "DELETE FROM decepticon_python_migration_receipt")
        missing_receipt = self.cli("verify", str(self.source), db_uri(self.dst), status=1)
        self.assertIn("receipt", missing_receipt.stderr)
        self.assertEqual(file_hashes(self.source), self.before)

    def test_historical_writes_keep_raw_task_metadata_and_verify_bytes(self) -> None:
        child_id = "1f201fb6-c943-62f5-8000-7d084ef00f1f"
        fixture = r"""
import pickle, sys
from pathlib import Path
from langchain_core.messages import HumanMessage
from langgraph.checkpoint.serde.jsonplus import JsonPlusSerializer
root, thread_id, parent_id, child_id = Path(sys.argv[1]), *sys.argv[2:]
serde = JsonPlusSerializer()
storage_path = root / '.langgraph_checkpoint.1.pckl'
storage = pickle.loads(storage_path.read_bytes())
checkpoint, metadata, _ = storage[thread_id][''][parent_id]
child = dict(serde.loads_typed(checkpoint), id=child_id)
storage[thread_id][''][child_id] = (serde.dumps_typed(child), metadata, parent_id)
storage_path.write_bytes(pickle.dumps(storage))
writes = {(thread_id, '', parent_id): {
    ('historical-task', 0): ('historical-task', 'messages',
        serde.dumps_typed(HumanMessage(content='historical write')),
        '~__interrupt__, 0000000000')
}}
(root / '.langgraph_checkpoint.2.pckl').write_bytes(pickle.dumps(writes))
"""
        subprocess.run(
            [PYTHON, "-c", fixture, str(self.source), self.thread_id, self.checkpoint_id, child_id],
            check=True,
        )
        before = file_hashes(self.source)
        create_database(self.dst)
        self.cli("migrate", str(self.source), db_uri(self.dst))
        self.cli("verify", str(self.source), db_uri(self.dst))
        self.assertEqual(file_hashes(self.source), before)
        row = psql(
            db_uri(self.dst),
            "SELECT task_id, idx, task_path, channel, type, encode(blob, 'hex') "
            "FROM checkpoint_writes",
        ).split("|")
        source_writes = pickle.loads((self.source / ".langgraph_checkpoint.2.pckl").read_bytes())
        task_id, channel, (kind, raw), task_path = next(
            iter(next(iter(source_writes.values())).values())
        )
        self.assertEqual(row, [task_id, "0", task_path, channel, kind, raw.hex()])
        for changed, restored in (
            ("task_id = 'changed'", "task_id = 'historical-task'"),
            ("idx = 77", "idx = 0"),
            ("task_path = 'changed'", "task_path = '~__interrupt__, 0000000000'"),
            ("channel = 'changed'", "channel = 'messages'"),
            ("type = 'bytes'", f"type = '{kind}'"),
            ("blob = decode('00', 'hex')", f"blob = decode('{raw.hex()}', 'hex')"),
        ):
            with self.subTest(changed=changed):
                psql(db_uri(self.dst), f"UPDATE checkpoint_writes SET {changed}")
                self.cli("verify", str(self.source), db_uri(self.dst), status=1)
                psql(db_uri(self.dst), f"UPDATE checkpoint_writes SET {restored}")
                self.cli("verify", str(self.source), db_uri(self.dst))
        psql(
            db_uri(self.dst),
            "INSERT INTO checkpoint_writes "
            "(thread_id, checkpoint_ns, checkpoint_id, task_id, task_path, idx, channel, type, blob) "
            "SELECT thread_id, checkpoint_ns, checkpoint_id, 'extra-task', '', 99, channel, type, blob "
            "FROM checkpoint_writes LIMIT 1",
        )
        extra = self.cli("verify", str(self.source), db_uri(self.dst), status=1)
        self.assertIn("write set differs", extra.stderr)
        psql(db_uri(self.dst), "DELETE FROM checkpoint_writes WHERE task_id = 'extra-task'")
        self.cli("verify", str(self.source), db_uri(self.dst))
        storage_path = self.source / ".langgraph_checkpoint.1.pckl"
        storage = pickle.loads(storage_path.read_bytes())
        del storage[self.thread_id][""][child_id]
        storage_path.write_bytes(pickle.dumps(storage))
        create_database(self.busy)
        refused = self.cli("migrate", str(self.source), db_uri(self.busy), status=1)
        self.assertIn("leaf checkpoint", refused.stderr)
        self.assertEqual(
            psql(db_uri(self.busy), "SELECT count(*) FROM pg_tables WHERE schemaname = 'public'"),
            "0",
        )
        writes_path = self.source / ".langgraph_checkpoint.2.pckl"
        writes = pickle.loads(writes_path.read_bytes())
        entries = next(iter(writes.values()))
        key = next(iter(entries))
        _, write_channel, typed, write_path = entries[key]
        entries[key] = ("different-task", write_channel, typed, write_path)
        writes_path.write_bytes(pickle.dumps(writes))
        malformed_db = f"{self.dst}_bad_write"
        create_database(malformed_db)
        self.addCleanup(drop_database, malformed_db)
        malformed = self.cli("migrate", str(self.source), db_uri(malformed_db), status=1)
        self.assertIn("task ID differs", malformed.stderr)
        self.assertEqual(
            psql(
                db_uri(malformed_db),
                "SELECT count(*) FROM pg_tables WHERE schemaname = 'public'",
            ),
            "0",
        )
        entries[key] = (key[0], write_channel, ("unsupported-write-kind", typed[1]), write_path)
        writes_path.write_bytes(pickle.dumps(writes))
        unknown_db = f"{self.dst}_unknown_kind"
        create_database(unknown_db)
        self.addCleanup(drop_database, unknown_db)
        unknown = self.cli("migrate", str(self.source), db_uri(unknown_db), status=1)
        self.assertIn("typed checkpoint kind unsupported-write-kind", unknown.stderr)
        self.assertEqual(
            psql(db_uri(unknown_db), "SELECT count(*) FROM pg_tables WHERE schemaname = 'public'"),
            "0",
        )
        entries.clear()
        writes_path.write_bytes(pickle.dumps(writes))
        empty_group_db = f"{self.dst}_empty_write_group"
        create_database(empty_group_db)
        self.addCleanup(drop_database, empty_group_db)
        empty_group = self.cli("migrate", str(self.source), db_uri(empty_group_db), status=1)
        self.assertIn("empty checkpoint write group", empty_group.stderr)
        self.assertEqual(
            psql(
                db_uri(empty_group_db),
                "SELECT count(*) FROM pg_tables WHERE schemaname = 'public'",
            ),
            "0",
        )

    def test_verify_refuses_thread_value_drift_without_descendant_checkpoint(self) -> None:
        create_database(self.dst)
        self.cli("migrate", str(self.source), db_uri(self.dst))
        self.cli("verify", str(self.source), db_uri(self.dst))
        original = psql(db_uri(self.dst), "SELECT vals::text FROM lgs_thread")
        self.assertTrue(original)
        psql(
            db_uri(self.dst),
            "INSERT INTO checkpoints "
            "(thread_id, checkpoint_ns, checkpoint_id, parent_checkpoint_id, type, checkpoint, metadata) "
            "SELECT thread_id, checkpoint_ns, 'unrelated-checkpoint', NULL, type, checkpoint, metadata "
            "FROM checkpoints LIMIT 1",
        )
        unrelated = self.cli("verify", str(self.source), db_uri(self.dst), status=1)
        self.assertIn("selected current checkpoint has no SOURCE ancestry", unrelated.stderr)
        psql(
            db_uri(self.dst), "DELETE FROM checkpoints WHERE checkpoint_id = 'unrelated-checkpoint'"
        )
        psql(db_uri(self.dst), "UPDATE lgs_thread SET vals = '{}'::jsonb")
        changed = self.cli("verify", str(self.source), db_uri(self.dst), status=1)
        self.assertIn("differs from its current checkpoint", changed.stderr)
        bridge_id = psql(
            db_uri(self.dst),
            "SELECT checkpoint_id FROM checkpoints WHERE parent_checkpoint_id = '"
            + self.checkpoint_id
            + "'",
        )
        self.assertTrue(bridge_id)
        psql(
            db_uri(self.dst),
            "INSERT INTO checkpoints "
            "(thread_id, checkpoint_ns, checkpoint_id, parent_checkpoint_id, type, checkpoint, metadata) "
            "SELECT thread_id, checkpoint_ns, '1f21-descendant', checkpoint_id, type, "
            "jsonb_set(jsonb_set(checkpoint, '{id}', '\"1f21-descendant\"'), "
            "'{channel_versions,messages}', '\"synthetic-thread-resume\"'), metadata "
            "FROM checkpoints WHERE checkpoint_id = '" + bridge_id + "'",
        )
        psql(
            db_uri(self.dst),
            "INSERT INTO checkpoint_blobs (thread_id, checkpoint_ns, channel, version, type, blob) "
            "SELECT thread_id, checkpoint_ns, channel, 'synthetic-thread-resume', type, "
            "decode('90', 'hex') FROM checkpoint_blobs WHERE channel = 'messages' LIMIT 1",
        )
        descendant = self.cli("verify", str(self.source), db_uri(self.dst), status=1)
        self.assertIn("differs from its current checkpoint", descendant.stderr)
        psql(
            db_uri(self.dst),
            "UPDATE lgs_thread SET vals = '" + original.replace("'", "''") + "'::jsonb",
        )
        rolled_back = self.cli("verify", str(self.source), db_uri(self.dst), status=1)
        self.assertIn("messages differs from its current checkpoint", rolled_back.stderr)
        psql(
            db_uri(self.dst),
            "UPDATE lgs_thread SET vals = jsonb_set(vals, '{messages}', '[]') "
            '|| \'{"files":{},"pinned_skills":[]}\'::jsonb',
        )
        self.cli("verify", str(self.source), db_uri(self.dst))
        psql(
            db_uri(self.dst),
            "INSERT INTO checkpoints "
            "(thread_id, checkpoint_ns, checkpoint_id, parent_checkpoint_id, type, checkpoint, metadata) "
            "SELECT thread_id, checkpoint_ns, 'unrelated-checkpoint', NULL, type, checkpoint, metadata "
            "FROM checkpoints WHERE checkpoint_id = '1f21-descendant'",
        )
        detached = self.cli("verify", str(self.source), db_uri(self.dst), status=1)
        self.assertIn("selected current checkpoint has no SOURCE ancestry", detached.stderr)
        psql(
            db_uri(self.dst), "DELETE FROM checkpoints WHERE checkpoint_id = 'unrelated-checkpoint'"
        )
        valid = psql(db_uri(self.dst), "SELECT vals::text FROM lgs_thread")
        for expression in (
            "'{}'::jsonb",
            "jsonb_set(vals, '{messages}', '[\"tampered\"]'::jsonb)",
            "jsonb_set(vals, '{files}', '[]'::jsonb)",
            "vals - 'files'",
            "jsonb_set(vals, '{pinned_skills}', '{}'::jsonb)",
            "vals - 'pinned_skills'",
            "vals - 'authorization_confirmed'",
            "jsonb_set(vals, '{authorization_confirmed}', 'true'::jsonb)",
        ):
            with self.subTest(expression=expression):
                psql(db_uri(self.dst), "UPDATE lgs_thread SET vals = " + expression)
                self.cli("verify", str(self.source), db_uri(self.dst), status=1)
                psql(
                    db_uri(self.dst),
                    "UPDATE lgs_thread SET vals = '" + valid.replace("'", "''") + "'::jsonb",
                )
        self.cli("verify", str(self.source), db_uri(self.dst))
        psql(db_uri(self.dst), "DELETE FROM checkpoints WHERE checkpoint_id = '1f21-descendant'")
        psql(
            db_uri(self.dst),
            "DELETE FROM checkpoint_blobs WHERE version = 'synthetic-thread-resume'",
        )
        psql(
            db_uri(self.dst),
            "UPDATE lgs_thread SET vals = '" + original.replace("'", "''") + "'::jsonb",
        )
        self.cli("verify", str(self.source), db_uri(self.dst))
        psql(
            db_uri(self.dst),
            "INSERT INTO checkpoints "
            "(thread_id, checkpoint_ns, checkpoint_id, parent_checkpoint_id, type, checkpoint, metadata) "
            "SELECT thread_id, checkpoint_ns, '1f22-historical-fork', checkpoint_id, type, "
            "jsonb_set(checkpoint, '{id}', '\"1f22-historical-fork\"'), metadata "
            "FROM checkpoints WHERE checkpoint_id = '" + self.checkpoint_id + "'",
        )
        psql(
            db_uri(self.dst),
            "UPDATE lgs_thread SET vals = (vals - 'authorization_confirmed') "
            '|| \'{"files":{},"pinned_skills":[]}\'::jsonb',
        )
        self.cli("verify", str(self.source), db_uri(self.dst))
        psql(
            db_uri(self.dst), "DELETE FROM checkpoints WHERE checkpoint_id = '1f22-historical-fork'"
        )
        psql(
            db_uri(self.dst),
            "UPDATE lgs_thread SET vals = '" + original.replace("'", "''") + "'::jsonb",
        )
        self.cli("verify", str(self.source), db_uri(self.dst))
        self.assertEqual(file_hashes(self.source), self.before)

    def test_receipt_loss_keeps_partial_target_for_inspection(self) -> None:
        create_database(self.dst)
        self.cli("migrate", str(self.source), db_uri(self.dst))
        psql(db_uri(self.dst), "DELETE FROM decepticon_python_migration_receipt")
        missing_receipt = self.cli("verify", str(self.source), db_uri(self.dst), status=1)
        self.assertIn("receipt", missing_receipt.stderr)
        self.assertEqual(
            psql(
                db_uri(self.dst),
                "SELECT checkpoint_id FROM checkpoints WHERE parent_checkpoint_id IS NULL",
            ),
            self.checkpoint_id,
        )
        self.assertEqual(psql(db_uri(self.dst), "SELECT count(*) FROM checkpoints"), "2")
        self.assertEqual(file_hashes(self.source), self.before)


if __name__ == "__main__":
    unittest.main()
