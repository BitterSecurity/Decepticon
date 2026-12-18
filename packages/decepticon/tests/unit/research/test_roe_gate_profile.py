"""Scan guardrail profile matrix for the shared host-egress RoE gate.

Covers :mod:`decepticon.tools.research._roe_gate` profile resolution and the
``unrestricted`` bypass matrix — including the two refusals the profile may
never bypass (cloud metadata, explicit ``out_of_scope``) and the ``strict``
pin against per-call escalation.
"""

from __future__ import annotations

import pytest

from decepticon.tools.research._roe_gate import (
    PROFILE_BYPASSABLE_CODES,
    apply_scan_profile,
    check_roe,
    scan_profile,
)
from decepticon_core.types.roe import (
    MachineEnforcement,
    evaluate_target,
)


def _rules() -> MachineEnforcement:
    return MachineEnforcement.from_dict(
        {"in_scope": ["app.example.com"], "out_of_scope": ["forbidden.example.com"]}
    )


@pytest.fixture
def no_roe_env(monkeypatch, tmp_path):
    """Point every loader at an empty workspace (fail-closed), with no RoE file."""
    monkeypatch.delenv("DECEPTICON_PLAN_DIR", raising=False)
    monkeypatch.delenv("DECEPTICON_WORKSPACE_PATH", raising=False)
    monkeypatch.chdir(tmp_path)  # cwd has no plan/roe.json either
    return tmp_path


@pytest.mark.parametrize(
    ("override", "env", "expected"),
    [
        (None, "", "standard"),
        (None, "unrestricted", "unrestricted"),
        (None, "STRICT", "strict"),
        ("unrestricted", "", "unrestricted"),
        ("standard", "unrestricted", "standard"),
        ("unrestricted", "strict", "strict"),  # strict env pin blocks escalation
        ("strict", "", "strict"),
        ("bogus", "", "standard"),
        ("unrestricted", "bogus", "unrestricted"),
        (None, "bogus", "standard"),  # unknown env degrades closed
    ],
)
def test_scan_profile_resolution(override, env, expected, monkeypatch):
    monkeypatch.setenv("DECEPTICON_SCAN_PROFILE", env)
    assert scan_profile(override) == expected


def test_profile_bypassable_codes_exclude_denials():
    assert PROFILE_BYPASSABLE_CODES == frozenset(
        {"NOT_IN_SCOPE", "SENSITIVE_TLD", "ROE_CONFIG_MISSING"}
    )


def test_standard_profile_applies_verdicts_as_written():
    rules = _rules()
    decision = evaluate_target("other.example.com", rules)
    assert decision.reason_code == "NOT_IN_SCOPE"
    assert apply_scan_profile("other.example.com", decision, "standard") is decision
    assert apply_scan_profile("other.example.com", decision, "strict") is decision


def test_unrestricted_bypasses_not_in_scope():
    rules = _rules()
    decision = evaluate_target("other.example.com", rules)
    rewritten = apply_scan_profile("other.example.com", decision, "unrestricted")
    assert rewritten.allow is True
    assert rewritten.reason_code == "PROFILE_UNRESTRICTED_NOT_IN_SCOPE"
    assert "NOT_IN_SCOPE" in rewritten.reason_detail


def test_unrestricted_never_bypasses_cloud_metadata():
    decision = evaluate_target("169.254.169.254", _rules())
    assert decision.reason_code == "FORBIDDEN_DESTINATION"
    assert apply_scan_profile("169.254.169.254", decision, "unrestricted").allow is False


def test_unrestricted_never_bypasses_explicit_out_of_scope():
    decision = evaluate_target("forbidden.example.com", _rules())
    assert decision.reason_code == "OUT_OF_SCOPE"
    assert apply_scan_profile("forbidden.example.com", decision, "unrestricted").allow is False


def test_unrestricted_bypasses_sensitive_tld_refusal():
    rules = _rules()
    decision = evaluate_target("host.gov", rules)
    assert decision.reason_code == "SENSITIVE_TLD"
    rewritten = apply_scan_profile("host.gov", decision, "unrestricted")
    assert rewritten.allow is True
    assert rewritten.reason_code == "PROFILE_UNRESTRICTED_SENSITIVE_TLD"


def test_roe_cloud_metadata_opt_in_relaxes_imds():
    rules = MachineEnforcement.from_dict(
        {"in_scope": ["app.example.com"], "allow_cloud_metadata": True}
    )
    # The forbidden-destination refusal is gone, but the host still needs an
    # in-scope match: the opt-in relaxes the guardrail, not the scope.
    decision = evaluate_target("169.254.169.254", rules)
    assert decision.reason_code == "NOT_IN_SCOPE"


def test_unconfigured_roe_refuses_under_standard(no_roe_env):
    refusal = check_roe("10.0.0.5")
    assert refusal is not None and refusal["reason_code"] == "ROE_CONFIG_MISSING"
    assert refusal["profile"] == "standard"


def test_unrestricted_bypasses_unconfigured_roe(no_roe_env, monkeypatch):
    monkeypatch.setenv("DECEPTICON_SCAN_PROFILE", "unrestricted")
    assert check_roe("10.0.0.5") is None
    assert check_roe("10.0.0.5", profile="unrestricted") is None


def test_check_roe_records_the_profile_in_refusals():
    refusal = check_roe("other.example.com", _rules())
    assert refusal is not None and refusal["profile"] == "standard"


def test_strict_env_pin_blocks_unrestricted_override(monkeypatch):
    monkeypatch.setenv("DECEPTICON_SCAN_PROFILE", "strict")
    refusal = check_roe("other.example.com", _rules(), profile="unrestricted")
    assert refusal is not None
    assert refusal["profile"] == "strict"
    assert refusal["reason_code"] == "NOT_IN_SCOPE"


def test_invalid_target_refusal_survives_unrestricted():
    decision = evaluate_target("", _rules())
    assert decision.reason_code == "INVALID_TARGET"
    assert apply_scan_profile("", decision, "unrestricted").allow is False
