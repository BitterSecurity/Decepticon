"""Fail-closed invariant: absent RoE state is never configured state.

Regression tests for issue #1446. The zero value, empty/malformed blocks,
and empty allowlists must refuse in every evaluator; only an explicit
in-scope match allows target egress.
"""

from __future__ import annotations

import json
from datetime import datetime, timedelta, timezone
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
        }
    )
    assert rules.configured is False
    assert not evaluate_target("example.com", rules).allow


@pytest.mark.parametrize("flag", ["allow_cloud_metadata", "allow_sensitive_tlds"])
@pytest.mark.parametrize(
    "value", [None, 0, 1, 0.0, 1.0, "false", "true", "", [], [True], {}, {"value": False}]
)
def test_permission_flags_reject_non_booleans_and_loader_refuses(
    tmp_path: Path, flag: str, value: object
) -> None:
    block = {"in_scope": ["example.com"], flag: value}
    with pytest.raises(ValueError, match=rf"machine_enforcement\.{flag} must be a JSON boolean"):
        MachineEnforcement.from_dict(block)
    roe = tmp_path / "roe.json"
    roe.write_text(json.dumps({"machine_enforcement": block}), encoding="utf-8")
    rules = load_machine_enforcement_file(roe)
    assert rules.configured is False
    assert not evaluate_target("example.com", rules).allow
    assert not evaluate_time_window(NOW, rules).allow


@pytest.mark.parametrize("flag", ["allow_cloud_metadata", "allow_sensitive_tlds"])
@pytest.mark.parametrize("value", [False, True])
def test_permission_flags_preserve_boolean_values(flag: str, value: bool) -> None:
    rules = MachineEnforcement.from_dict({"in_scope": ["example.com"], flag: value})
    assert getattr(rules, flag) is value
    assert evaluate_target("example.com", rules).allow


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


@pytest.mark.parametrize("field", ["authorized_windows", "blackout_windows"])
@pytest.mark.parametrize(
    "windows",
    [
        None,
        "always",
        {},
        True,
        [None],
        [{}],
        [{"start": "2026-12-16T00:00:00Z"}],
        [{"end": "2026-12-17T00:00:00Z"}],
        [["2026-12-16T00:00:00Z"]],
        [[0, "2026-12-17T00:00:00Z"]],
        [["not-a-date", "2026-12-17T00:00:00Z"]],
        [["2026-12-16T00:00:00", "2026-12-17T00:00:00"]],
        [["2026-12-16T00:00:00Z", "2026-12-17T00:00:00"]],
        [["2026-12-16T00:00:00", "2026-12-17T00:00:00Z"]],
        [["2026-12-17T00:00:00Z", "2026-12-16T00:00:00Z"]],
        [["2026-12-16T00:00:00Z", "2026-12-16T00:00:00+00:00"]],
        [["2026-12-16T01:00:00+01:00", "2026-12-16T00:00:00Z"]],
        [["2026-12-16T01:00:00-01:00", "2026-12-16T02:00:00+01:00"]],
        [["0001-01-01T00:00:00+01:00", "2026-12-17T00:00:00Z"]],
        [
            ["2026-12-16T00:00:00Z", "2026-12-17T00:00:00Z"],
            ["2026-12-16T00:00:00", "2026-12-17T00:00:00"],
        ],
    ],
)
def test_invalid_time_windows_reject_document_and_loader_refuses(
    tmp_path: Path, field: str, windows: object
) -> None:
    document = {"machine_enforcement": {"in_scope": ["example.com"], field: windows}}
    with pytest.raises(ValueError, match=rf"machine_enforcement\.{field}"):
        MachineEnforcement.from_document(document)
    plan = tmp_path / "plan"
    plan.mkdir()
    path = plan / "roe.json"
    original = json.dumps(document).encode()
    path.write_bytes(original)
    for rules in (load_machine_enforcement(tmp_path), load_machine_enforcement_file(path)):
        assert not rules.configured
        assert not evaluate_target("example.com", rules).allow
        assert not evaluate_command("local-placeholder", rules).allow
        assert evaluate_time_window(NOW, rules).reason_code == "ROE_CONFIG_MISSING"
    assert path.read_bytes() == original


@pytest.mark.parametrize("field", ["authorized_windows", "blackout_windows"])
def test_time_windows_normalize_equivalent_offsets(tmp_path: Path, field: str) -> None:
    windows = [
        {"start": "2026-12-16T00:00:00Z", "end": "2026-12-17T00:00:00Z"},
        ["2026-12-16T05:30:00+05:30", "2026-12-16T17:00:00-07:00"],
    ]
    path = tmp_path / "roe.json"
    path.write_text(
        json.dumps({"machine_enforcement": {"in_scope": ["example.com"], field: windows}})
    )
    rules = load_machine_enforcement_file(path)
    expected = (NOW, NOW + timedelta(days=1))
    assert getattr(rules, field) == (expected, expected)
    assert all(
        endpoint.tzinfo is timezone.utc for pair in getattr(rules, field) for endpoint in pair
    )
    decision = evaluate_time_window(NOW.astimezone(timezone(timedelta(hours=9))), rules)
    assert decision.allow is (field == "authorized_windows")


@pytest.mark.parametrize("windows", [{}, {"authorized_windows": [], "blackout_windows": []}])
def test_omitted_and_empty_optional_windows_remain_unrestricted(windows: dict) -> None:
    rules = MachineEnforcement.from_dict({"in_scope": ["example.com"], **windows})
    assert evaluate_time_window(NOW, rules).allow
    assert evaluate_target("example.com", rules).allow


@pytest.mark.parametrize(
    ("offset", "code", "allow"),
    [
        (-1, "OUTSIDE_TESTING_WINDOW", False),
        (0, "IN_TESTING_WINDOW", True),
        (3599, "IN_TESTING_WINDOW", True),
        (3600, "BLACKOUT_WINDOW", False),
        (7199, "BLACKOUT_WINDOW", False),
        (7200, "IN_TESTING_WINDOW", True),
        (10799, "IN_TESTING_WINDOW", True),
        (10800, "OUTSIDE_TESTING_WINDOW", False),
    ],
)
def test_time_window_boundaries_and_blackout_precedence(
    offset: int, code: str, allow: bool
) -> None:
    rules = MachineEnforcement(
        in_scope=(ScopeRule("example.com"),),
        authorized_windows=((NOW, NOW + timedelta(hours=3)),),
        blackout_windows=((NOW + timedelta(hours=1), NOW + timedelta(hours=2)),),
    )
    decision = evaluate_time_window(NOW + timedelta(seconds=offset), rules)
    assert decision.reason_code == code
    assert decision.allow is allow


def test_naive_evaluation_clock_is_structured_refusal() -> None:
    rules = MachineEnforcement.from_dict({"in_scope": ["example.com"]})
    decision = evaluate_time_window(NOW.replace(tzinfo=None), rules)
    assert not decision.allow
    assert decision.reason_code == "INVALID_TIME"


@pytest.mark.parametrize("field", ["authorized_windows", "blackout_windows"])
def test_direct_window_rules_require_offsets_and_normalize(field: str) -> None:
    with pytest.raises(ValueError, match="explicit UTC offsets"):
        MachineEnforcement(
            in_scope=(ScopeRule("example.com"),),
            **{field: ((NOW.replace(tzinfo=None), NOW + timedelta(hours=1)),)},
        )
    offset = timezone(timedelta(hours=9))
    rules = MachineEnforcement(
        in_scope=(ScopeRule("example.com"),),
        **{field: ((NOW.astimezone(offset), (NOW + timedelta(hours=1)).astimezone(offset)),)},
    )
    assert all(endpoint.tzinfo is timezone.utc for endpoint in getattr(rules, field)[0])
