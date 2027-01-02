#!/usr/bin/env python3
"""Exercise the offline tools against a real, stopped WorkStore v10 snapshot."""

from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


ROOT = Path(__file__).resolve().parents[2]
TARGET = "55555555-5555-4555-8555-555555555555"
THREAD_PATH = f"/threads/{TARGET}"


def run(*args: str, extra_env: dict[str, str] | None = None) -> str:
    env = os.environ.copy()
    env.update(extra_env or {})
    result = subprocess.run(
        args,
        cwd=ROOT,
        env=env,
        text=True,
        capture_output=True,
        check=False,
    )
    if result.returncode:
        raise RuntimeError(
            f"{args[0]} returned {result.returncode}:\n{result.stdout}\n{result.stderr}"
        )
    return result.stdout


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(64 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def file_hashes(source: Path) -> dict[str, str]:
    return {
        path.name: sha256(path)
        for path in [source, Path(f"{source}-wal"), Path(f"{source}-shm")]
        if path.exists()
    }


def main() -> None:
    target_dir = Path(run("scripts/dev-rust.sh", "--print-target-dir").strip())
    run(
        "scripts/dev-rust.sh", "+1.100", "build", "--locked", "--offline",
        "--manifest-path", "../../migrations/work-threads/Cargo.toml", "--bins",
    )
    inventory_bin = target_dir / "debug" / "work_thread_inventory"
    readback_bin = target_dir / "debug" / "work_thread_readback"
    binary_before = {path.name: sha256(path) for path in [inventory_bin, readback_bin]}

    with tempfile.TemporaryDirectory(prefix="decepticon-work-readback-") as private:
        home = Path(private)
        fixture_dir = home / "source"
        fixture_dir.mkdir(mode=0o700)
        product_test = run(
            "scripts/dev-rust.sh", "+1.100", "test", "--locked", "--offline",
            "--lib", "produce_actual_v10_paused_work_for_offline_inventory",
            "--", "--ignored", "--nocapture",
            extra_env={"DECEPTICON_WORK_THREAD_FIXTURE_OUTPUT": str(fixture_dir)},
        )
        if "1 passed" not in product_test:
            raise AssertionError("the product v10 fixture test did not run")

        source = fixture_dir / "index.sqlite"
        if not Path(f"{source}-wal").is_file():
            raise AssertionError("the real product fixture has no WAL")
        manifest = json.loads((fixture_dir / "fixture.json").read_text())
        before = file_hashes(source)
        inventory_text = run(str(inventory_bin), "--source", str(source))
        inventory = json.loads(inventory_text)
        if inventory["schema_version"] != 10 or inventory["source_needs_review"]:
            raise AssertionError("real v10 source failed inventory integrity checks")
        if inventory["unexpected_tables"] or inventory["unlinked_rows"] or inventory["foreign_key_violations"]:
            raise AssertionError("real v10 source has unresolved rows")
        work = next(row for row in inventory["works"] if row["work_id"] == manifest["work_id"])
        if work["draft_revision"] != manifest["draft_revision"]:
            raise AssertionError("the unsent draft revision changed")
        if work["api_thread_mapping"] != "unresolved":
            raise AssertionError("an API Thread was inferred from a local Work")
        run_row = next(row for row in work["runs"] if row["run_id"] == manifest["run_id"])
        if run_row["state"] != "paused" or not run_row["has_resume_checkpoint"]:
            raise AssertionError("the stopped product run was not retained")
        if run_row["legacy_checkpoint_thread_id"] != manifest["legacy_checkpoint_thread_id"]:
            raise AssertionError("the saver identity changed")
        for key in ["attested_checkpoints", "saver_manifests", "saver_manifest_entries", "saver_checkpoints"]:
            if run_row["counts"][key] < 1:
                raise AssertionError(f"the product did not retain {key}")
        if "비공개 미제출 초안" in inventory_text:
            raise AssertionError("unsent draft text leaked into the inventory")
        if file_hashes(source) != before:
            raise AssertionError("inventory changed the source")

        token = home / "api-token"
        token.write_text("synthetic-token\n")
        token.chmod(0o600)
        requests: list[str] = []

        class Handler(BaseHTTPRequestHandler):
            def do_GET(self) -> None:  # noqa: N802
                requests.append(self.path)
                if self.headers.get("x-api-key") != "synthetic-token":
                    self.send_error(401)
                    return
                if self.path == THREAD_PATH:
                    body = {
                        "thread_id": TARGET, "metadata": {},
                        "created_at": "2027-01-02T00:00:00Z",
                        "updated_at": "2027-01-02T00:00:00Z",
                    }
                elif self.path == f"{THREAD_PATH}/state":
                    body = {
                        "values": {}, "next": [], "tasks": [],
                        "checkpoint": None, "checkpoint_id": None,
                        "parent_checkpoint": None, "parent_checkpoint_id": None,
                    }
                else:
                    self.send_error(404)
                    return
                encoded = json.dumps(body).encode()
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(encoded)))
                self.end_headers()
                self.wfile.write(encoded)

            def log_message(self, _format: str, *_args: object) -> None:
                pass

        server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        try:
            report_text = run(
                str(readback_bin), "--source", str(source),
                "--work-id", manifest["work_id"], "--thread-id", TARGET,
                "--api-origin", f"http://127.0.0.1:{server.server_port}",
                "--token-file", str(token),
            )
        finally:
            server.shutdown()
            server.server_close()
            worker.join(timeout=5)
        report = json.loads(report_text)
        if requests != [THREAD_PATH, f"{THREAD_PATH}/state"]:
            raise AssertionError(f"unexpected API requests: {requests}")
        if report["source_set_sha256"] != inventory["source"]["source_set_sha256"]:
            raise AssertionError("the read-back used a different source snapshot")
        if report["thread_access"] != "readable" or report["state_access"] != "no_checkpoint_visible":
            raise AssertionError("the explicit API Thread was not classified correctly")
        if report["api_thread_mapping"] != "unverified" or report["account_isolation"] != "unverified":
            raise AssertionError("read-back incorrectly claimed migration or account proof")
        if "synthetic-token" in report_text or "비공개 미제출 초안" in report_text:
            raise AssertionError("private input leaked into the read-back")
        if file_hashes(source) != before:
            raise AssertionError("read-back changed the source")

    binary_after = {path.name: sha256(path) for path in [inventory_bin, readback_bin]}
    if binary_before != binary_after:
        raise AssertionError("the inventory and read-back binaries changed during qualification")
    print("actual v10 WorkStore WAL, paused run, attestation, draft revision, read-back and source hashes: PASS")
    print("source SHA-256:", json.dumps(before, sort_keys=True))
    print("binary SHA-256:", json.dumps(binary_after, sort_keys=True))


if __name__ == "__main__":
    main()
