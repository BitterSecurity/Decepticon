"""Parse a basedpyright JSON report and fail iff errors (or excess warnings) exist.

Usage:
    uv run basedpyright --outputjson > bp.json
    uv run python scripts/check_basedpyright_errors.py bp.json [max_warnings]

Errors always fail the gate. ``max_warnings`` is an optional ratchet: the
current warning count becomes a budget that must not grow, so a change cannot
add new type-check noise while the pre-existing backlog is cleaned up
gradually. Without the argument, warnings are reported but do not fail.

Exits 0 when within budget, 1 when errors exist or warnings exceed it.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path


def main(argv: list[str]) -> int:
    if len(argv) not in (2, 3):
        print(f"usage: {argv[0]} <bp.json> [max_warnings]", file=sys.stderr)
        return 2

    max_warnings: int | None = None
    if len(argv) == 3:
        try:
            max_warnings = int(argv[2])
        except ValueError:
            print(f"max_warnings must be an integer, got {argv[2]!r}", file=sys.stderr)
            return 2

    bp_path = Path(argv[1])
    if not bp_path.exists():
        print(f"basedpyright JSON not found: {bp_path}", file=sys.stderr)
        return 2

    data = json.loads(bp_path.read_text())
    summary = data["summary"]
    print(
        f"basedpyright: {summary['errorCount']} errors, "
        f"{summary['warningCount']} warnings, "
        f"{summary['informationCount']} info"
    )

    if max_warnings is not None and summary["warningCount"] > max_warnings:
        print(
            f"\nwarning budget exceeded: {summary['warningCount']} > {max_warnings} "
            "(reduce warnings or lower the budget in the same change)",
            file=sys.stderr,
        )
        return 1

    if not summary["errorCount"]:
        return 0

    print()
    print("=== error-level diagnostics ===")
    for diag in data.get("generalDiagnostics", []):
        if diag.get("severity") != "error":
            continue
        loc = diag.get("range", {}).get("start", {})
        line = loc.get("line", 0)
        if isinstance(line, int):
            line += 1
        print(f"  {diag.get('file', '?')}:{line}")
        print(f"    {diag.get('message', '')}")
        if diag.get("rule"):
            print(f"    rule: {diag['rule']}")
    return 1


if __name__ == "__main__":
    sys.exit(main(sys.argv))
