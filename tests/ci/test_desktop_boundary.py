"""Desktop source and packaging belong in the separate private workspace."""

import json
import re
import subprocess
import unittest
from pathlib import Path
from urllib.parse import unquote

ROOT = Path(__file__).resolve().parents[2]


# Also check aliases and resolved sources: a dependency can have an unrelated
# local name and never create the old workspace entry in the lockfile.
MANIFESTS = (
    "package.json",
    "package-lock.json",
    "Cargo.toml",
    "Cargo.lock",
    "pyproject.toml",
    "uv.lock",
    "go.mod",
    "go.sum",
    ".gitmodules",
)
DESKTOP_REFERENCE = re.compile(
    r"(?<![\w.-])(?:@decepticon|clients|bittersecurity)/desktop"
    r"(?:\.git)?(?![\w.-])",
    re.IGNORECASE,
)


def references_desktop(text: str) -> bool:
    return bool(DESKTOP_REFERENCE.search(unquote(text).replace("\\", "/")))


class DesktopBoundary(unittest.TestCase):
    def test_dependency_sources(self) -> None:
        tracked = subprocess.check_output(["git", "ls-files", "-z", "--cached"], cwd=ROOT).decode(
            "utf-8", errors="surrogateescape"
        )
        for name in tracked.split("\0"):
            path = ROOT / name
            if path.name not in MANIFESTS:
                continue
            with self.subTest(path=name):
                self.assertFalse(path.is_symlink(), "Review linked dependency manifest")
                self.assertFalse(
                    references_desktop(path.read_text(encoding="utf-8")),
                    "Public dependency references the separate desktop workspace",
                )

    def test_dependency_identifiers(self) -> None:
        for source in (
            "npm:@decepticon/desktop@1",
            "file:../../clients/desktop",
            "git+ssh://git@example.org/Clients/Desktop.git#revision",
            "clients%2Fdesktop/src-tauri",
            r"..\clients\desktop",
        ):
            self.assertTrue(references_desktop(source))
        for source in ("@decepticon/desktop-tools", "other/desktop", "clients/tui"):
            self.assertFalse(references_desktop(source))

    def test_public_workspace(self) -> None:
        for path in (
            "clients/desktop",
            "scripts/desktop",
            ".github/workflows/desktop-windows-package.yml",
        ):
            self.assertFalse((ROOT / path).exists() or (ROOT / path).is_symlink(), path)
        packages = json.loads((ROOT / "package-lock.json").read_text())["packages"]
        self.assertNotIn("clients/desktop", packages)
        self.assertNotIn("node_modules/@decepticon/desktop", packages)


if __name__ == "__main__":
    unittest.main()
