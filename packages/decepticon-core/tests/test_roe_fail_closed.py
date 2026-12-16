"""Fail-closed invariant: absent RoE state is never configured state.

Regression tests for issue #1446. The zero value, empty/malformed blocks,
and empty allowlists must refuse in every evaluator; only an explicit
in-scope match allows target egress.
"""

from __future__ import annotations

from datetime import datetime, timezone
from pathlib import Path

import pytest

from decepticon_core.types.roe import (
    MachineEnforcement,
    ScopeRule,
    evaluate_command,
    evaluate_target,
    evaluate_time_window,
)
from decepticon_core.utils.roe_loader import (
    load_machine_enforcement,
    load_machine_enforcement_file,
)

NOW = datetime(2026, 12, 16, tzinfo=timezone.utc)


@pytest.mark.parametrize(
    "rules",
    [
        MachineEnforcement(),
        MachineEnforcement(configured=False),
        MachineEnforcement.from_dict(None),
        MachineEnforcement.from_dict({}),
        MachineEnforcement.from_dict({"in_scope": []}),
        MachineEnforcement.from_dict({"mode": "log", "scope": []}),
        MachineEnforcement.from_dict({"in_scope": "example.com"}),
        MachineEnforcement.from_dict({"in_scope": ["", "  "]}),
        MachineEnforcement.from_document(None),
        MachineEnforcement.from_document({}),
        MachineEnforcement.from_document({"machine_enforcement": None}),
        MachineEnforcement.from_document({"machine_enforcement": "enforce"}),
        MachineEnforcement.from_document({"machine_enforcement": {"in_scope": []}}),
    ],
)
def test_absent_or_empty_roe_refuses_any_target(rules: MachineEnforcement) -> None:
    decision = evaluate_target("8.8.8.8", rules)
    assert not decision.allow
    assert decision.reason_code == "ROE_CONFIG_MISSING"


def test_zero_value_is_unconfigured() -> None:
    assert MachineEnforcement().configured is False
    assert MachineEnforcement.from_dict(None).configured is False
    assert MachineEnforcement.from_dict({}).configured is False


def test_explicit_rules_derive_configured() -> None:
    rules = MachineEnforcement(in_scope=(ScopeRule(pattern="example.com"),))
    assert rules.configured is True
    assert evaluate_target("example.com", rules).allow
    assert not evaluate_target("other.example.com", rules).allow


def test_explicit_configured_true_still_requires_allowlist() -> None:
    # Even a caller asserting configured=True cannot reintroduce allow-all.
    decision = evaluate_target("8.8.8.8", MachineEnforcement(configured=True))
    assert not decision.allow
    assert decision.reason_code == "ROE_CONFIG_MISSING"


def test_explicit_unconfigured_refuses_despite_scope() -> None:
    rules = MachineEnforcement(configured=False, in_scope=(ScopeRule(pattern="example.com"),))
    assert not evaluate_target("example.com", rules).allow


def test_empty_target_refused() -> None:
    rules = MachineEnforcement.from_dict({"in_scope": ["example.com"]})
    for target in ("", "   "):
        decision = evaluate_target(target, rules)
        assert not decision.allow
        assert decision.reason_code == "INVALID_TARGET"


def test_configured_scope_still_allows_and_refuses() -> None:
    rules = MachineEnforcement.from_dict({"in_scope": ["8.8.8.8"]})
    assert rules.configured is True
    assert evaluate_target("8.8.8.8", rules).allow
    refused = evaluate_target("1.1.1.1", rules)
    assert not refused.allow
    assert refused.reason_code == "NOT_IN_SCOPE"


def test_denials_still_precede_allowlist() -> None:
    rules = MachineEnforcement.from_dict({"in_scope": ["169.254.169.254"]})
    decision = evaluate_target("169.254.169.254", rules)
    assert not decision.allow
    assert decision.reason_code == "FORBIDDEN_DESTINATION"


def test_malformed_fields_degrade_to_unconfigured_not_crash() -> None:
    rules = MachineEnforcement.from_dict(
        {
            "in_scope": {"target": "example.com"},
            "forbidden_destinations": "169.254.169.254",
            "min_inter_request_delay_ms": "soon",
            "max_concurrent_connections": "many",
            "authorized_windows": "always",
        }
    )
    assert rules.configured is False
    assert not evaluate_target("example.com", rules).allow


def test_command_and_time_evaluators_refuse_unconfigured() -> None:
    assert not evaluate_command("id", MachineEnforcement()).allow
    assert evaluate_command("id", MachineEnforcement()).reason_code == "ROE_CONFIG_MISSING"
    assert not evaluate_time_window(NOW, MachineEnforcement()).allow


def test_windows_only_block_is_configured_for_time_but_not_targets() -> None:
    rules = MachineEnforcement.from_dict(
        {
            "authorized_windows": [
                {"start": "2026-12-16T00:00:00+00:00", "end": "2026-12-17T00:00:00+00:00"}
            ]
        }
    )
    assert rules.configured is True
    assert evaluate_time_window(NOW, rules).allow
    assert not evaluate_target("8.8.8.8", rules).allow


def test_loader_missing_and_malformed_files_are_unconfigured(tmp_path: Path) -> None:
    assert load_machine_enforcement(None).configured is False
    assert load_machine_enforcement(tmp_path).configured is False
    plan = tmp_path / "plan"
    plan.mkdir()
    roe = plan / "roe.json"
    for payload in ("{not json", "[]", "{}", '{"machine_enforcement": {"in_scope": []}}'):
        roe.write_text(payload)
        rules = load_machine_enforcement(tmp_path)
        assert not evaluate_target("8.8.8.8", rules).allow, payload
    roe.write_text('{"machine_enforcement": {"in_scope": ["example.com"]}}')
    assert evaluate_target("example.com", load_machine_enforcement(tmp_path)).allow
    assert load_machine_enforcement_file(roe).configured is True
