#!/usr/bin/env python3
"""Generate missing Unreleased entries from merged GitHub PR metadata.

Run in a dedicated task worktree from latest main, then submit the resulting
CHAGELOG.md in an ordinary PR. Feature PRs never touch the file.
"""

from __future__ import annotations

import argparse
import json
import re
import subprocess
from datetime import datetime
from pathlib import Path
from typing import Any

BASELINE = "2026-12-15T07:45:51Z"  # #1357, when automatic tracking was introduced
HEADING = "## [Unreleased]"
MARKER = re.compile(r"\[PR #(\d+)\]\(")


def merged_prs(repo: str) -> list[dict[str, Any]]:
    command = [
        "gh",
        "pr",
        "list",
        "--repo",
        repo,
        "--state",
        "merged",
        "--limit",
        "1000",
        "--json",
        "number,title,mergedAt,url,labels",
    ]
    rows = json.loads(subprocess.check_output(command, text=True))
    if len(rows) >= 1000:
        raise ValueError("merged PR query reached the 1000-row limit; paginate before syncing")
    return rows


def generate(text: str, rows: list[dict[str, Any]]) -> tuple[str, list[int]]:
    if text.count(HEADING) != 1 or len(re.findall(r"^## \[Unreleased\]$", text, re.M)) != 1:
        raise ValueError("expected exactly one standalone Unreleased heading")
    known = {int(number) for number in MARKER.findall(text)}
    eligible = []
    for row in rows:
        merged = row.get("mergedAt")
        if not merged or datetime.fromisoformat(
            merged.replace("Z", "+00:00")
        ) <= datetime.fromisoformat(BASELINE.replace("Z", "+00:00")):
            continue
        number = int(row["number"])
        labels = {
            label["name"] if isinstance(label, dict) else label for label in row.get("labels", [])
        }
        if number in known or "skip-changelog" in labels:
            continue
        if row["url"] != f"https://github.com/BitterSecurity/Decepticon/pull/{number}":
            raise ValueError(f"unexpected PR URL for #{number}")
        title = " ".join(row["title"].split())
        if not title:
            raise ValueError(f"empty PR title for #{number}")
        title = re.sub(r"([\\`*_{}\[\]()<>])", r"\\\1", title)
        eligible.append((merged, number, f"- {title} ([PR #{number}]({row['url']}))."))
        known.add(number)
    eligible.sort(key=lambda item: (item[0], item[1]), reverse=True)
    if not eligible:
        return text, []
    heading_end = text.index(HEADING) + len(HEADING)
    if text[heading_end : heading_end + 1] != "\n":
        raise ValueError("Unreleased heading must end with a newline")
    insertion = "\n".join(item[2] for item in eligible) + "\n"
    return text[: heading_end + 1] + "\n" + insertion + text[heading_end + 1 :].lstrip("\n"), [
        item[1] for item in eligible
    ]


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", default="BitterSecurity/Decepticon")
    parser.add_argument("--input", type=Path, help="local JSON fixture instead of GitHub")
    parser.add_argument("--check", action="store_true", help="report pending PRs without writing")
    args = parser.parse_args()
    path = Path(__file__).resolve().parents[2] / "CHAGELOG.md"
    rows = json.loads(args.input.read_text()) if args.input else merged_prs(args.repo)
    original = path.read_text()
    output, numbers = generate(original, rows)
    if not args.check and output != original:
        path.write_text(output)
    print(f"pending changelog entries: {numbers}")


if __name__ == "__main__":
    main()
