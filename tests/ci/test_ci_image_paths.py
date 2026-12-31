"""Check that image inputs select their real CI build lane."""

from __future__ import annotations

import fnmatch
import shlex
import unittest
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[2]
WORKFLOW = ROOT / ".github/workflows/ci.yml"


def matches(paths: list[str], changed: str) -> bool:
    return any(fnmatch.fnmatchcase(changed, pattern) for pattern in paths)


def local_copy_sources(dockerfile: str) -> list[str]:
    sources = []
    for line in dockerfile.splitlines():
        stripped = line.lstrip()
        instruction = stripped.split(None, 1)[0].upper() if stripped else ""
        if instruction not in {"COPY", "ADD"}:
            continue
        words = shlex.split(stripped, comments=True)
        flags = [word for word in words[1:] if word.startswith("--")]
        if any(flag.startswith("--from=") for flag in flags):
            continue
        operands = [word for word in words[1:] if not word.startswith("--")]
        if len(operands) < 2 or any(word.startswith("[") for word in operands):
            raise ValueError(f"unsupported Dockerfile copy: {line}")
        for source in operands[:-1]:
            if source.startswith(("http://", "https://")):
                continue
            if any(character in source for character in "$*?["):
                raise ValueError(f"nonliteral Dockerfile copy: {line}")
            sources.append(source)
    return sources


def copied_files(dockerfile: str) -> list[str]:
    result = []
    for source in local_copy_sources(dockerfile):
        path = ROOT / source
        if path.is_file():
            result.append(source)
        elif path.is_dir():
            files = [
                child.relative_to(ROOT).as_posix() for child in path.rglob("*") if child.is_file()
            ]
            if not files:
                raise ValueError(f"empty Dockerfile copy source: {source}")
            result.extend(files)
        else:
            raise ValueError(f"missing Dockerfile copy source: {source}")
    return result


class ImagePathTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        workflow = yaml.safe_load(WORKFLOW.read_text())
        cls.workflow = workflow
        steps = workflow["jobs"]["changes"]["steps"]
        cls.app = yaml.safe_load(
            next(step for step in steps if step.get("id") == "app")["with"]["filters"]
        )
        cls.docker = yaml.safe_load(
            next(step for step in steps if step.get("id") == "docker")["with"]["filters"]
        )

    def test_every_dockerfile_selects_its_matrix_image(self) -> None:
        dockerfiles = sorted((ROOT / "containers").glob("*.Dockerfile"))
        self.assertTrue(dockerfiles)
        self.assertEqual(set(self.docker), {path.stem for path in dockerfiles})
        for path in dockerfiles:
            changed = path.relative_to(ROOT).as_posix()
            with self.subTest(changed=changed):
                self.assertTrue(matches(self.docker[path.stem], changed))

    def test_copied_sources_select_their_image(self) -> None:
        for image in ("skillogy", "c2-havoc", "quantum-agent", "rea"):
            dockerfile = (ROOT / "containers" / f"{image}.Dockerfile").read_text()
            paths = copied_files(dockerfile)
            self.assertTrue(paths, image)
            for changed in paths:
                with self.subTest(image=image, changed=changed):
                    self.assertTrue(matches(self.docker[image], changed))

    def test_scanner_source_changes_rebuild_the_sandbox_image(self) -> None:
        scanner = ROOT / "sandbox/tools/scanner"
        sources = [scanner / "Cargo.toml", scanner / "Cargo.lock"]
        sources.extend(path for path in (scanner / "src").rglob("*") if path.is_file())
        sources = sorted(path.relative_to(ROOT).as_posix() for path in sources)
        self.assertTrue(sources)
        for changed in sources:
            with self.subTest(changed=changed):
                self.assertTrue(matches(self.docker["sandbox"], changed))

    def test_web_source_changes_rebuild_the_sandbox_image(self) -> None:
        web = ROOT / "sandbox/tools/web"
        sources = sorted(
            path.relative_to(ROOT).as_posix() for path in web.rglob("*") if path.is_file()
        )
        self.assertTrue(sources)
        for changed in sources:
            with self.subTest(changed=changed):
                self.assertTrue(matches(self.docker["sandbox"], changed))

    def test_scanner_changes_select_standalone_cargo_lane(self) -> None:
        scanner_paths = self.app["scanner"]
        for changed in (
            "sandbox/tools/scanner/Cargo.toml",
            "sandbox/tools/scanner/Cargo.lock",
            "sandbox/tools/scanner/src/lib.rs",
            "sandbox/tools/scanner/tests/cli.rs",
            "sandbox/tools/scanner/fixtures/legacy_patterns.json",
        ):
            with self.subTest(changed=changed):
                self.assertTrue(matches(scanner_paths, changed))

        for image_irrelevant in (
            "sandbox/tools/scanner/tests/cli.rs",
            "sandbox/tools/scanner/fixtures/legacy_patterns.json",
        ):
            with self.subTest(image_irrelevant=image_irrelevant):
                self.assertFalse(matches(self.docker["sandbox"], image_irrelevant))

        job = self.workflow["jobs"]["sandbox-scanner"]
        self.assertEqual(job["needs"], "changes")
        self.assertEqual(job["if"], "needs.changes.outputs.scanner == 'true'")
        self.assertIn("sandbox-scanner", self.workflow["jobs"]["ci-ok"]["needs"])
        commands = "\n".join(step.get("run", "") for step in job["steps"])
        self.assertIn("cargo +1.100 fmt --all --check", commands)
        for command in ("check", "test", "clippy"):
            self.assertIn(f"cargo +1.100 {command} --locked --all-targets", commands)

    def test_custom_openai_shared_rule_and_fixture_trigger_all_consumers(self) -> None:
        shared_rule = "packages/decepticon-core/decepticon_core/types/custom_openai.py"
        shared_fixture = "runtime/quantum-agent/fixtures/custom_openai_cases.json"
        self.assertIn(shared_rule, self.docker["litellm"])
        for name in ("quantum-litellm-inventory", "release-proxy-qualification"):
            with self.subTest(workflow=name):
                workflow = yaml.load(
                    WORKFLOW.with_name(f"{name}.yml").read_text(), Loader=yaml.BaseLoader
                )
                self.assertIn(shared_rule, workflow["on"]["pull_request"]["paths"])
        for lane in ("python", "cli", "launcher", "rust"):
            with self.subTest(lane=lane):
                self.assertTrue(matches(self.app[lane], shared_fixture))
        self.assertTrue(matches(self.app["python"], "scripts/generate_custom_openai_rule.py"))

    def test_new_unmatched_copy_fails_source_coverage(self) -> None:
        image = "skillogy"
        dockerfile = (ROOT / "containers" / f"{image}.Dockerfile").read_text()
        dockerfile += "\nCOPY packages/decepticon-core/decepticon_core/__init__.py /app/new.py\n"
        uncovered = [
            source for source in copied_files(dockerfile) if not matches(self.docker[image], source)
        ]
        self.assertEqual(uncovered, ["packages/decepticon-core/decepticon_core/__init__.py"])

    def test_python_and_compose_changes_select_their_lanes(self) -> None:
        for changed in ("scripts/changelog/sync.py", "config/litellm.yaml"):
            with self.subTest(changed=changed):
                self.assertTrue(matches(self.app["python"], changed))
        for changed in ("docker-compose.havoc.yml", "docker-compose.quantum.yml"):
            with self.subTest(changed=changed):
                self.assertTrue(matches(self.app["compose"], changed))

    def test_compose_validation_includes_havoc_and_quantum(self) -> None:
        steps = self.workflow["jobs"]["compose-validate"]["steps"]
        commands = "\n".join(step.get("run", "") for step in steps)
        self.assertIn("docker-compose.havoc.yml", commands)
        self.assertIn("docker-compose.quantum.yml", commands)
        for name in (
            "DECEPTICON_QUANTUM_UID",
            "DECEPTICON_QUANTUM_GID",
            "DECEPTICON_QUANTUM_MODEL",
        ):
            self.assertIn(name, commands)


if __name__ == "__main__":
    unittest.main()
