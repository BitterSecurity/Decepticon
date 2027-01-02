"""Exercise the actual stable promotion decision without registry credentials."""

import json
import os
import re
import subprocess
from datetime import UTC, datetime, timedelta
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import TestCase, main

import yaml

WORKFLOW = Path(__file__).resolve().parents[2] / ".github/workflows/promote-stable.yml"
ROOT = WORKFLOW.parents[2]
STEPS = yaml.safe_load(WORKFLOW.read_text())["jobs"]["promote-stable"]["steps"]
SHELL = {step["id"]: step["run"] for step in STEPS if "id" in step}
APPROVED = {
    "version": "1.2.3",
    "status": "approved",
    "evidence": "https://github.com/BitterSecurity/Decepticon/pull/123",
}
HELD = {"version": "1.2.2", "status": "hold", "evidence": None}


class StableApprovalTests(TestCase):
    def test_promoted_images_match_release_and_compose_inventory(self) -> None:
        promoted = set(
            re.findall(r"^            (decepticon-[a-z0-9-]+)$", WORKFLOW.read_text(), re.M)
        )
        release = set(
            re.findall(
                r"^\s+- image: (decepticon-[a-z0-9-]+)$",
                (ROOT / ".github/workflows/release.yml").read_text(),
                re.M,
            )
        )
        candidate_script = (ROOT / "scripts/release-candidate.sh").read_text()
        candidate_block = re.search(r"^images=\((.*?)\)", candidate_script, re.M | re.S)
        self.assertIsNotNone(candidate_block)
        candidate = set(re.findall(r"decepticon-[a-z0-9-]+", candidate_block.group(1)))
        compose = set(
            re.findall(
                r"ghcr\.io/bittersecurity/(decepticon-[a-z0-9-]+):",
                (ROOT / "docker-compose.yml").read_text(),
            )
        )
        self.assertEqual(promoted, release)
        self.assertEqual(promoted, candidate)
        self.assertEqual(promoted, compose)

    def run_step(
        self, step: str, policy: dict, *, age: int = 8, days: str = "7", fails: bool = False
    ) -> str:
        with TemporaryDirectory() as tmp:
            output = Path(tmp) / "output"
            output.touch()
            policy_file = Path(tmp) / "policy"
            policy_file.write_text(json.dumps(policy))
            release_file = Path(tmp) / "release"
            release_file.write_text(
                json.dumps(
                    {
                        "tag_name": "v1.2.3",
                        "published_at": (datetime.now(UTC) - timedelta(days=age)).strftime(
                            "%Y-%m-%dT%H:%M:%SZ"
                        ),
                        "draft": False,
                        "prerelease": False,
                    }
                )
            )
            gh = Path(tmp) / "gh"
            gh.write_text(
                "#!/bin/bash\nset -eu\n"
                "if [[ $2 == -H ]]; then\n"
                "  [[ $4 == */stable-approval.json?ref=main ]] || exit 2\n"
                '  cat "$POLICY_FILE"\n'
                "else\n"
                "  [[ $2 == */releases/tags/v1.2.3 ]] || exit 3\n"
                '  cat "$RELEASE_FILE"\n'
                "fi\n"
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
                    "POLICY_FILE": str(policy_file),
                    "RELEASE_FILE": str(release_file),
                    "VERSION": "1.2.3",
                },
                timeout=5,
            )
            self.assertEqual(result.returncode == 0, not fails, result.stderr)
            return output.read_text()

    def test_hold_never_promotes(self) -> None:
        self.assertEqual(self.run_step("resolve", HELD), "promote=false\n")
        self.assertEqual(self.run_step("approval", HELD), "")

    def test_exact_reviewed_version_promotes_after_soak(self) -> None:
        self.assertEqual(self.run_step("resolve", APPROVED), "promote=true\nversion=1.2.3\n")
        self.assertEqual(self.run_step("approval", APPROVED), "approved=true\n")

    def test_soak_floor_and_longer_window(self) -> None:
        self.assertEqual(self.run_step("resolve", APPROVED, age=6, days="0"), "promote=false\n")
        self.assertEqual(self.run_step("resolve", APPROVED, age=8, days="09"), "promote=false\n")
        for invalid in ("-1", "2+2", "9" * 30):
            self.assertEqual(self.run_step("resolve", APPROVED, days=invalid, fails=True), "")

    def test_invalid_policy_and_evidence_never_promote(self) -> None:
        for policy in (
            {"status": "approved", "version": "../1.2.3"},
            {"status": "unknown", "version": "1.2.3"},
            APPROVED | {"evidence": "https://example.org/pull/1"},
        ):
            with self.subTest(policy=policy):
                resolve_fails = (
                    policy.get("version") != "1.2.3" or policy.get("status") == "unknown"
                )
                self.run_step("resolve", policy, fails=resolve_fails)
                approval_fails = policy.get("version") == "1.2.3" and policy.get("status") != "hold"
                self.assertEqual(self.run_step("approval", policy, fails=approval_fails), "")


if __name__ == "__main__":
    main()
