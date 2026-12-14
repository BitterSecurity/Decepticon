"""Exercise the real dorny/paths-filter config in ci.yml.

Uses stdlib unittest like test_ci_aggregate.py. The glob matcher supports
only the pattern shapes ci.yml uses for the python/docker lanes: `**`
(whole-segment, zero or more path segments), `*` inside a segment, and
literals. It does NOT support `?`, character classes, brace expansion, or
negation; add support here only when ci.yml gains such a pattern.
"""

from __future__ import annotations

import fnmatch
import re
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
CI_YML = ROOT / ".github" / "workflows" / "ci.yml"


def parse_filters() -> dict[str, list[str]]:
    """Return {filter-name: [patterns]} across every paths-filter step."""
    filters: dict[str, list[str]] = {}
    lines = CI_YML.read_text().splitlines()
    i = 0
    while i < len(lines):
        if lines[i].strip() != "filters: |":
            i += 1
            continue
        indent = len(lines[i]) - len(lines[i].lstrip())
        i += 1
        current: str | None = None
        while i < len(lines):
            line = lines[i]
            if line.strip() == "":
                i += 1
                continue
            cur_indent = len(line) - len(line.lstrip())
            if cur_indent <= indent:
                break
            stripped = line.strip()
            if stripped.endswith(":") and not stripped.startswith("-"):
                current = stripped[:-1].strip("'\"")
                filters.setdefault(current, [])
            elif stripped.startswith("-") and current is not None:
                pattern = stripped[1:].strip().strip("'\"")
                if pattern and not pattern.startswith("#"):
                    filters[current].append(pattern)
            i += 1
    return filters


def matches(pattern: str, path: str) -> bool:
    pat = pattern.split("/")
    parts = path.split("/")

    def rec(pi: int, si: int) -> bool:
        if pi == len(pat):
            return si == len(parts)
        if pat[pi] == "**":
            return any(rec(pi + 1, k) for k in range(si, len(parts) + 1))
        if si >= len(parts):
            return False
        if not fnmatch.fnmatchcase(parts[si], pat[pi]):
            return False
        return rec(pi + 1, si + 1)

    return rec(0, 0)


def filter_matches(filters: dict[str, list[str]], name: str, path: str) -> bool:
    return any(matches(p, path) for p in filters.get(name, []))


class CiPathFilterTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.filters = parse_filters()
        if "python" not in cls.filters:
            raise RuntimeError("no 'python' filter found in ci.yml")

    def test_scripts_only_change_matches_python(self) -> None:
        self.assertTrue(
            filter_matches(self.filters, "python", "scripts/install.sh"),
            f"scripts/** lane missing; python={self.filters.get('python')}",
        )
        self.assertTrue(filter_matches(self.filters, "python", "scripts/nested/x.py"))

    def test_config_change_matches_python(self) -> None:
        self.assertTrue(
            filter_matches(self.filters, "python", "config/litellm.yaml"),
            f"config/** lane missing; python={self.filters.get('python')}",
        )

    def test_each_dockerfile_matches_named_docker_filter(self) -> None:
        dockerfiles = sorted(ROOT.glob("containers/*.Dockerfile"))
        self.assertTrue(dockerfiles)
        for df in dockerfiles:
            name = df.name.removesuffix(".Dockerfile")
            rel = f"containers/{df.name}"
            with self.subTest(image=name):
                self.assertIn(
                    name,
                    self.filters,
                    f"no docker filter named {name!r} for {rel}",
                )
                self.assertTrue(
                    filter_matches(self.filters, name, rel),
                    f"{rel} does not match filter {name!r}: {self.filters.get(name)}",
                )

    def test_docs_match_no_python_or_docker_filter(self) -> None:
        for name in self.filters:
            with self.subTest(filter=name):
                self.assertFalse(
                    filter_matches(self.filters, name, "docs/foo.md"),
                    f"docs/foo.md unexpectedly matches filter {name!r}",
                )


if __name__ == "__main__":
    suite = unittest.defaultTestLoader.loadTestsFromTestCase(CiPathFilterTests)
    outcome = unittest.TextTestRunner(verbosity=2).run(suite)
    sys.exit(2 if outcome.errors else 0 if outcome.wasSuccessful() else 1)
