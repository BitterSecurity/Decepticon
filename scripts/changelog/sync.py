#!/usr/bin/env python3
"""Generate missing Unreleased entries from merged GitHub PR metadata.

Run in a dedicated task worktree from latest main, then submit the resulting
CHANGELOG.md in an ordinary PR. Entries come from merged PR metadata.
Do not hand-edit them.
"""

from __future__ import annotations

import argparse
import json
import re
import subprocess
from datetime import datetime
from pathlib import Path
from typing import Any, NamedTuple

BASELINE = "2026-12-15T07:45:51Z"  # #1357, when automatic tracking was introduced
HEADING = "## [Unreleased]"
MARKER = re.compile(r"\[PR #(\d+)\]\(")
PROPOSED = re.compile(r"^- Proposed .*?\[PR #(\d+)\]\(")
MECHANICAL_SYNC = re.compile(r"^docs\(changelog\): sync(?:\s|$)", re.I)
LEGACY_SYNC_MAX_PR = 2091  # Earlier sync PRs were deliberately omitted from history.
AUTOMATION_BRANCH = "automation/changelog"
PAGE_SIZE = 100


class Changes(NamedTuple):
    text: str
    added: list[int]
    corrected: list[int]


def merged_prs(repo: str) -> list[dict[str, Any]]:
    if not re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", repo):
        raise ValueError("expected owner/repository")
    rows = []
    seen_numbers = set()
    page = 1
    while True:
        endpoint = (
            f"repos/{repo}/pulls?state=all&sort=created&direction=asc"
            f"&per_page={PAGE_SIZE}&page={page}"
        )
        result = json.loads(subprocess.check_output(["gh", "api", endpoint], text=True))
        if not isinstance(result, list) or len(result) > PAGE_SIZE:
            raise ValueError(f"invalid PR page {page}")
        for item in result:
            if not isinstance(item, dict) or not all(
                field in item for field in ("number", "title", "merged_at", "html_url", "labels")
            ):
                raise ValueError(f"invalid PR row on page {page}")
            number = item["number"]
            if not isinstance(number, int) or number in seen_numbers:
                raise ValueError(f"duplicate or invalid PR number on page {page}")
            seen_numbers.add(number)
            if item["merged_at"]:
                rows.append(
                    {
                        "number": item["number"],
                        "title": item["title"],
                        "mergedAt": item["merged_at"],
                        "url": item["html_url"],
                        "labels": item["labels"],
                        "headRefName": item.get("head", {}).get("ref", ""),
                    }
                )
        if len(result) < PAGE_SIZE:
            break
        page += 1
    return rows


def has_skip_label(row: dict[str, Any]) -> bool:
    labels = {
        label["name"] if isinstance(label, dict) else label for label in row.get("labels", [])
    }
    return "skip-changelog" in labels


def skips_generated_entry(row: dict[str, Any]) -> bool:
    title = " ".join(row.get("title", "").split())
    return (
        has_skip_label(row)
        or (
            row.get("headRefName") == AUTOMATION_BRANCH and MECHANICAL_SYNC.match(title) is not None
        )
        or (int(row["number"]) <= LEGACY_SYNC_MAX_PR and MECHANICAL_SYNC.match(title) is not None)
    )


def generate(text: str, rows: list[dict[str, Any]]) -> Changes:
    if text.count(HEADING) != 1 or len(re.findall(r"^## \[Unreleased\]$", text, re.M)) != 1:
        raise ValueError("expected exactly one standalone Unreleased heading")
    known = {int(number) for number in MARKER.findall(text)}
    heading_end = text.index(HEADING) + len(HEADING)
    if text[heading_end : heading_end + 1] != "\n":
        raise ValueError("Unreleased heading must end with a newline")
    next_section = re.search(r"^## ", text[heading_end + 1 :], re.M)
    section_end = heading_end + 1 + next_section.start() if next_section else len(text)
    merged_numbers = {
        int(row["number"]) for row in rows if row.get("mergedAt") and not has_skip_label(row)
    }
    corrected = []
    lines = text[heading_end + 1 : section_end].splitlines(keepends=True)
    for index, line in enumerate(lines):
        match = PROPOSED.match(line)
        if match and (number := int(match.group(1))) in merged_numbers:
            lines[index] = line.replace("- Proposed ", "- Merged ", 1)
            corrected.append(number)
    text = text[: heading_end + 1] + "".join(lines) + text[section_end:]
    eligible = []
    for row in rows:
        merged = row.get("mergedAt")
        if not merged or datetime.fromisoformat(
            merged.replace("Z", "+00:00")
        ) <= datetime.fromisoformat(BASELINE.replace("Z", "+00:00")):
            continue
        number = int(row["number"])
        if number in known or skips_generated_entry(row):
            continue
        if row["url"] != f"https://github.com/BitterSecurity/Decepticon/pull/{number}":
            raise ValueError(f"unexpected PR URL for #{number}")
        title = " ".join(row["title"].split())
        if not title:
            raise ValueError(f"empty PR title for #{number}")
        is_sync = MECHANICAL_SYNC.match(title) is not None
        title = re.sub(r"([\\`*_{}\[\]()<>])", r"\\\1", title)
        summary = f"Changelog sync review: {title}" if is_sync else title
        eligible.append((merged, number, f"- {summary} ([PR #{number}]({row['url']}))."))
        known.add(number)
    eligible.sort(key=lambda item: (item[0], item[1]), reverse=True)
    if not eligible:
        return Changes(text, [], corrected)
    insertion = "\n".join(item[2] for item in eligible) + "\n"
    return Changes(
        text[: heading_end + 1] + "\n" + insertion + text[heading_end + 1 :].lstrip("\n"),
        [item[1] for item in eligible],
        corrected,
    )


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", default="BitterSecurity/Decepticon")
    parser.add_argument("--input", type=Path, help="local JSON fixture instead of GitHub")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--check", action="store_true", help="report pending PRs without writing")
    mode.add_argument(
        "--require-current",
        action="store_true",
        help="fail without writing if a release needs a sync",
    )
    args = parser.parse_args()
    path = Path(__file__).resolve().parents[2] / "CHANGELOG.md"
    rows = json.loads(args.input.read_text()) if args.input else merged_prs(args.repo)
    original = path.read_text()
    changes = generate(original, rows)
    if not (args.check or args.require_current) and changes.text != original:
        path.write_text(changes.text)
    print(f"pending changelog entries: {changes.added}")
    print(f"pending merged-status corrections: {changes.corrected}")
    if args.require_current and changes.text != original:
        raise SystemExit("Merge the pending changelog batch before qualifying a release.")


if __name__ == "__main__":
    main()
