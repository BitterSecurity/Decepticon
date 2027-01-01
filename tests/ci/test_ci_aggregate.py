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
    "secret-scan",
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
        scanner_selected: str = "false",
        compose_selected: str = "false",
        python_selected: str = "false",
        cli_selected: str = "false",
        launcher_selected: str = "false",
        docker_selected: str = "false",
        telemetry_selected: str = "false",
        desktop_selected: str = "false",
        security_selected: str = "false",
        security_lane_selected: str = "false",
        actionlint_selected: str = "false",
        secret_scan_selected: str = "true",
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
                "SCANNER_SELECTED": scanner_selected,
                "COMPOSE_SELECTED": compose_selected,
                "PYTHON_SELECTED": python_selected,
                "CLI_SELECTED": cli_selected,
                "LAUNCHER_SELECTED": launcher_selected,
                "DOCKER_SELECTED": docker_selected,
                "TELEMETRY_SELECTED": telemetry_selected,
                "DESKTOP_SELECTED": desktop_selected,
                "SECURITY_SELECTED": security_selected,
                "SECURITY_LANE_SELECTED": security_lane_selected,
                "ACTIONLINT_SELECTED": actionlint_selected,
                "SECRET_SCAN_SELECTED": secret_scan_selected,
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
            any(fnmatch.fnmatchcase("clients/tui/src/index.ts", pattern) for pattern in rust_paths)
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
        self.assert_outcome(
            json.dumps({job: {"result": "success", "outputs": {}} for job in JOBS}),
            True,
        )
        # Every lane skipped is NOT a pass: secret-scan is always
        # selected, so a docs-only PR still needs it to succeed.
        self.assert_outcome(
            json.dumps({job: {"result": "skipped", "outputs": {}} for job in JOBS}),
            False,
        )
        mixed = {job: {"result": "success"} for job in JOBS}
        for job in ("python", "docker-build", "docker-build-arm64", "telemetry"):
            mixed[job] = {"result": "skipped"}
        self.assert_outcome(json.dumps(mixed), True)
        # Docs-only PR shape: dependency audit and actionlint skip,
        # secret scan runs and succeeds.
        docs_only = {job: {"result": "skipped"} for job in JOBS}
        docs_only["changes"] = {"result": "success"}
        docs_only["secret-scan"] = {"result": "success"}
        self.assert_outcome(json.dumps(docs_only), True)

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

    def test_full_run_requires_every_selected_lane_to_execute(self) -> None:
        selected = {
            "rust_selected": "true",
            "scanner_selected": "true",
            "compose_selected": "true",
            "python_selected": "true",
            "cli_selected": "true",
            "launcher_selected": "true",
            "docker_selected": "true",
            "telemetry_selected": "true",
            "desktop_selected": "true",
            "security_selected": "true",
            "windows_store_selected": "true",
            "windows_attach_selected": "true",
            "security_lane_selected": "true",
            "actionlint_selected": "true",
            "secret_scan_selected": "true",
        }
        results = {job: {"result": "success"} for job in JOBS}
        self.assert_outcome(json.dumps(results), True, **selected)
        for job in JOBS:
            if job == "changes":
                continue
            with self.subTest(job=job):
                results[job] = {"result": "skipped"}
                self.assert_outcome(json.dumps(results), False, **selected)
                results[job] = {"result": "success"}

    def test_manual_full_run_forces_all_outputs_and_coverage(self) -> None:
        workflow = yaml.load(
            (ROOT / ".github/workflows/ci.yml").read_text(), Loader=yaml.BaseLoader
        )
        self.assertIn("workflow_dispatch", workflow["on"])
        changes = workflow["jobs"]["changes"]
        for step in changes["steps"]:
            if step.get("id") in {"app", "qualifications", "docker"}:
                self.assertEqual(step["if"], "github.event_name != 'workflow_dispatch'")
        for name, expression in changes["outputs"].items():
            self.assertIn("github.event_name == 'workflow_dispatch'", expression, name)
        self.assertIn('"sandbox"', changes["outputs"]["docker-images"])
        self.assertIn('"quantum-agent"', changes["outputs"]["docker-images"])
        python_steps = workflow["jobs"]["python"]["steps"]
        coverage = next(
            step for step in python_steps if step.get("name", "").startswith("Pytest with coverage")
        )
        self.assertIn("workflow_dispatch", coverage["if"])
        self.assertIn(
            "format('{0}^', github.sha)",
            workflow["jobs"]["secret-scan"]["steps"][1]["with"]["base"],
        )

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
            ("clients/tui/package.json", True, True),
            ("clients/launcher/go.mod", True, True),
            ("crates/example/Cargo.toml", True, True),
            ("packages/example/pyproject.toml", True, True),
            ("runtime/quantum-agent/src/work_service.rs", True, True),
            ("scripts/desktop/package-windows.ps1", True, True),
            ("package.json", True, True),
            ("package-lock.json", True, True),
            (".github/workflows/desktop-boundary.yml", True, True),
            (".github/workflows/desktop-windows-package.yml", True, True),
            ("tests/ci/test_desktop_boundary.py", True, True),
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
            ("desktop-qualification", "desktop-boundary.yml"),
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
            (ROOT / ".github/workflows/desktop-boundary.yml").read_text(),
            Loader=yaml.BaseLoader,
        )
        for trigger in ("workflow_call", "workflow_dispatch"):
            self.assertEqual(called["on"][trigger]["inputs"]["target_sha"]["required"], "true")
        for job in called["jobs"].values():
            self.assertEqual(job["env"]["TARGET_SHA"], "${{ inputs.target_sha }}")

    def test_security_actionlint_and_secret_scan_gates(self) -> None:
        workflow = yaml.safe_load((ROOT / ".github/workflows/ci.yml").read_text())
        jobs = workflow["jobs"]
        steps = jobs["changes"]["steps"]
        app = next(step for step in steps if step.get("id") == "app")
        filters = yaml.safe_load(app["with"]["filters"])
        self.assertEqual(
            jobs["changes"]["outputs"]["workflows"],
            "${{ github.event_name == 'workflow_dispatch' && 'true' || steps.app.outputs.workflows }}",
        )
        for path, expected in (
            (".github/workflows/ci.yml", True),
            (".github/actions/setup/action.yml", True),
            ("README.md", False),
            ("docs/setup-guide.md", False),
        ):
            with self.subTest(path=path):
                self.assertEqual(
                    any(fnmatch.fnmatchcase(path, pattern) for pattern in filters["workflows"]),
                    expected,
                )

        security = jobs["security"]
        self.assertEqual(security["name"], "Security (pip-audit)")
        self.assertEqual(security["needs"], "changes")
        self.assertEqual(
            security["if"],
            "github.event_name == 'push' || needs.changes.outputs.security-qualification == 'true'",
        )
        actionlint = jobs["actionlint"]
        self.assertEqual(actionlint["needs"], "changes")
        self.assertEqual(
            actionlint["if"],
            "github.event_name == 'push' || needs.changes.outputs.workflows == 'true'",
        )

        # Secret scan always runs (no job-level if), diff-scoped, with
        # the same pinned TruffleHog and verified-only policy that
        # security.yml used.
        secret_scan = jobs["secret-scan"]
        self.assertNotIn("if", secret_scan)
        checkout, trufflehog = secret_scan["steps"]
        self.assertEqual(checkout["with"]["fetch-depth"], 0)
        self.assertTrue(trufflehog["uses"].startswith("trufflesecurity/trufflehog@"))
        self.assertEqual(trufflehog["with"]["extra_args"], "--only-verified")
        self.assertIn("github.event.pull_request.base.sha", trufflehog["with"]["base"])
        self.assertIn("github.event.merge_group.base_sha", trufflehog["with"]["base"])
        self.assertIn("github.event.pull_request.head.sha", trufflehog["with"]["head"])
        self.assertIn("github.event.merge_group.head_sha", trufflehog["with"]["head"])

        # The security.yml copy is the scheduled/manual full-history
        # audit only; reusable-workflow calls must not rescan the diff.
        security_workflow = yaml.safe_load((ROOT / ".github/workflows/security.yml").read_text())
        self.assertEqual(
            security_workflow["jobs"]["secrets"]["if"],
            "github.event_name == 'schedule' || github.event_name == 'workflow_dispatch'",
        )
        ci_trufflehog = trufflehog["uses"]
        scheduled_trufflehog = security_workflow["jobs"]["secrets"]["steps"][1]["uses"]
        self.assertEqual(ci_trufflehog, scheduled_trufflehog)

        # Selected lanes cannot skip; unselected lanes may.
        for job, argument in (
            ("security", "security_lane_selected"),
            ("actionlint", "actionlint_selected"),
            ("secret-scan", "secret_scan_selected"),
        ):
            results = {name: {"result": "success"} for name in JOBS}
            for selection in ("", "unknown", "TRUE"):
                with self.subTest(job=job, selection=selection):
                    self.assert_outcome(json.dumps(results), False, **{argument: selection})
            results[job] = {"result": "skipped"}
            self.assert_outcome(json.dumps(results), False, **{argument: "true"})
            if job != "secret-scan":
                self.assert_outcome(json.dumps(results), True, **{argument: "false"})
            results[job] = {"result": "success"}
            self.assert_outcome(json.dumps(results), True, **{argument: "true"})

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
