"""Keep the Python tools and their Rust ports on the same recorded calls.

Each ``runtime/quantum-agent/fixtures/parity/*.json`` file names the Python tool
lists it covers (``python``) and holds inputs with the results those tools gave.
The Rust runtime replays the same files. To add or re-record results, run
``python -m tests.unit.tools.test_rust_tool_parity <name>.json`` from
``packages/decepticon`` and update the Rust port until its replay passes.
"""

from __future__ import annotations

import importlib
import json
import os
import re
import sys
import tempfile
from pathlib import Path
from typing import Any

import pytest

_FIXTURES = Path(__file__).resolve().parents[5] / "runtime/quantum-agent/fixtures/parity"
_FILES = sorted(_FIXTURES.glob("*.json"))
_TIME_KEYS = {
    "acknowledged_at",
    "added_at",
    "completed_at",
    "completed_at_iso",
    "created_at",
    "timestamp",
    "updated_at",
}


def _load(path: Path) -> dict[str, Any]:
    return json.loads(path.read_text(encoding="utf-8"))


def _tools(recorded: dict[str, Any]) -> dict[str, Any]:
    """Tools named by ``module:LIST`` entries, limited to those with a case."""
    wanted = {case["tool"] for case in recorded["cases"]}
    found: dict[str, Any] = {}
    for source in recorded["python"]:
        module, attribute = source.split(":")
        value = getattr(importlib.import_module(module), attribute)
        for tool in value if isinstance(value, (list, tuple)) else [value]:
            if tool.name in wanted:
                found[tool.name] = tool
    return found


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
        if value.startswith(workspace):
            value = value.replace("\\", "/")
        return value.replace(workspace, "<workspace>")
    return value


def _parsed(text: str) -> Any:
    try:
        return json.loads(text)
    except json.JSONDecodeError:
        return text


def _run(tool: Any, case: dict[str, Any], workspace: Path) -> dict[str, Any]:
    for name, text in case["files"].items():
        path = workspace / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")
    actual: dict[str, Any] = {}
    try:
        actual["output"] = _parsed(tool.invoke(case["args"]))
    except Exception as error:  # the recorded result is the error type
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


def _spec(tool: Any) -> dict[str, Any]:
    schema = tool.tool_call_schema.model_json_schema()
    kept = ("type", "default", "anyOf", "items", "enum", "additionalProperties")
    return {
        "description": tool.description,
        "properties": {
            key: {part: prop[part] for part in kept if part in prop}
            for key, prop in schema["properties"].items()
        },
        "required": schema.get("required"),
    }


@pytest.mark.parametrize("path", _FILES, ids=lambda path: path.stem)
def test_recorded_specs_are_current(path: Path) -> None:
    recorded = _load(path)
    tools = _tools(recorded)
    assert {case["tool"] for case in recorded["cases"]} == set(tools)
    assert recorded["specs"] == {name: _spec(tool) for name, tool in tools.items()}


@pytest.mark.parametrize(
    ("path", "index"),
    [
        pytest.param(path, index, id=f"{path.stem}: {case['tool']}: {case['name']}")
        for path in _FILES
        for index, case in enumerate(_load(path)["cases"])
    ],
)
def test_python_tool_still_gives_the_recorded_result(
    path: Path, index: int, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    recorded = _load(path)
    case = recorded["cases"][index]
    monkeypatch.setenv("DECEPTICON_WORKSPACE_PATH", str(tmp_path))
    assert _run(_tools(recorded)[case["tool"]], case, tmp_path) == case["expected"]


def _record(path: Path) -> None:
    recorded = _load(path)
    tools = _tools(recorded)
    for case in recorded["cases"]:
        with tempfile.TemporaryDirectory() as workspace:
            os.environ["DECEPTICON_WORKSPACE_PATH"] = workspace
            case["expected"] = _run(tools[case["tool"]], case, Path(workspace))
    recorded["specs"] = {name: _spec(tool) for name, tool in tools.items()}
    path.write_text(json.dumps(recorded, indent=1, ensure_ascii=False) + "\n", encoding="utf-8")


if __name__ == "__main__":
    for file_name in sys.argv[1:]:
        _record(_FIXTURES / file_name)
