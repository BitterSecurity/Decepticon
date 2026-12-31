"""Desktop source and packaging belong in the separate private workspace."""
import json
from pathlib import Path
import unittest

ROOT = Path(__file__).resolve().parents[2]


class DesktopBoundary(unittest.TestCase):
    def test_public_workspace(self) -> None:
        for path in ("clients/desktop", "scripts/desktop", ".github/workflows/desktop-windows-package.yml"):
            self.assertFalse((ROOT / path).exists(), path)
        packages = json.loads((ROOT / "package-lock.json").read_text())["packages"]
        self.assertNotIn("clients/desktop", packages)
        self.assertNotIn("node_modules/@decepticon/desktop", packages)


if __name__ == "__main__":
    unittest.main()
