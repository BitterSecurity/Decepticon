"""Exercise the release and recovery shell without writing to any registry."""

from __future__ import annotations

import hashlib
import json
import os
import re
import subprocess
import tempfile
import unittest
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[4]
SCRIPT = ROOT / "scripts/release-candidate.sh"
COMMIT = "a" * 40
ASSETS = (
    "checksums.txt",
    "config-checksums.txt",
    "agent-skill-checksums.txt",
    *(
        f"decepticon-{os_name}-{arch}{suffix}"
        for os_name, suffix in (("darwin", ""), ("linux", ""), ("windows", ".exe"))
        for arch in ("amd64", "arm64")
    ),
)
PROJECTS = ("decepticon-core", "decepticon", "decepticon-sdk")

# The real Bash talks to these local stand-ins, never to hosted services.
REMOTE = r"""#!/usr/bin/env python3
import hashlib
import json
import os
import shutil
import sys
from pathlib import Path

root = Path(os.environ["FIXTURE"])
release = root / "draft"
args = sys.argv[1:]
cli = Path(sys.argv[0]).name
if cli == "gh" and args[:2] == ["api", "--paginate"]:
    published = root / "published.json"
    others = json.loads(published.read_text()) if published.exists() else []
    print(json.dumps([*others, {
        "draft": True,
        "tag_name": os.environ["GITHUB_REF_NAME"],
        "assets": [
            {"name": p.name, "state": "uploaded", "digest": "sha256:" + hashlib.sha256(p.read_bytes()).hexdigest()}
            for p in release.iterdir()
        ],
    }]))
elif cli == "gh" and args[:1] == ["api"] and len(args) == 2:
    print((root / "run.json").read_text())
elif cli == "gh" and args[:2] == ["release", "upload"]:
    for src in args[3:args.index("--repo")]:
        shutil.copyfile(src, release / Path(src).name)
elif cli == "gh" and args[:2] == ["release", "download"]:
    name = args[args.index("--pattern") + 1]
    target = Path(args[args.index("--dir") + 1]) / name
    shutil.copyfile(release / name, target)
elif cli == "docker" and args[:3] == ["buildx", "imagetools", "inspect"]:
    print(json.dumps({"digest": "sha256:" + hashlib.sha256((args[3] + os.getenv("IMAGE_GENERATION", "")).encode()).hexdigest()}))
elif cli == "curl":
    project = args[-1].split("/")[-3]
    result = root / f"{project}.json"
    if result.exists():
        shutil.copyfile(result, args[args.index("--output") + 1])
        print("200", end="")
    else:
        print("404", end="")
elif (
    cli == "gh" and args[:2] in (["release", "edit"], ["api", "--method"])
    or cli == "docker" and args[:3] == ["buildx", "imagetools", "create"]
):
    with (root / "mutations.jsonl").open("a") as stream:
        print(json.dumps([cli, *args]), file=stream)
else:
    sys.exit(f"Unexpected invocation: {cli} {args}")
"""


class ReleaseCandidateTests(unittest.TestCase):
    def setUp(self) -> None:
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.cwd = Path(temp.name)
        self.env = os.environ | {
            "PATH": f"{self.cwd}:{os.environ['PATH']}",
            "FIXTURE": str(self.cwd),
            "GITHUB_REF_NAME": "v2.2.3",
            "GITHUB_REF_TYPE": "tag",
            "GITHUB_REPOSITORY": "BitterSecurity/Decepticon",
            "GITHUB_SHA": COMMIT,
            "CANDIDATE_RUN": "12345",
            "PUBLISH_RUN": "67890",
        }
        for command in ("gh", "docker", "curl"):
            shim = self.cwd / command
            shim.write_text(REMOTE)
            shim.chmod(0o755)
        self.draft = self.cwd / "draft"
        self.draft.mkdir()
        for name in ASSETS:
            (self.draft / name).write_text(name)
        self.dist = self.cwd / "dist"
        self.dist.mkdir()
        self.run_metadata()

    def run_metadata(self, **overrides: str) -> None:
        metadata = {
            "event": "push",
            "path": ".github/workflows/release.yml",
            "head_branch": self.env["GITHUB_REF_NAME"],
            "head_sha": COMMIT,
            "conclusion": "success",
            "status": "completed",
        }
        (self.cwd / "run.json").write_text(json.dumps(metadata | overrides))

    def run_shell(self, *command: str, success: bool = True) -> subprocess.CompletedProcess[str]:
        result = subprocess.run(
            ["bash", *command],
            cwd=self.cwd,
            env=self.env,
            capture_output=True,
            text=True,
            timeout=10,
            check=False,
        )
        self.assertEqual(result.returncode == 0, success, result.stdout + result.stderr)
        return result

    def prepare_assets(self, version: str) -> None:
        jobs = yaml.safe_load((ROOT / ".github/workflows/release.yml").read_text())["jobs"]
        for job in ("docker", "docker-heavy-merge"):
            matrix = jobs[job]["strategy"]["matrix"]
            images = (
                matrix["image"]
                if "image" in matrix
                else [row["image"] for row in matrix["include"]]
            )
            for image in images:
                name = f"bittersecurity-{image}_{version.replace('.', '_')}.cyclonedx.json"
                (self.draft / name).write_text(image)
        self.env["GITHUB_REF_NAME"] = f"v{version}"
        pep440_version = version.replace("-rc.", "rc")
        for project in PROJECTS:
            stem = project.replace("-", "_") + "-" + pep440_version
            records = []
            for filename in (stem + "-py3-none-any.whl", stem + ".tar.gz"):
                data = filename.encode()
                (self.dist / filename).write_bytes(data)
                records.append(
                    {
                        "filename": filename,
                        "digests": {"sha256": hashlib.sha256(data).hexdigest()},
                        "yanked": False,
                    }
                )
            (self.cwd / f"{project}.json").write_text(json.dumps({"urls": records}))

    def stage(self, version: str = "2.2.3") -> None:
        self.prepare_assets(version)
        self.run_shell(str(SCRIPT), "stage")
        self.assertEqual(self.mutations(), [])
        approval = hashlib.sha256((self.draft / "release-candidate.txt").read_bytes()).hexdigest()
        self.env["CANDIDATE_SHA256"] = approval

    def mutations(self) -> list[list[str]]:
        history = self.cwd / "mutations.jsonl"
        return (
            [json.loads(row) for row in history.read_text().splitlines()]
            if history.exists()
            else []
        )

    def test_missing_sbom_blocks_candidate_even_with_another_version_present(self) -> None:
        self.prepare_assets("3.0.0")
        missing = self.draft / "bittersecurity-decepticon-skillogy_3_0_0.cyclonedx.json"
        missing.rename(self.draft / missing.name.replace("3_0_0", "3_0_0-rc_1"))
        result = self.run_shell(str(SCRIPT), "stage", success=False)
        self.assertIn(missing.name, result.stderr)
        self.assertFalse((self.draft / "release-candidate.txt").exists())
        self.assertEqual(self.mutations(), [])

    def test_candidate_image_names_match_build_and_stable_inventories(self) -> None:
        self.stage("2.2.3-rc.1")
        workflows = ROOT / ".github/workflows"
        jobs = yaml.safe_load((workflows / "release.yml").read_text())["jobs"]
        standard = jobs["docker"]["strategy"]["matrix"]["include"]
        native = jobs["docker-heavy"]["strategy"]["matrix"]["include"]
        merged = jobs["docker-heavy-merge"]["strategy"]["matrix"]["image"]
        # One manifest per native image, even when platforms build separately.
        self.assertCountEqual(merged, {row["image"] for row in native})
        expected = [row["image"] for row in standard] + merged
        self.assertEqual(len(expected), len(set(expected)))

        refs = (self.draft / "image-digests.txt").read_text().splitlines()
        names = [ref.rsplit("/", 1)[-1].split(":", 1)[0] for ref in refs]
        self.assertCountEqual(names, expected)
        record = (self.draft / "release-candidate.txt").read_text().splitlines()
        self.assertCountEqual(
            [line.split()[2] for line in record if line.startswith("image ")], expected
        )

        stable = yaml.safe_load((workflows / "promote-stable.yml").read_text())
        steps = stable["jobs"]["promote-stable"]["steps"]
        scripts = "\n".join(step.get("run", "") for step in steps)
        inventories = re.findall(r"(?ms)^\s*images=\((.*?)\)", scripts)
        self.assertEqual(len(inventories), 1)
        self.assertCountEqual(inventories[0].split(), expected)

    def test_qualified_release_promotes_only_approved_image_digests(self) -> None:
        self.stage()
        self.run_shell(str(SCRIPT), "verify-run")
        self.run_shell(str(SCRIPT), "verify")
        self.run_shell(str(SCRIPT), "publish")
        approved_refs = (self.draft / "image-digests.txt").read_text().splitlines()
        self.assertEqual(self.mutations()[0][-2:], ["--draft=false", "--prerelease=false"])
        pushes = self.mutations()[1:]
        self.assertEqual(len(pushes), 8)
        for push, ref in zip(pushes, approved_refs, strict=True):
            name, digest = ref.split("@")
            image = name.rsplit(":", 1)[0]
            self.assertEqual(push[-2:], [f"{image}:latest", f"{image}@{digest}"])

    def test_preview_undrafts_without_moving_a_channel(self) -> None:
        self.stage("2.2.3-rc.1")
        self.run_shell(str(SCRIPT), "verify")
        self.run_shell(str(SCRIPT), "publish")
        self.assertEqual(len(self.mutations()), 1)
        self.assertIn("--prerelease=true", self.mutations()[0])

    def test_delayed_approval_cannot_roll_back_latest(self) -> None:
        self.stage()
        (self.cwd / "published.json").write_text(
            json.dumps(
                [
                    {"tag_name": "v3.0.0", "draft": True, "prerelease": False},
                    {"tag_name": "v3.0.0-rc.1", "draft": False, "prerelease": True},
                    {"tag_name": "v2.2.2", "draft": False, "prerelease": False},
                ]
            )
        )
        self.run_shell(str(SCRIPT), "verify")
        (self.cwd / "published.json").write_text(
            json.dumps([{"tag_name": "v2.2.10", "draft": False, "prerelease": False}])
        )
        for step in ("verify", "publish"):
            result = self.run_shell(str(SCRIPT), step, success=False)
            self.assertIn("newer final v2.2.10", result.stderr)
        self.assertEqual(self.mutations(), [])

    def test_changed_run_or_unapproved_ref_is_rejected(self) -> None:
        self.stage()
        for overrides in (
            {"head_sha": "c" * 40},
            {"head_branch": "main"},
            {"conclusion": "skipped"},
            {"event": "workflow_dispatch"},
        ):
            with self.subTest(overrides=overrides):
                self.run_metadata(**overrides)
                self.run_shell(str(SCRIPT), "verify-run", success=False)
        self.env["GITHUB_REF_TYPE"] = "branch"
        self.run_shell(str(SCRIPT), "publish", success=False)
        self.assertEqual(self.mutations(), [])

    def test_changed_wheel_fails_before_pypi(self) -> None:
        self.stage()
        (self.dist / "decepticon-2.2.3-py3-none-any.whl").write_text("different")
        result = self.run_shell(str(SCRIPT), "verify", success=False)
        self.assertIn("Live artifacts differ", result.stderr)

    def test_extra_github_asset_cannot_bypass_approval(self) -> None:
        (self.draft / "candidate-sbom.json").write_text("included at staging")
        self.stage()
        self.run_shell(str(SCRIPT), "verify")
        (self.draft / "unreviewed.txt").write_text("added after staging")
        self.run_shell(str(SCRIPT), "verify", success=False)
        self.run_shell(str(SCRIPT), "publish", success=False)
        self.assertEqual(self.mutations(), [])

    def test_changed_approval_or_registry_digest_never_moves_channel(self) -> None:
        self.stage()
        approved = self.env["CANDIDATE_SHA256"]
        self.env["CANDIDATE_SHA256"] = "0" * 64
        result = self.run_shell(str(SCRIPT), "publish", success=False)
        self.assertIn("approved SHA-256", result.stderr)
        self.env["CANDIDATE_SHA256"] = approved
        self.env["IMAGE_GENERATION"] = "changed"
        result = self.run_shell(str(SCRIPT), "publish", success=False)
        self.assertIn("does not match the registry", result.stderr)
        self.assertEqual(self.mutations(), [])

    def test_only_approved_pypi_files_can_be_uploaded_or_promoted(self) -> None:
        self.stage()
        distribution = self.cwd / "decepticon-sdk.json"
        original = json.loads(distribution.read_text())
        distribution.unlink()
        self.run_shell(str(SCRIPT), "verify")
        distribution.write_text(json.dumps({"urls": original["urls"][1:]}))
        self.run_shell(str(SCRIPT), "verify")
        result = self.run_shell(str(SCRIPT), "publish", success=False)
        self.assertIn("missing an approved distribution", result.stderr)

        for unexpected in ("changed-wheel", "extra-wheel"):
            with self.subTest(unexpected=unexpected):
                uploaded = json.loads(json.dumps(original))
                if unexpected == "changed-wheel":
                    uploaded["urls"][0]["digests"]["sha256"] = "b" * 64
                else:
                    uploaded["urls"].append(
                        {
                            "filename": "decepticon_sdk-2.2.3-py3-none-manylinux_x86_64.whl",
                            "digests": {"sha256": "b" * 64},
                            "yanked": False,
                        }
                    )
                distribution.write_text(json.dumps(uploaded))
                for step in ("verify", "publish"):
                    result = self.run_shell(str(SCRIPT), step, success=False)
                    self.assertIn("contains an unapproved distribution", result.stderr)
        self.assertEqual(self.mutations(), [])

    def test_recovery_only_retries_failed_manual_publication(self) -> None:
        workflow = yaml.safe_load((ROOT / ".github/workflows/release-recover.yml").read_text())
        recover = workflow["jobs"]["retry"]["steps"][0]["run"]
        self.run_metadata(conclusion="failure")
        self.run_shell("-c", recover, success=False)
        self.run_metadata(event="workflow_dispatch", conclusion="success")
        self.run_shell("-c", recover, success=False)
        self.assertEqual(self.mutations(), [])
        self.run_metadata(event="workflow_dispatch", conclusion="failure")
        self.run_shell("-c", recover)
        self.assertEqual(
            self.mutations(),
            [
                [
                    "gh",
                    "api",
                    "--method",
                    "POST",
                    "repos/BitterSecurity/Decepticon/actions/runs/67890/rerun-failed-jobs",
                ]
            ],
        )


if __name__ == "__main__":
    unittest.main()
