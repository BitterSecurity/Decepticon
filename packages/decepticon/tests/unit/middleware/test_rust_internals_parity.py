"""Keep these Python internals and their Rust ports on the same recorded calls.

``runtime/quantum-agent/fixtures/parity-units/internals_*.json`` holds the
arguments of each call and what Python gave. The Rust runtime replays the same
files. To re-record, run ``python -m tests.unit.middleware.test_rust_internals_parity
internals_<name>.json`` from ``packages/decepticon``.
"""

from __future__ import annotations

import json
import logging
import math
import sys
import tempfile
import time
from collections.abc import Callable
from datetime import datetime
from pathlib import Path
from types import SimpleNamespace
from typing import Any

import pytest
from langchain.agents.middleware.types import ToolCallRequest

from decepticon.middleware import policy_compiler
from decepticon.middleware.budget_pause import BudgetPauseManager, BudgetPolicy
from decepticon.middleware.context_engineering import (
    ModelCapabilities,
    build_cache_optimized_prompt,
    coerce_json_string,
    coerce_nullish,
    handle_hallucinated_tool,
)
from decepticon.middleware.engagement import _trusted_tool_scope
from decepticon.middleware.hitl import (
    DEFAULT_HIGH_IMPACT_POLICY,
    ApprovalDecision,
    ApprovalPolicyRule,
    ApprovalRequest,
    HITLApprovalMiddleware,
)
from decepticon.middleware.operator_steering import OperatorSteeringMiddleware
from decepticon.middleware.output_bounds import BoundedOutputMiddleware
from decepticon.middleware.parallel_dispatch import ParallelDispatchMiddleware
from decepticon.middleware.scan_resume import ScanResumeManager
from decepticon.middleware.time_window import next_allowed_at
from decepticon.runtime import event_log
from decepticon_core.types import roe
from decepticon_core.utils import logging as decepticon_logging
from decepticon_core.utils.roe_loader import load_machine_enforcement_file
from tests.rust_fixtures import read_fixture, write_fixture
from tests.unit.tools.test_rust_engagement_parity import _files_after, _mask

_FIXTURES = Path(__file__).resolve().parents[5] / "runtime/quantum-agent/fixtures/parity-units"
_FILES = sorted(_FIXTURES.glob("internals_*.json"))


def _finite(value: Any) -> Any:
    """JSON has no infinity."""
    if isinstance(value, dict):
        return {key: _finite(item) for key, item in value.items()}
    if isinstance(value, float) and math.isinf(value):
        return "inf"
    return value


def _raised(error: Exception) -> dict[str, str]:
    return {"raises": type(error).__name__}


def _write(root: Path, files: dict[str, str | None]) -> None:
    for name, text in files.items():
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.mkdir() if text is None else path.write_text(text, encoding="utf-8")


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


def _bound_output(segments: list[Any], limits: list[int] | None, tool: str) -> dict[str, Any]:
    text = "".join(part * count for part, count in segments)
    with tempfile.TemporaryDirectory() as root, pytest.MonkeyPatch.context() as patch:
        patch.setenv("DECEPTICON_WORKSPACE_PATH", root)
        output = BoundedOutputMiddleware(*limits or ()).bound(text, tool)
        files = _files_after(Path(root))
        assert all(saved == text for saved in files.values())
        return {"output": output.replace(root, "<workspace>"), "saved": list(files)}


def _operator_steering(files: dict[str, str | None]) -> dict[str, Any]:
    with tempfile.TemporaryDirectory() as root, pytest.MonkeyPatch.context() as patch:
        patch.setenv("DECEPTICON_WORKSPACE_PATH", root)
        _write(Path(root), files)
        injected: Any
        try:
            update = OperatorSteeringMiddleware().before_model({}, None)
            injected = update and update["messages"][0].content
        except Exception as error:
            injected = _raised(error)
        return _mask({"injected": injected, "files": _files_after(Path(root))}, "<none>")


def _parallel_dispatch(state: dict[str, Any], max_parallel: int) -> dict[str, Any]:
    state = json.loads(json.dumps(state))
    call = ParallelDispatchMiddleware(max_parallel)(state, {})
    try:
        call.send(None)
    except StopIteration as done:
        return done.value
    except Exception as error:
        return _raised(error)
    raise AssertionError("the middleware never waits")


def _capabilities(name: str) -> list[Any]:
    model = ModelCapabilities(name)
    tools = [
        SimpleNamespace(name="bash"),
        SimpleNamespace(name="view_image", requires_vision=True),
    ]
    return [
        model.supports_images,
        model.supports_strict_schemas,
        model.supports_prompt_cache,
        model.max_tool_calls_per_turn,
        [tool.name for tool in model.filter_tools(tools)],
    ]


def _budget_pause(limit: float, policy: str, steps: list[list[Any]]) -> list[Any]:
    budget = BudgetPauseManager(limit, BudgetPolicy(policy))
    calls: dict[str, Callable[..., Any]] = {
        "spend": budget.record_spend,
        "check": budget.check_can_proceed,
        "extend": budget.extend_budget,
        "pause": budget.pause,
        "resume": budget.resume,
        "status": budget.status,
    }
    return [_finite(calls[name](*args)) for name, *args in steps]


def _save_checkpoint(state: dict[str, Any]) -> dict[str, Any]:
    with tempfile.TemporaryDirectory() as root, pytest.MonkeyPatch.context() as patch:
        patch.setenv("DECEPTICON_WORKSPACE_PATH", root)
        scan = ScanResumeManager()
        path = scan.save_checkpoint(state)
        files = _files_after(Path(root))
        loaded = {**(scan.load_checkpoint() or {}), "timestamp": None}
        return _mask({"path": str(path), "files": files, "loaded": loaded}, root)


def _load_checkpoint(files: dict[str, str | None]) -> Any:
    with tempfile.TemporaryDirectory() as root, pytest.MonkeyPatch.context() as patch:
        patch.setenv("DECEPTICON_WORKSPACE_PATH", root)
        _write(Path(root), files)
        return ScanResumeManager().load_checkpoint()


def _list_resumable_runs(files: dict[str, str | None], runs: str) -> Any:
    with tempfile.TemporaryDirectory() as root:
        _write(Path(root), files)
        try:
            return _mask(ScanResumeManager().list_resumable_runs(f"{root}/{runs}"), root)
        except Exception as error:
            return _raised(error)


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


def _event_line(line: str) -> list[Any] | None:
    event = event_log.EngagementEvent.from_json_line(line)
    return event and [event.ts, event.type, event.agent, event.payload, event.to_json_line()]


def _read_events(lines: list[str]) -> list[str]:
    with tempfile.TemporaryDirectory() as root:
        path = Path(root) / "events.jsonl"
        raw = [b"\xff\xfe\n" if line == "<not utf-8>" else line.encode() for line in lines]
        path.write_bytes(b"".join(raw))
        return [event.type for event in event_log.read_events(path)]


def _lock_timeout(raw: str | None) -> Any:
    name = "DECEPTICON_EVENT_LOG_LOCK_TIMEOUT_S"
    with pytest.MonkeyPatch.context() as patch:
        patch.delenv(name, raising=False) if raw is None else patch.setenv(name, raw)
        return _finite(event_log._env_float(name, 10.0))


def _retry_lock(failures: int, timeout: float) -> list[Any]:
    calls, now, sleeps = 0, 0.0, []

    def acquire() -> None:
        nonlocal calls
        calls += 1
        if calls <= failures:
            raise OSError("locked")

    def sleep(seconds: float) -> None:
        nonlocal now
        now += seconds
        sleeps.append(seconds)

    error = None
    try:
        event_log._retry_lock(acquire, timeout=timeout, sleep=sleep, clock=lambda: now)
    except TimeoutError as timed_out:
        error = str(timed_out)
    return [calls, sleeps, error]


def _log_line(
    level: str | None, fmt: str | None, record_level: str, message: str, extra: dict[str, Any]
) -> str | None:
    root = logging.getLogger("decepticon")
    before = (list(root.handlers), root.level, root.propagate, decepticon_logging._CONFIGURED)
    with pytest.MonkeyPatch.context() as patch:
        for name, value in (("LEVEL", level), ("FORMAT", fmt)):
            patch.delenv(f"DECEPTICON_LOG_{name}", raising=False)
            if value is not None:
                patch.setenv(f"DECEPTICON_LOG_{name}", value)
        try:
            decepticon_logging.configure_logging()
            number = logging.getLevelNamesMapping()[record_level]
            logger = decepticon_logging.get_logger("test")
            if not logger.isEnabledFor(number):
                return None
            record = logger.makeRecord(
                logger.name, number, "file.py", 1, message, (), None, extra=extra
            )
            # 2026-01-02T03:04:05.006Z
            record.created, record.msecs = 1767323045.006, 6.0
            formatter = root.handlers[0].formatter
            assert formatter is not None
            formatter.converter = time.gmtime
            return formatter.format(record)
        finally:
            root.handlers[:], root.level, root.propagate, decepticon_logging._CONFIGURED = before
            root.setLevel(before[1])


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
    "bound_output": _bound_output,
    "operator_steering": _operator_steering,
    "parallel_dispatch": _parallel_dispatch,
    "coerce_nullish": coerce_nullish,
    "coerce_json_string": coerce_json_string,
    "hallucinated_tool": handle_hallucinated_tool,
    "model_capabilities": _capabilities,
    "cache_prompt": build_cache_optimized_prompt,
    "budget_pause": _budget_pause,
    "save_checkpoint": _save_checkpoint,
    "load_checkpoint": _load_checkpoint,
    "list_resumable_runs": _list_resumable_runs,
    "report_scope": _report_scope,
    "hitl": _hitl,
    "event_line": _event_line,
    "read_events": _read_events,
    "lock_timeout": _lock_timeout,
    "retry_lock": _retry_lock,
    "log_line": _log_line,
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
