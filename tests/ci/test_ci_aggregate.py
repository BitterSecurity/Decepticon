"""Execute the real CI aggregation shell with GitHub dependency outcomes."""

from __future__ import annotations

import argparse
import fnmatch
import json
import os
import re
import shutil
import subprocess
import sys
import unittest
from pathlib import Path
from typing import ClassVar

import yaml

ROOT = Path(__file__).resolve().parents[2]
HISTORICAL_COMMIT = "be0892d55187c2ebb9ee24109020558241eaab14"
HISTORICAL = False
JOBS = (
    "changes",
    "rust",
    "sandbox-scanner",
    "compose-validate",
    "python",
    "cli",
    "launcher",
    "docker-build",
    "docker-build-arm64",
    "security",
    "telemetry",
    "actionlint",
)


def aggregate_script(historical: bool) -> str:
    """Read the single literal shell block in the actual ci-ok job.

    This deliberately accepts only this job's existing shape, rather than
    pretending to parse arbitrary YAML. A changed/ambiguous shape is an
    infrastructure error, never a successful historical reproduction.
    """
    for binary in ("bash", "jq"):
        if shutil.which(binary) is None:
            raise RuntimeError(f"Required local executable missing: {binary}")
    content = (
        subprocess.check_output(
            ["git", "show", f"{HISTORICAL_COMMIT}:.github/workflows/ci.yml"],
            cwd=ROOT,
            text=True,
        )
        if historical
        else (ROOT / ".github/workflows/ci.yml").read_text()
    )
    lines = content.splitlines()
    starts = [i for i, line in enumerate(lines) if line == "  ci-ok:"]
    if len(starts) != 1:
        raise RuntimeError("Expected exactly one ci-ok job")
    start = starts[0]
    end = next(
        (i for i in range(start + 1, len(lines)) if re.match(r"^  [\w-]+:", lines[i])),
        len(lines),
    )
    job = lines[start:end]
    blocks = [i for i, line in enumerate(job) if line == "        run: |"]
    if len(blocks) != 1:
        raise RuntimeError("Expected one literal aggregation shell block")
    body: list[str] = []
    for line in job[blocks[0] + 1 :]:
        if line and not line.startswith("          "):
            break
        body.append(line[10:] if line else "")
    script = "\n".join(body)
    if not script.strip():
        raise RuntimeError("Aggregation shell block is empty")
    subprocess.run(["bash", "-n", "-c", script], check=True, capture_output=True)
    return script


class CiAggregateTests(unittest.TestCase):
    script: ClassVar[str]

    @classmethod
    def setUpClass(cls) -> None:
        cls.script = aggregate_script(HISTORICAL)

    def assert_outcome(self, payload: str, expected: bool, *, rust_selected: str = "false") -> None:
        result = subprocess.run(
            ["bash", "-e", "-c", self.script],
            cwd=ROOT,
            env={**os.environ, "RESULTS": payload, "RUST_SELECTED": rust_selected},
            capture_output=True,
            text=True,
            timeout=5,
        )
        if result.returncode in (126, 127):
            raise RuntimeError("Aggregation shell could not execute a required command")
        self.assertEqual(result.returncode == 0, expected, result.stdout + result.stderr)

    def test_rust_source_selects_lane_and_required_status(self) -> None:
        workflow = yaml.safe_load((ROOT / ".github/workflows/ci.yml").read_text())
        steps = workflow["jobs"]["changes"]["steps"]
        app = next(step for step in steps if step.get("id") == "app")
        filters = yaml.safe_load(app["with"]["filters"])
        rust_paths = filters["rust"]
        for path in (
            "runtime/quantum-agent/src/bin/server.rs",
            "runtime/quantum-agent/Cargo.lock",
            "containers/quantum-agent.Dockerfile",
            ".github/workflows/ci.yml",
        ):
            self.assertTrue(any(fnmatch.fnmatchcase(path, pattern) for pattern in rust_paths), path)
        self.assertFalse(
            any(fnmatch.fnmatchcase("clients/cli/src/index.ts", pattern) for pattern in rust_paths)
        )
        self.assertIn("rust", workflow["jobs"]["ci-ok"]["needs"])
        rust_job = workflow["jobs"]["rust"]
        self.assertEqual(rust_job["if"], "needs.changes.outputs.rust == 'true'")
        self.assertEqual(rust_job["needs"], "changes")

        results = {job: {"result": "success"} for job in JOBS}
        results["rust"] = {"result": "skipped"}
        self.assert_outcome(json.dumps(results), False, rust_selected="true")
        self.assert_outcome(json.dumps(results), True, rust_selected="false")
        results["rust"] = {"result": "failure"}
        self.assert_outcome(json.dumps(results), False, rust_selected="true")
        results["rust"] = {"result": "success"}
        self.assert_outcome(json.dumps(results), True, rust_selected="true")
        self.assert_outcome(json.dumps(results), False, rust_selected="")

    def test_runtime_scripts_and_config_select_python_lane(self) -> None:
        workflow = yaml.safe_load((ROOT / ".github/workflows/ci.yml").read_text())
        steps = workflow["jobs"]["changes"]["steps"]
        app = next(step for step in steps if step.get("id") == "app")
        filters = yaml.safe_load(app["with"]["filters"])
        python_paths = filters["python"]
        for path in ("scripts/install.sh", "scripts/changelog/sync.py", "config/litellm.yaml"):
            self.assertTrue(
                any(fnmatch.fnmatchcase(path, pattern) for pattern in python_paths), path
            )

    def test_success_and_intentional_scope_skips(self) -> None:
        for status in ("success", "skipped"):
            with self.subTest(status=status):
                self.assert_outcome(
                    json.dumps({job: {"result": status, "outputs": {}} for job in JOBS}),
                    True,
                )
        mixed = {job: {"result": "success"} for job in JOBS}
        for job in ("python", "docker-build", "docker-build-arm64", "telemetry"):
            mixed[job] = {"result": "skipped"}
        self.assert_outcome(json.dumps(mixed), True)

    def test_unfinished_and_unknown_outcomes_are_refused(self) -> None:
        for status in (
            "failure",
            "cancelled",
            "abandoned",
            "timed_out",
            "neutral",
            "stale",
            "action_required",
            "queued",
            "in_progress",
            "unknown",
            "",
        ):
            with self.subTest(status=status):
                needs = {job: {"result": "success"} for job in JOBS}
                needs["launcher"] = {"result": status}
                self.assert_outcome(json.dumps(needs), False)

    def test_missing_or_invalid_results_are_refused(self) -> None:
        for payload in (
            "{}",
            "[]",
            "null",
            '"success"',
            "not json",
            "",
            '{"launcher":{}}',
            '{"launcher":{"result":null}}',
        ):
            with self.subTest(payload=payload):
                self.assert_outcome(payload, False)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--historical", action="store_true")
    HISTORICAL = parser.parse_args().historical
    suite = unittest.defaultTestLoader.loadTestsFromTestCase(CiAggregateTests)
    outcome = unittest.TextTestRunner(verbosity=2).run(suite)
    # Setup, executable, parse and timeout errors cannot prove a regression.
    sys.exit(2 if outcome.errors else 0 if outcome.wasSuccessful() else 1)
