# /// script
# requires-python = ">=3.11"
# dependencies = ["hatchling==1.33.0"]
# ///
"""Run with uv run --script tests/qualification/package_privacy.py."""

import shutil
import subprocess
import sys
import tarfile
import tomllib
import unittest
import zipfile
from pathlib import Path
from tempfile import TemporaryDirectory

ROOT = Path(__file__).resolve().parents[2]


class PackagePrivacy(unittest.TestCase):
    def test_archives_without_repository_ignore_rules(self) -> None:
        for name in ("decepticon", "decepticon-core", "decepticon-sdk"):
            with self.subTest(name=name), TemporaryDirectory() as temp:
                root = Path(temp)
                config = root / "pyproject.toml"
                shutil.copyfile(ROOT / "packages" / name / config.name, config)
                (root / "README.md").write_text("Fixture")
                build = tomllib.loads(config.read_text())["tool"]["hatch"]["build"]
                packages = build["targets"]["wheel"]["packages"]
                for package in packages:
                    src = root / package
                    src.mkdir()
                    (src / "__init__.py").touch()
                    for folder in (
                        ".agents",
                        ".audit",
                        ".codex",
                        ".claude",
                        ".decepticon",
                        ".dogfood",
                        ".entire",
                        ".worktrees",
                    ):
                        (src / folder).mkdir()
                        (src / folder / "local.txt").touch()
                    for file in (".env", ".env.local", "private.key", "private.pem"):
                        (src / file).touch()
                if name == "decepticon":
                    benchmark = root / "decepticon/skills/benchmark"
                    benchmark.mkdir(parents=True)
                    (benchmark / "fixture.md").touch()
                subprocess.run([sys.executable, "-m", "hatchling", "build"], cwd=root, check=True)
                with zipfile.ZipFile(next(root.glob("dist/*.whl"))) as wheel:
                    members = wheel.namelist()
                    self.assertNotIn("decepticon/skills/benchmark/fixture.md", members)
                with tarfile.open(next(root.glob("dist/*.tar.gz"))) as source:
                    sources = [path.partition("/")[2] for path in source.getnames()]
                for files in (members, sources):
                    for package in packages:
                        self.assertIn(f"{package}/__init__.py", files)
                    self.assertFalse(
                        any(
                            path.endswith(
                                ("/local.txt", "/.env", "/.env.local", ".key", ".pem", "/CLAUDE.md")
                            )
                            for path in files
                        )
                    )


if __name__ == "__main__":
    unittest.main()
