"""Keep these Python internals and their Rust ports on the same recorded calls.

``runtime/quantum-agent/fixtures/parity-units/internals_*.json`` holds the
arguments of each call and what Python gave. The Rust runtime replays the same
files. To re-record, run ``python -m tests.unit.middleware.test_rust_internals_parity
internals_<name>.json`` from ``packages/decepticon``.
"""

from __future__ import annotations

import json
import sys
import tempfile
from collections.abc import Callable
from datetime import datetime
from pathlib import Path
from types import SimpleNamespace
from typing import Any

import pytest
from langchain.agents.middleware.types import ToolCallRequest

from decepticon.middleware import policy_compiler
from decepticon.middleware.engagement import _trusted_tool_scope
from decepticon.middleware.hitl import (
    DEFAULT_HIGH_IMPACT_POLICY,
    ApprovalDecision,
    ApprovalPolicyRule,
    ApprovalRequest,
    HITLApprovalMiddleware,
)
from decepticon.middleware.time_window import next_allowed_at
from decepticon_core.types import roe
from decepticon_core.utils.roe_loader import load_machine_enforcement_file
from tests.rust_fixtures import read_fixture, write_fixture

_FIXTURES = Path(__file__).resolve().parents[5] / "runtime/quantum-agent/fixtures/parity-units"
_FILES = sorted(_FIXTURES.glob("internals_*.json"))


def _raised(error: Exception) -> dict[str, str]:
    return {"raises": type(error).__name__}


def _rules(document: Any) -> roe.MachineEnforcement:
    with tempfile.TemporaryDirectory() as root:
        path = Path(root) / "roe.json"
        text = document if isinstance(document, str) else json.dumps(document)
        path.write_text(text, encoding="utf-8")
        return load_machine_enforcement_file(path)


def _decision(decision: roe.Decision) -> list[Any]:
    return [
        decision.allow,
        decision.reason_code,
        decision.reason_detail,
        decision.risk,
        list(decision.matched_targets),
    ]


def _evaluate_time(document: Any, now: str) -> list[Any]:
    rules, at = _rules(document), datetime.fromisoformat(now)
    upcoming = next_allowed_at(at.astimezone(roe.timezone.utc), rules)
    return [_decision(roe.evaluate_time_window(at, rules)), upcoming and upcoming.isoformat()]


def _block_error(block: dict[str, Any]) -> str | None:
    try:
        roe.MachineEnforcement.from_dict(block)
    except ValueError as error:
        return str(error)
    return None


def _window_time(text: str) -> str | None:
    parsed = roe._parse_iso(text)
    return parsed and parsed.isoformat()


def _policy_refused(block: dict[str, Any]) -> bool:
    rules = _rules({"machine_enforcement": block})
    return bool(policy_compiler.compile_openshell_policy(rules).errors)


def _report_scope(tool: str, state: Any, config: Any) -> dict[str, Any]:
    request: Any = SimpleNamespace(state=state, runtime=SimpleNamespace(config=config))
    try:
        return {"scope": _trusted_tool_scope(request, tool)}
    except ValueError as error:
        return {**_raised(error), "message": str(error)}


class _Scripted:
    def __init__(self, answer: dict[str, Any] | None) -> None:
        self.answer = answer
        self.submitted: list[dict[str, Any]] = []

    def submit(self, request: ApprovalRequest) -> None:
        record = json.loads(request.to_jsonl())
        self.submitted.append({**record, "request_id": "<id>", "created_at": "<time>"})

    def wait_for_decision(self, request_id: str, timeout: float) -> ApprovalDecision | None:
        return self.answer and ApprovalDecision(request_id=request_id, **self.answer)


def _hitl(
    policy: list[dict[str, Any]] | None,
    call: dict[str, Any],
    state: dict[str, Any],
    answer: dict[str, Any] | None,
    engagement: str,
) -> dict[str, Any]:
    rules = DEFAULT_HIGH_IMPACT_POLICY
    if policy is not None:
        rules = [ApprovalPolicyRule(**rule) for rule in policy]
    transport = _Scripted(answer)
    gate = HITLApprovalMiddleware(rules, transport, engagement_name=engagement, agent_name="recon")
    request: Any = ToolCallRequest(
        tool_call={**call, "id": "call-1"},
        tool=SimpleNamespace(name=call["name"]),
        state=state,
        runtime=None,
    )
    reply = gate.wrap_tool_call(request, lambda request: request.tool_call["args"])
    result = {"denied": reply.content} if hasattr(reply, "content") else {"ran": reply}
    return {"result": result, "submitted": transport.submitted}


_UNITS: dict[str, Callable[..., Any]] = {
    "evaluate_target": lambda document, targets: [
        _decision(roe.evaluate_target(target, _rules(document))) for target in targets
    ],
    "evaluate_command": lambda document, command: _decision(
        roe.evaluate_command(command, _rules(document))
    ),
    "evaluate_time": _evaluate_time,
    "block_error": _block_error,
    "window_time": _window_time,
    "matches_domain_glob": roe.matches_domain_glob,
    "wildcard_base_domain": roe.wildcard_base_domain,
    "policy_refused": _policy_refused,
    "normalize_target": lambda target: roe._dedupe_targets([target]),
    "report_scope": _report_scope,
    "hitl": _hitl,
}


def _unit_ids() -> list[Any]:
    return [
        pytest.param(path, name, id=f"{path.stem}: {name}")
        for path in _FILES
        for name in read_fixture(path)["units"]
    ]


@pytest.mark.parametrize(("path", "name"), _unit_ids())
def test_python_still_gives_the_recorded_result(path: Path, name: str) -> None:
    calls = read_fixture(path)["units"][name]
    assert calls
    for call in calls:
        assert _UNITS[name](*call["args"]) == call["expected"], call["args"]


def _record(path: Path) -> None:
    recorded = read_fixture(path)
    for name, calls in recorded["units"].items():
        for call in calls:
            call["expected"] = _UNITS[name](*call["args"])
    write_fixture(path, recorded)


if __name__ == "__main__":
    for file_name in sys.argv[1:]:
        _record(_FIXTURES / file_name)
