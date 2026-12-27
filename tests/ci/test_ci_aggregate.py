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
    "rust-clients",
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
    "desktop-qualification",
    "security-qualification",
    "work-store-qualification",
    "work-attach-qualification",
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

    def assert_outcome(
        self,
        payload: str,
        expected: bool,
        *,
        rust_selected: str = "false",
        desktop_selected: str = "false",
        security_selected: str = "false",
        windows_store_selected: str = "false",
        windows_attach_selected: str = "false",
    ) -> None:
        result = subprocess.run(
            ["bash", "-e", "-c", self.script],
            cwd=ROOT,
            env={
                **os.environ,
                "RESULTS": payload,
                "RUST_SELECTED": rust_selected,
                "DESKTOP_SELECTED": desktop_selected,
                "SECURITY_SELECTED": security_selected,
                "WINDOWS_STORE_SELECTED": windows_store_selected,
                "WINDOWS_ATTACH_SELECTED": windows_attach_selected,
                "REQUIRED_JOBS": json.dumps(JOBS),
            },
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

    def test_every_declared_dependency_must_report_a_result(self) -> None:
        workflow = yaml.safe_load((ROOT / ".github/workflows/ci.yml").read_text())
        aggregate = workflow["jobs"]["ci-ok"]
        self.assertEqual(set(aggregate["needs"]), set(JOBS))
        self.assertEqual(set(json.loads(aggregate["steps"][0]["env"]["REQUIRED_JOBS"])), set(JOBS))
        for job in JOBS:
            with self.subTest(job=job):
                results = {name: {"result": "success"} for name in JOBS if name != job}
                self.assert_outcome(json.dumps(results), False)
        results = {job: {"result": "success"} for job in JOBS}
        results["unrecognized"] = {"result": "success"}
        self.assert_outcome(json.dumps(results), False)

    def test_selected_qualifications_cannot_skip_or_omit_selection(self) -> None:
        for job, argument in (
            ("desktop-qualification", "desktop_selected"),
            ("security-qualification", "security_selected"),
            ("work-store-qualification", "windows_store_selected"),
            ("work-attach-qualification", "windows_attach_selected"),
        ):
            results = {name: {"result": "success"} for name in JOBS}
            for selection in ("", "unknown", "TRUE"):
                with self.subTest(job=job, selection=selection):
                    self.assert_outcome(json.dumps(results), False, **{argument: selection})
            results[job] = {"result": "skipped"}
            self.assert_outcome(json.dumps(results), True, **{argument: "false"})
            self.assert_outcome(json.dumps(results), False, **{argument: "true"})
            results[job] = {"result": "success"}
            self.assert_outcome(json.dumps(results), True, **{argument: "true"})
            for status in ("failure", "cancelled", "abandoned", "queued", "in_progress", None):
                results[job] = {"result": status}
                self.assert_outcome(json.dumps(results), False, **{argument: "true"})

    def test_path_selected_qualifications_control_required_success(self) -> None:
        workflow = yaml.safe_load((ROOT / ".github/workflows/ci.yml").read_text())
        steps = workflow["jobs"]["changes"]["steps"]
        app = next(step for step in steps if step.get("id") == "app")
        qualifications = next(step for step in steps if step.get("id") == "qualifications")
        desktop = yaml.safe_load(app["with"]["filters"])["desktop"]
        security = yaml.safe_load(qualifications["with"]["filters"])["security"]
        self.assertEqual(qualifications["with"]["predicate-quantifier"], "every")

        def match(path: str, pattern: str) -> bool:
            # These filters use root globs and trailing **, not extglobs.
            root_match = pattern == "**" or "/" in pattern or "/" not in path
            return root_match and fnmatch.fnmatchcase(path, pattern)

        for path, expected_desktop, expected_security in (
            ("docs/design/example.md", False, False),
            ("README.md", False, False),
            ("assets/logo.svg", False, False),
            (".gitignore", False, False),
            ("clients/desktop/src/app.tsx", True, True),
            ("runtime/quantum-agent/src/work_service.rs", True, True),
            ("scripts/desktop/package-windows.ps1", True, True),
            ("package.json", True, True),
            ("package-lock.json", True, True),
            (".github/workflows/desktop-windows-package.yml", True, True),
            (".github/workflows/security.yml", False, True),
            (".github/workflows/ci.yml", True, True),
            ("packages/decepticon/README.md", False, True),
            ("telemetry-gateway/src/index.ts", False, True),
        ):
            with self.subTest(path=path):
                selected_desktop = any(match(path, pattern) for pattern in desktop)
                selected_security = all(
                    not match(path, pattern[1:])
                    if pattern.startswith("!")
                    else match(path, pattern)
                    for pattern in security
                )
                self.assertEqual(selected_desktop, expected_desktop)
                self.assertEqual(selected_security, expected_security)
                results = {job: {"result": "success"} for job in JOBS}
                results["desktop-qualification"] = {"result": "skipped"}
                results["security-qualification"] = {"result": "skipped"}
                self.assert_outcome(
                    json.dumps(results),
                    not selected_desktop and not selected_security,
                    desktop_selected=str(selected_desktop).lower(),
                    security_selected=str(selected_security).lower(),
                )

    def test_native_qualifications_cannot_skip_selected_storage_or_attach_changes(self) -> None:
        workflow = yaml.safe_load((ROOT / ".github/workflows/ci.yml").read_text())
        steps = workflow["jobs"]["changes"]["steps"]
        app = next(step for step in steps if step.get("id") == "app")
        filters = yaml.safe_load(app["with"]["filters"])
        for scope, job, argument, path in (
            (
                "windows-store",
                "work-store-qualification",
                "windows_store_selected",
                "runtime/quantum-agent/src/work_store/migration.rs",
            ),
            (
                "windows-store",
                "work-store-qualification",
                "windows_store_selected",
                "runtime/quantum-agent/tests/work_store_windows.rs",
            ),
            (
                "windows-store",
                "work-store-qualification",
                "windows_store_selected",
                "runtime/quantum-agent/Cargo.lock",
            ),
            (
                "windows-attach",
                "work-attach-qualification",
                "windows_attach_selected",
                "runtime/quantum-agent/src/work_attach.rs",
            ),
        ):
            with self.subTest(path=path):
                self.assertTrue(
                    any(fnmatch.fnmatchcase(path, pattern) for pattern in filters[scope])
                )
                results = {name: {"result": "success"} for name in JOBS}
                results[job] = {"result": "skipped"}
                self.assert_outcome(json.dumps(results), False, **{argument: "true"})
                self.assert_outcome(json.dumps(results), True, **{argument: "false"})

    def test_reusable_qualifications_preserve_exact_revision_and_manual_runs(self) -> None:
        workflow = yaml.safe_load((ROOT / ".github/workflows/ci.yml").read_text())
        for job, filename in (
            ("desktop-qualification", "desktop-windows-package.yml"),
            ("security-qualification", "security.yml"),
            ("work-store-qualification", "work-store-windows.yml"),
            ("work-attach-qualification", "work-attach-windows.yml"),
        ):
            call = workflow["jobs"][job]
            self.assertEqual(call["needs"], "changes")
            self.assertEqual(call["uses"], f"./.github/workflows/{filename}")
            called = yaml.load(
                (ROOT / ".github/workflows" / filename).read_text(), Loader=yaml.BaseLoader
            )
            self.assertIn("workflow_call", called["on"])
            self.assertIn("workflow_dispatch", called["on"])
            self.assertNotIn("pull_request", called["on"])
            self.assertNotIn("push", called["on"])
        desktop = workflow["jobs"]["desktop-qualification"]
        self.assertEqual(desktop["with"]["target_sha"], "${{ github.sha }}")
        called = yaml.load(
            (ROOT / ".github/workflows/desktop-windows-package.yml").read_text(),
            Loader=yaml.BaseLoader,
        )
        for trigger in ("workflow_call", "workflow_dispatch"):
            self.assertEqual(called["on"][trigger]["inputs"]["target_sha"]["required"], "true")
        for job in called["jobs"].values():
            self.assertEqual(job["env"]["TARGET_SHA"], "${{ inputs.target_sha }}")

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
            '{"launcher":{"result":"success"}}',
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
