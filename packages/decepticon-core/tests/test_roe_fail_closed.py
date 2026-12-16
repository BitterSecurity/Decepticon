"""Fail-closed behaviour for an unconfigured machine RoE ruleset."""

from __future__ import annotations

from decepticon_core.types.roe import MachineEnforcement, evaluate_target


def test_unconfigured_rules_refuse_any_target() -> None:
    decision = evaluate_target("8.8.8.8", MachineEnforcement(configured=False))
    assert not decision.allow
    assert decision.reason_code == "ROE_CONFIG_MISSING"


def test_unconfigured_rules_refuse_before_allow_default() -> None:
    decision = evaluate_target("", MachineEnforcement(configured=False))
    assert not decision.allow
    assert decision.reason_code == "ROE_CONFIG_MISSING"


def test_configured_scope_still_allows_in_scope_and_refuses_other() -> None:
    rules = MachineEnforcement.from_dict({"in_scope": ["8.8.8.8"]})
    assert evaluate_target("8.8.8.8", rules).allow
    assert not evaluate_target("1.1.1.1", rules).allow
