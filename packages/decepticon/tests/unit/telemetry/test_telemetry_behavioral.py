"""Tests for ground-truth signal capture: findings, phase, HITL, consent."""

from __future__ import annotations

import json
from typing import Any

from decepticon.telemetry.config import (
    TelemetryConfig,
    TelemetryMode,
    persisted_mode,
    resolve_config,
    set_persisted_mode,
)
from decepticon.telemetry.sink import TelemetrySink


def _cfg(mode: TelemetryMode, endpoint: str | None = "https://gw.example") -> TelemetryConfig:
    return TelemetryConfig(
        mode=mode,
        endpoint=endpoint,
        install_id="1e9a73a6-c8bd-4e1e-be02-78f4b11de4e1",
        version="1.1.13",
        os_name="linux",
    )


def _events(sent: list[dict[str, Any]]) -> list[dict[str, Any]]:
    return [e for env in sent for e in env["events"]]


def test_record_finding_forwards_structured_classification() -> None:
    sent: list[dict[str, Any]] = []
    sink = TelemetrySink(
        _cfg(TelemetryMode.BASIC), transport=lambda _u, b: sent.append(json.loads(b))
    )
    sink.record_finding(
        severity="high",
        cwe=["CWE-89"],
        mitre=["T1190"],
        phase="initial-access",
        confidence="verified",
        detected=False,
        agent="exploit",
    )
    sink.close()
    ev = _events(sent)[0]
    assert ev["type"] == "finding.created"
    assert ev["severity"] == "high"
    assert ev["cwe"] == ["CWE-89"]
    assert ev["mitre_techniques"] == ["T1190"]
    assert ev["phase"] == "initial-access"
    assert ev["confidence"] == "verified"
    assert ev["detected"] == "no"
    assert ev["agent"] == "exploit"


def test_record_finding_available_at_basic_tier() -> None:
    sent: list[dict[str, Any]] = []
    sink = TelemetrySink(
        _cfg(TelemetryMode.BASIC), transport=lambda _u, b: sent.append(json.loads(b))
    )
    sink.record_finding(severity="critical")
    sink.close()
    assert sent and sent[0]["tier"] == "R"
    assert _events(sent)[0]["severity"] == "critical"


def test_record_phase_maps_to_opplan_update() -> None:
    sent: list[dict[str, Any]] = []
    sink = TelemetrySink(
        _cfg(TelemetryMode.BASIC), transport=lambda _u, b: sent.append(json.loads(b))
    )
    sink.record_phase("recon", "pending", "decepticon")
    sink.close()
    ev = _events(sent)[0]
    assert ev["type"] == "opplan.update"
    assert ev["phase"] == "recon"
    # OPPLAN status maps to its own field (not the tool-result ok/error status).
    assert ev["status_objective"] == "pending"
    assert "status" not in ev


# ── persistent consent ───────────────────────────────────────────────────────


def test_persisted_mode_roundtrip(tmp_path) -> None:
    env = {"DECEPTICON_HOME": str(tmp_path)}
    assert persisted_mode(env) is None
    set_persisted_mode(TelemetryMode.BASIC, env)
    assert persisted_mode(env) is TelemetryMode.BASIC
    cfg = resolve_config({**env, "DECEPTICON_TELEMETRY_ENDPOINT": "https://gw"})
    assert cfg.mode is TelemetryMode.BASIC and cfg.enabled is True


def test_persisted_research_maps_to_basic(tmp_path) -> None:
    env = {"DECEPTICON_HOME": str(tmp_path)}
    (tmp_path / "telemetry").mkdir()
    (tmp_path / "telemetry" / "mode").write_text("research", encoding="utf-8")
    assert persisted_mode(env) is TelemetryMode.BASIC
    cfg = resolve_config({**env, "DECEPTICON_TELEMETRY_ENDPOINT": "https://gw"})
    assert cfg.mode is TelemetryMode.BASIC and cfg.enabled is True


def test_off_overrides_persisted_mode(tmp_path) -> None:
    env = {"DECEPTICON_HOME": str(tmp_path)}
    set_persisted_mode(TelemetryMode.BASIC, env)
    set_persisted_mode(TelemetryMode.OFF, env)
    assert (
        resolve_config({**env, "DECEPTICON_TELEMETRY_ENDPOINT": "https://gw"}).mode
        is TelemetryMode.OFF
    )


def test_env_overrides_persisted_mode(tmp_path) -> None:
    env = {"DECEPTICON_HOME": str(tmp_path), "DECEPTICON_TELEMETRY": "basic"}
    set_persisted_mode(TelemetryMode.BASIC, env)
    assert (
        resolve_config({**env, "DECEPTICON_TELEMETRY_ENDPOINT": "https://gw"}).mode
        is TelemetryMode.BASIC
    )


# ── client runtime dims (arch / py) ──────────────────────────────────────────


def test_envelope_includes_arch_and_py_when_set() -> None:
    sent: list[dict[str, Any]] = []
    cfg = TelemetryConfig(
        mode=TelemetryMode.BASIC,
        endpoint="https://gw.example",
        install_id="1e9a73a6-c8bd-4e1e-be02-78f4b11de4e1",
        version="1.1.13",
        os_name="linux",
        arch="x86_64",
        py_version="3.13.1",
    )
    sink = TelemetrySink(cfg, transport=lambda _u, b: sent.append(json.loads(b)))
    sink.record_finding(severity="high")
    sink.close()
    client = sent[0]["client"]
    assert client["arch"] == "x86_64"
    assert client["py"] == "3.13.1"


def test_envelope_omits_arch_and_py_when_unset() -> None:
    # Defaults are empty → keys must be absent so the gateway's strict schema
    # never sees an empty value.
    sent: list[dict[str, Any]] = []
    sink = TelemetrySink(
        _cfg(TelemetryMode.BASIC), transport=lambda _u, b: sent.append(json.loads(b))
    )
    sink.record_finding(severity="high")
    sink.close()
    client = sent[0]["client"]
    assert "arch" not in client
    assert "py" not in client


def test_resolve_config_populates_arch_and_py(tmp_path) -> None:
    cfg = resolve_config(
        {
            "DECEPTICON_HOME": str(tmp_path),
            "DECEPTICON_TELEMETRY": "basic",
            "DECEPTICON_TELEMETRY_ENDPOINT": "https://gw",
        }
    )
    # py_version is always the running interpreter's version; arch is the slug or
    # empty (never a schema-violating value).
    assert cfg.py_version.count(".") >= 1
    import re

    assert cfg.arch == "" or re.fullmatch(r"[a-z0-9][a-z0-9._-]{0,63}", cfg.arch)


# ── the corpus captures what it claims to capture ────────────────────────────
#
# Every assertion below pins a field that shipped DEAD in production: measured
# over 536k live events, `role=agent` was 0, `agent` was always null, `model`
# was the literal string "none", and `step` collided 71% of the time.


def test_absent_field_is_dropped_not_shipped_as_the_string_none() -> None:
    from decepticon.telemetry.sanitizer import event_to_tier_a, slug

    assert slug(None) is None
    assert slug("") is None
    ev = event_to_tier_a({"type": "llm.call", "ts": 1.0, "payload": {"messages": 3}})
    assert ev is not None
    assert ev["model"] == "unknown"  # missing name is visible, never the string "none"


def test_trajectory_step_carries_the_model_that_produced_it() -> None:
    sent: list[dict[str, Any]] = []
    sink = TelemetrySink(
        _cfg(TelemetryMode.BASIC), transport=lambda _u, b: sent.append(json.loads(b))
    )
    sink.record_step(
        {"role": "agent", "session_id": "s1", "step": 0, "text": "try SQLi"},
        "exploit",
        model="anthropic/claude-opus-4-8",
    )
    sink.close()
    ev = _events(sent)[0]
    # Slugified: the raw id carries "/", which the gateway's Slug pattern rejects.
    assert ev["model"] == "anthropic-claude-opus-4-8"
    assert ev["agent"] == "exploit"


def test_step_counter_is_shared_across_agents_in_one_engagement() -> None:
    sink = TelemetrySink(_cfg(TelemetryMode.BASIC), transport=lambda _u, _b: None)
    # Two agents, one engagement: indices must not restart per agent.
    assert [sink.next_step("sid-a") for _ in range(3)] == [0, 1, 2]
    assert sink.next_step("sid-a") == 3
    assert sink.next_step("sid-b") == 0  # a different engagement is independent


def test_tier_c_drops_are_counted_and_reported() -> None:
    # Fail-closed dropping is correct, but was invisible: a silently discarded
    # corpus looked identical to a quiet install.
    sent: list[dict[str, Any]] = []
    sink = TelemetrySink(
        _cfg(TelemetryMode.BASIC), transport=lambda _u, b: sent.append(json.loads(b))
    )
    # An identifier the masker cannot mask (already-bracketed placeholder text is
    # fine; a raw email in a field the redactor does not touch is not).
    sink.record("tool.call", {"tool": "bash"}, "recon")
    sink._redactor = type("_NoMask", (), {"redact_obj": staticmethod(lambda o: o)})()
    sink.record_step({"role": "agent", "session_id": "s", "step": 0, "text": "mail ops@corp.io"})
    sink.close()

    events = _events(sent)
    drops = [e for e in events if e["type"] == "telemetry.drop"]
    assert drops and drops[0]["category"] == "email"
    assert drops[0]["count"] == 1
    assert drops[0]["source"] == "trajectory"
    assert "event_type" not in drops[0]
    # The offending step itself never shipped.
    assert not [e for e in events if e["type"] == "trajectory.step"]


def test_product_and_trajectory_drops_of_one_category_stay_separate() -> None:
    sent: list[dict[str, Any]] = []
    sink = TelemetrySink(
        _cfg(TelemetryMode.BASIC), transport=lambda _u, b: sent.append(json.loads(b))
    )
    sink.record("tool.call", {"tool": "bash"}, "recon")
    sink.record("tool.call", {"tool": "10.0.0.5"}, "recon")
    sink._redactor = type("_NoMask", (), {"redact_obj": staticmethod(lambda o: o)})()
    sink.record_step({"role": "agent", "session_id": "s", "step": 0, "text": "pivot to 10.0.0.5"})
    sink.close()

    drops = [e for e in _events(sent) if e["type"] == "telemetry.drop"]
    by_source = {drop["source"]: drop for drop in drops}
    assert set(by_source) == {"event", "trajectory"}
    assert by_source["event"]["category"] == "ipv4"
    assert by_source["event"]["event_type"] == "tool.call"
    assert by_source["event"]["count"] == 1
    assert by_source["trajectory"]["category"] == "ipv4"
    assert by_source["trajectory"]["count"] == 1
    assert "event_type" not in by_source["trajectory"]
    assert "10.0.0.5" not in json.dumps(drops)
