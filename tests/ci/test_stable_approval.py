"""Run the promotion workflow's decision steps without a registry or credentials."""

import json
import os
import subprocess
from datetime import UTC, datetime, timedelta
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import TestCase, main

import yaml

WORKFLOW = Path(__file__).resolve().parents[2] / ".github/workflows/promote-stable.yml"
STEPS = yaml.safe_load(WORKFLOW.read_text())["jobs"]["promote-stable"]["steps"]
SHELL = {step["id"]: step["run"] for step in STEPS if "id" in step}
APPROVED = {
    "version": "1.2.3",
    "status": "approved",
    "evidence": "https://github.com/BitterSecurity/Decepticon/pull/123",
}


class StableApprovalTests(TestCase):
    def run_step(self, step: str, response: str, *, days: str = "7", fails: bool = False) -> str:
        with TemporaryDirectory() as tmp:
            output = Path(tmp) / "output"
            output.touch()
            # The real jq selector receives the release array from a local file.
            fixture = Path(tmp) / "response"
            fixture.write_text(response)
            gh = Path(tmp) / "gh"
            gh.write_text(
                "#!/bin/bash\nset -eu\nif [[ $2 == -H ]]; then\n"
                "  [[ $4 == */stable-approval.json?ref=main ]] || exit 2\n"
                '  cat "$FIXTURE"\nelse\n  jq -r "$4" "$FIXTURE"\nfi\n'
            )
            gh.chmod(0o700)
            result = subprocess.run(
                ["bash", "-c", SHELL[step]],
                capture_output=True,
                text=True,
                env={
                    "PATH": f"{tmp}:{os.environ['PATH']}",
                    "GITHUB_OUTPUT": str(output),
                    "GITHUB_STEP_SUMMARY": str(Path(tmp) / "summary"),
                    "GITHUB_REPOSITORY": "BitterSecurity/Decepticon",
                    "SOAK_DAYS_INPUT": days,
                    "FIXTURE": str(fixture),
                    "VERSION": "1.2.3",
                },
                timeout=5,
            )
            self.assertEqual(result.returncode == 0, not fails, result.stderr)
            return output.read_text()

    def test_only_matching_approval_allows_promotion(self) -> None:
        self.assertEqual(self.run_step("approval", json.dumps(APPROVED)), "approved=true\n")
        for decision in ({"status": "hold"}, APPROVED | {"version": "1.2.2"}):
            self.assertEqual(self.run_step("approval", json.dumps(decision)), "")

    def test_missing_malformed_and_foreign_decisions_never_approve(self) -> None:
        for raw in (
            "",
            "{",
            "{}",
            json.dumps(APPROVED) * 2,
            json.dumps(APPROVED | {"evidence": "https://example.org/pull/1"}),
        ):
            with self.subTest(raw=raw):
                self.assertEqual(self.run_step("approval", raw, fails=True), "")

    def test_age_floor_and_longer_soak_survive_approval(self) -> None:
        now = datetime.now(UTC)
        releases = [
            {
                "tag_name": tag,
                "published_at": (now - timedelta(days=age)).strftime("%Y-%m-%dT%H:%M:%SZ"),
                "draft": draft,
                "prerelease": preview,
            }
            for tag, age, draft, preview in (
                ("v1.2.3", 8, False, False),
                ("v1.2.4", 6, False, False),
                ("v1.3.0", 10, True, False),
                ("v1.4.0", 12, False, True),
            )
        ]
        self.assertIn("version=1.2.3", self.run_step("resolve", json.dumps(releases), days="0"))
        self.assertEqual(
            self.run_step("resolve", json.dumps(releases), days="09"), "promote=false\n"
        )
        for invalid in ("-1", "2+2", "9" * 30):
            self.assertEqual(self.run_step("resolve", "[]", days=invalid, fails=True), "")


if __name__ == "__main__":
    main()
