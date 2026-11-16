"""Guard against broken relative links in maintained documentation.

Dated verification records, archive material and release notes describe their
own revision and are allowed to point at files that no longer exist; the
maintained guides are not.
"""

from __future__ import annotations

import re
from pathlib import Path

import pytest

_REPO_ROOT = Path(__file__).resolve().parents[4]
_HISTORICAL_PARTS = {"verification", "archive", "releases"}
_LINK = re.compile(r"\[[^\]]*\]\(([^)]+)\)")
_FENCE = re.compile(r"```.*?```", re.DOTALL)


def _markdown_files() -> list[Path]:
    files = list(_REPO_ROOT.glob("*.md"))
    files.extend(
        path
        for path in (_REPO_ROOT / "docs").rglob("*.md")
        if not _HISTORICAL_PARTS & set(path.relative_to(_REPO_ROOT).parts)
    )
    return files


@pytest.mark.parametrize("path", _markdown_files(), ids=lambda p: str(p.relative_to(_REPO_ROOT)))
def test_relative_link_target_exists(path: Path) -> None:
    text = _FENCE.sub("", path.read_text(encoding="utf-8", errors="ignore"))
    missing: list[str] = []
    for match in _LINK.finditer(text):
        link = match.group(1).strip().split("#", 1)[0]
        if not link or "://" in link or link.startswith(("mailto:", "/")):
            continue
        if not (path.parent / link).exists():
            missing.append(link)
    assert not missing, f"{path.relative_to(_REPO_ROOT)}: broken relative links {missing}"
