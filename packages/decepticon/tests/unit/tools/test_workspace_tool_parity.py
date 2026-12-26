"""Keep the Python workspace tools and their Rust ports on the same recorded calls.

``workspace_tool_cases.json`` holds inputs and the results these Python tools
gave for them. The Rust runtime replays the same file. After an intended change,
re-record it with ``python -m tests.unit.tools.test_workspace_tool_parity`` run
from ``packages/decepticon`` and update the Rust port until its replay passes.
"""

from __future__ import annotations

import json
import os
import re
import tempfile
from pathlib import Path
from typing import Any

import pytest

from decepticon.tools.interaction.steering import STEERING_TOOLS
from decepticon.tools.orchestration.finish_gate import FINISH_GATE_TOOLS
from decepticon.tools.orchestration.parallel import PARALLEL_TOOLS
from decepticon.tools.orchestration.think import THINK_TOOLS

_FIXTURE = (
    Path(__file__).resolve().parents[5] / "runtime/quantum-agent/fixtures/workspace_tool_cases.json"
)
_PORTED: list[Any] = [
    *THINK_TOOLS,
    *PARALLEL_TOOLS,
    *FINISH_GATE_TOOLS,
    *STEERING_TOOLS,
]
_TOOLS = {tool.name: tool for tool in _PORTED}
_TIME_KEYS = {
    "completed_at",
    "completed_at_iso",
    "timestamp",
    "acknowledged_at",
}
_RECORDED: dict[str, Any] = json.loads(_FIXTURE.read_text(encoding="utf-8"))


def _mask(value: Any, workspace: str) -> Any:
    """Hide generated ids, times and the workspace path."""
    if isinstance(value, dict):
        masked = {
            key: "<time>" if key in _TIME_KEYS else _mask(child, workspace)
            for key, child in value.items()
        }
        if isinstance(masked.get("depends_on"), list):  # built from an unordered set
            masked["depends_on"].sort(key=json.dumps)
        return masked
    if isinstance(value, list):
        return [_mask(child, workspace) for child in value]
    if isinstance(value, str):
        if re.fullmatch(r"[0-9a-f]{12}", value):
            return "<id>"
        value = re.sub(r"\(id=[0-9a-f]{12}", "(id=<id>", value)
        return (
            value.replace(workspace, "<workspace>").replace("\\", "/")
            if (value.startswith(workspace))
            else value
        )
    return value


def _parsed(text: str) -> Any:
    try:
        return json.loads(text)
    except json.JSONDecodeError:
        return text


def _run(case: dict[str, Any], workspace: Path) -> dict[str, Any]:
    for name, text in case["files"].items():
        path = workspace / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")
    actual: dict[str, Any] = {}
    try:
        actual["output"] = _parsed(_TOOLS[case["tool"]].invoke(case["args"]))
    except (AttributeError, KeyError, TypeError) as error:
        actual["raises"] = type(error).__name__
    actual["files_after"] = {
        path.relative_to(workspace).as_posix(): (
            [_parsed(line) for line in path.read_text(encoding="utf-8").splitlines()]
            if path.suffix == ".jsonl"
            else _parsed(path.read_text(encoding="utf-8"))
        )
        for path in sorted(workspace.rglob("*"))
        if path.is_file()
    }
    return _mask(actual, str(workspace))


def _spec(name: str) -> dict[str, Any]:
    schema = _TOOLS[name].tool_call_schema.model_json_schema()
    return {
        "description": _TOOLS[name].description,
        "properties": {
            key: {part: prop[part] for part in ("type", "default") if part in prop}
            for key, prop in schema["properties"].items()
        },
        "required": schema.get("required"),
    }


def test_every_ported_tool_has_its_current_spec_and_a_case() -> None:
    assert _RECORDED["specs"] == {name: _spec(name) for name in _TOOLS}
    assert {case["tool"] for case in _RECORDED["cases"]} == set(_TOOLS)


@pytest.mark.parametrize(
    "case", _RECORDED["cases"], ids=lambda case: f"{case['tool']}: {case['name']}"
)
def test_python_tool_still_gives_the_recorded_result(
    case: dict[str, Any], tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("DECEPTICON_WORKSPACE_PATH", str(tmp_path))
    assert _run(case, tmp_path) == case["expected"]


def _record() -> None:
    for case in _RECORDED["cases"]:
        with tempfile.TemporaryDirectory() as workspace:
            os.environ["DECEPTICON_WORKSPACE_PATH"] = workspace
            case["expected"] = _run(case, Path(workspace))
    _RECORDED["specs"] = {name: _spec(name) for name in _TOOLS}
    _FIXTURE.write_text(
        json.dumps(_RECORDED, indent=1, ensure_ascii=False) + "\n", encoding="utf-8"
    )


if __name__ == "__main__":
    _record()
