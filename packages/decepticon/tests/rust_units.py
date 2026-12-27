"""Replays recorded calls of plain Python functions for the Rust parity tests.

A fixture's ``units`` map a name to calls, each with ``args`` and the recorded
``expected`` outcome. The Rust tests run the same calls through their port.
"""

from __future__ import annotations

import json
from collections.abc import Callable
from pathlib import Path
from typing import Any

import pytest

from tests.rust_fixtures import read_fixture, write_fixture

FIXTURES = Path(__file__).resolve().parents[3] / "runtime/quantum-agent/fixtures/parity-units"

#: Runs one call from its recorded ``args``.
Units = dict[str, Callable[[Any], Any]]


def outcome(unit: Callable[[Any], Any], args: Any) -> dict[str, Any]:
    """The JSON form of what a call returns or raises."""
    try:
        return json.loads(json.dumps({"returns": unit(args)}))
    except Exception as error:
        return {"raises": type(error).__name__, "message": str(error)}


def recorded_calls(path: Path) -> list[Any]:
    """One pytest parameter for each recorded call."""
    return [
        pytest.param(name, call, id=f"{name}-{index}")
        for name, calls in read_fixture(path)["units"].items()
        for index, call in enumerate(calls)
    ]


def record(path: Path, units: Units) -> None:
    """Runs every call of a fixture again and stores what Python gives now."""
    recorded = read_fixture(path)
    for name, calls in recorded["units"].items():
        for call in calls:
            call["expected"] = outcome(units[name], call["args"])
    write_fixture(path, recorded)
