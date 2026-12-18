"""HITL approval policies: default vs minimal (operator-speed) posture."""

from __future__ import annotations

from decepticon.middleware.hitl import (
    DEFAULT_HIGH_IMPACT_POLICY,
    MINIMAL_HIGH_IMPACT_POLICY,
    ApprovalPolicyRule,
)


def _tags(policy):
    return {r.technique_tag for r in policy if r.technique_tag}


def _patterns(policy):
    return {r.tool_pattern for r in policy if r.tool_pattern}


def test_default_policy_gates_destructive_and_c2():
    assert _tags(DEFAULT_HIGH_IMPACT_POLICY) == {"T1003", "T1485", "T1486"}
    assert _patterns(DEFAULT_HIGH_IMPACT_POLICY) == {
        r"^(sliver_implant|sliver_generate|c2_deploy)",
        r"^(sigma_to|yara_to)_",
    }


def test_default_policy_has_no_bash_rule():
    # The removed informational per-shell confirmation must not return.
    assert not any(r.tool_pattern and "bash" in r.tool_pattern for r in DEFAULT_HIGH_IMPACT_POLICY)


def test_minimal_policy_keeps_only_destructive_and_implant():
    assert _tags(MINIMAL_HIGH_IMPACT_POLICY) == {"T1485", "T1486"}
    assert _patterns(MINIMAL_HIGH_IMPACT_POLICY) == {
        r"^(sliver_implant|sliver_generate|c2_deploy)",
    }


def test_minimal_policy_rules_match_default_objects():
    for rule in MINIMAL_HIGH_IMPACT_POLICY:
        assert rule in DEFAULT_HIGH_IMPACT_POLICY


def test_rule_dataclass_defaults_deny_on_timeout():
    rule = ApprovalPolicyRule(technique_tag="T9999", reason="test")
    assert rule.default_on_timeout == "deny"


def test_hitl_policy_env_selection(monkeypatch):
    from decepticon.agents.middleware_slots import _hitl_policy

    monkeypatch.setenv("DECEPTICON_HITL__POLICY", "minimal")
    assert _hitl_policy() is MINIMAL_HIGH_IMPACT_POLICY

    monkeypatch.setenv("DECEPTICON_HITL__POLICY", "default")
    assert _hitl_policy() is DEFAULT_HIGH_IMPACT_POLICY

    monkeypatch.setenv("DECEPTICON_HITL__POLICY", "bogus")
    assert _hitl_policy() is DEFAULT_HIGH_IMPACT_POLICY

    monkeypatch.delenv("DECEPTICON_HITL__POLICY", raising=False)
    assert _hitl_policy() is DEFAULT_HIGH_IMPACT_POLICY


def test_make_hitl_skips_when_disabled(monkeypatch):
    from decepticon.agents.middleware_slots import _make_hitl

    monkeypatch.setenv("DECEPTICON_HITL__ENABLED", "0")
    assert _make_hitl(role="recon") is None


def test_make_hitl_uses_minimal_policy_when_selected(monkeypatch):
    from decepticon.agents.middleware_slots import _make_hitl

    monkeypatch.setenv("DECEPTICON_HITL__ENABLED", "1")
    monkeypatch.setenv("DECEPTICON_HITL__POLICY", "minimal")
    mw = _make_hitl(role="recon")
    assert mw is not None
    # The middleware holds the policy list object itself — no copy, no drift.
    assert mw._policy is MINIMAL_HIGH_IMPACT_POLICY
    assert _tags(mw._policy) == {"T1485", "T1486"}


def test_policies_are_not_shared_mutable_state():
    # The minimal policy filters the default list into a fresh list; mutating
    # one must not touch the other.
    assert MINIMAL_HIGH_IMPACT_POLICY is not DEFAULT_HIGH_IMPACT_POLICY
    assert len(MINIMAL_HIGH_IMPACT_POLICY) == 3
    assert len(DEFAULT_HIGH_IMPACT_POLICY) == 5
