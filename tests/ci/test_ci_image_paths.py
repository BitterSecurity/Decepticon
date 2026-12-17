"""Check that image inputs select their real CI build lane."""

from __future__ import annotations

import fnmatch
import unittest
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[2]
WORKFLOW = ROOT / ".github/workflows/ci.yml"


def matches(paths: list[str], changed: str) -> bool:
    return any(fnmatch.fnmatchcase(changed, pattern) for pattern in paths)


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
        copied = {
            "skillogy": (
                "packages/decepticon/decepticon/skillogy/server/app.py",
                "packages/decepticon/decepticon/skill_audit/__init__.py",
                "packages/decepticon/decepticon/skills/.graph/skills.cypher",
            ),
            "c2-havoc": ("containers/c2-havoc-entrypoint.sh",),
            "quantum-agent": (
                "runtime/quantum-agent/src/lib.rs",
                "packages/decepticon/decepticon/skills/benchmark/SKILL.md",
            ),
            "rea": ("containers/rea_service.py",),
            "public-web": ("runtime/sandbox-web/src/main.rs",),
        }
        for image, paths in copied.items():
            for changed in paths:
                with self.subTest(image=image, changed=changed):
                    self.assertTrue((ROOT / changed).is_file())
                    self.assertTrue(matches(self.docker[image], changed))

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
