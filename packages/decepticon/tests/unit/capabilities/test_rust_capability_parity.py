"""Keep the Python capability gates and their Rust port on the same recorded calls.

``capabilities.json`` holds evidence and scorecard calls, ``python_patterns.json``
searches with caller-supplied patterns. The Rust runtime replays both. To
re-record, run ``python -m tests.unit.capabilities.test_rust_capability_parity``
from ``packages/decepticon``.
"""

from __future__ import annotations

import re
import tempfile
import warnings
from dataclasses import asdict
from pathlib import Path
from typing import Any

import pytest
from tests.rust_units import FIXTURES, Units, outcome, record, recorded_calls

from decepticon.capabilities import evidence, scorecards

_CAPABILITIES = FIXTURES / "capabilities.json"
_PATTERNS = FIXTURES / "python_patterns.json"


def _described(found: evidence.EvidenceValidation) -> dict[str, Any]:
    return {
        "validated": found.validated,
        "success": found.success_matches,
        "negative": found.negative_matches,
        "noise": found.noise_matches,
        "errors": found.errors,
        "reason": found.reason,
    }


def _write(root: Path, files: dict[str, Any]) -> None:
    for name, content in files.items():
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(content.encode() if isinstance(content, str) else bytes(content))


def _evidence(args: dict[str, Any]) -> dict[str, Any]:
    return _described(
        evidence.validate_evidence(
            args["positive"],
            args["baseline"],
            success_patterns=args["success"],
            negative_patterns=args["negative"],
        )
    )


def _evidence_files(args: dict[str, Any]) -> dict[str, Any]:
    with tempfile.TemporaryDirectory() as root:
        workspace = Path(root) / "workspace"
        workspace.mkdir()
        _write(Path(root), args["files"])
        for link, target in args.get("links", {}).items():
            (workspace / link).symlink_to(target)
        return _described(
            evidence.validate_evidence_files(
                workspace,
                success_path=args["positive"],
                negative_path=args["baseline"],
                success_patterns=args["success"],
                negative_patterns=args["negative"],
            )
        )


def _scorecards(args: Any) -> list[dict[str, Any]]:
    with tempfile.TemporaryDirectory() as root:
        _write(Path(root), {"records.jsonl": args})
        try:
            records = scorecards.load_evaluation_records(Path(root) / "records.jsonl")
            return [asdict(card) for card in scorecards.build_scorecards(records)]
        except ValueError as error:
            if type(error) is not ValueError:
                raise
            raise ValueError(str(error).replace(root, "<root>")) from error


def _search(args: list[str]) -> Any:
    """Where a pattern is found, or why Python does not compile it."""
    with warnings.catch_warnings():
        warnings.simplefilter("ignore", FutureWarning)
        try:
            compiled = re.compile(args[0], re.IGNORECASE | re.DOTALL)
        except re.error as error:
            return str(error)
    found = compiled.search(args[1])
    return found and found.span()


_UNITS: Units = {
    "evidence": _evidence,
    "evidence_files": _evidence_files,
    "scorecards": _scorecards,
    "search": _search,
}


@pytest.mark.parametrize(
    ("name", "call"), [*recorded_calls(_CAPABILITIES), *recorded_calls(_PATTERNS)]
)
def test_python_still_gives_the_recorded_result(name: str, call: dict[str, Any]) -> None:
    assert outcome(_UNITS[name], call["args"]) == call["expected"]


if __name__ == "__main__":
    for path in (_CAPABILITIES, _PATTERNS):
        record(path, _UNITS)
