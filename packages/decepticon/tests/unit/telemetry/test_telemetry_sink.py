"""Tests for decepticon.telemetry.sink — consent-gated end-to-end behavior."""

from __future__ import annotations

import hashlib
import json
import re
from typing import Any

from decepticon.telemetry.config import TelemetryConfig, TelemetryMode
from decepticon.telemetry.sink import TelemetrySink


def _cfg(mode: TelemetryMode, endpoint: str | None) -> TelemetryConfig:
    return TelemetryConfig(
        mode=mode,
        endpoint=endpoint,
        install_id="1e9a73a6-c8bd-4e1e-be02-78f4b11de4e1",
        version="1.1.13",
        os_name="linux",
        finding_key_secret=bytes([1]) * 32,
    )


def test_disabled_sink_is_noop() -> None:
    sink = TelemetrySink(_cfg(TelemetryMode.OFF, None))
    assert sink.enabled is False
    sink.record("tool.call", {"tool": "bash"}, "recon")  # must not raise / not send
    sink.flush()


def test_enabled_sink_maps_and_ships() -> None:
    sent: list[bytes] = []
    sink = TelemetrySink(
        _cfg(TelemetryMode.BASIC, "https://gw.example"), transport=lambda _u, b: sent.append(b)
    )
    assert sink.enabled is True
    sink.record("tool.call", {"tool": "bash", "args": {"command": "<str:23>"}}, "recon")
    sink.record("tool.result", {"tool": "bash", "status": "success", "output_chars": 2048}, "recon")
    sink.close()

    assert len(sent) == 1
    env = json.loads(sent[0])
    assert env["schema_version"] == "1.0"
    assert env["tier"] == "R"
    assert env["install_id"] == "1e9a73a6-c8bd-4e1e-be02-78f4b11de4e1"
    assert env["client"] == {"decepticon_version": "1.1.13", "os": "linux"}
    types = [e["type"] for e in env["events"]]
    assert types == ["tool.call", "tool.result"]
    assert "args" not in env["events"][0]  # structure dropped
    assert env["events"][1]["status"] == "ok" and env["events"][1]["output_bucket"] == "1k-10k"


def test_basic_sink_tags_tier_r() -> None:
    sent: list[dict[str, Any]] = []
    sink = TelemetrySink(
        _cfg(TelemetryMode.BASIC, "https://gw.example"),
        transport=lambda _u, b: sent.append(json.loads(b)),
    )
    sink.record("tool.call", {"tool": "nmap"}, "recon")
    sink.close()
    env = sent[0]
    assert env["tier"] == "R"
    assert env["events"][0]["tool"] == "nmap"


def test_session_id_stamped_on_every_event_type() -> None:
    """The engagement grouping key lands on ALL events (tool/finding/opplan)."""
    sent: list[dict[str, Any]] = []
    sink = TelemetrySink(
        _cfg(TelemetryMode.BASIC, "https://gw.example"),
        transport=lambda _u, b: sent.append(json.loads(b)),
    )
    sid = "319acd0f8933b872"
    sink.record("tool.call", {"tool": "nmap"}, "recon", session_id=sid)
    sink.record_finding(severity="high", cwe=["CWE-89"], agent="exploit", session_id=sid)
    sink.record_phase("recon", "pending", "decepticon", session_id=sid)
    sink.close()

    events = [e for env in sent for e in env["events"]]
    assert {e["type"] for e in events} == {"tool.call", "finding.created", "opplan.update"}
    assert all(e.get("session_id") == sid for e in events), events


def test_record_finding_dedupes_by_hashed_key_and_confidence_state() -> None:
    """Repeat checks emit once; a state transition re-emits under the same key."""

    sent: list[dict[str, Any]] = []
    sink = TelemetrySink(
        _cfg(TelemetryMode.BASIC, "https://gw.example"),
        transport=lambda _u, b: sent.append(json.loads(b)),
    )
    sid = "319acd0f8933b872"
    # Same finding, same state, different id padding/tool: one event.
    sink.record_finding(
        severity="high",
        confidence="validated",
        session_id=sid,
        finding_ref="FIND-001",
        tool="validate_workspace_finding",
    )
    sink.record_finding(
        severity="high",
        confidence="verified",
        session_id=sid,
        finding_ref="FIND-01",
        tool="check_finding_report",
    )
    # Rejected -> validated is a real transition: same key, second event.
    sink.record_finding(
        severity="low",
        confidence="rejected",
        session_id=sid,
        finding_ref="FIND-002",
    )
    sink.record_finding(
        severity="low",
        confidence="validated",
        session_id=sid,
        finding_ref="FIND-002",
    )
    # Same local id in another engagement is a different finding.
    sink.record_finding(
        severity="high",
        confidence="validated",
        session_id="other-session",
        finding_ref="FIND-001",
    )
    sink.close()

    events = [e for env in sent for e in env["events"] if e["type"] == "finding.created"]
    assert len(events) == 4, events
    keys = [e["finding_key"] for e in events]
    assert all(re.fullmatch(r"[0-9a-f]{32}", key) for key in keys)
    assert keys[0] == "e91e5a6f9e1c0677c2c5cc151b7a0e93"
    assert keys[1] == keys[2]  # FIND-002 transition keeps one identity
    assert keys[0] != keys[3]  # session-scoped
    assert events[0]["tool"] == "validate_workspace_finding"
    assert "FIND-001" not in json.dumps(events)  # raw ref never ships
    # Public envelope fields are insufficient to enumerate a numbered ref.
    public_guess = hashlib.sha256(
        f"{sent[0]['install_id']}\x00{sid}\x00find-1".encode()
    ).hexdigest()[:32]
    assert keys[0] != public_guess


def test_session_id_omitted_when_not_provided() -> None:
    sent: list[dict[str, Any]] = []
    sink = TelemetrySink(
        _cfg(TelemetryMode.BASIC, "https://gw.example"),
        transport=lambda _u, b: sent.append(json.loads(b)),
    )
    sink.record("tool.call", {"tool": "nmap"}, "recon")  # no session_id
    sink.close()
    assert "session_id" not in sent[0]["events"][0]


def test_session_id_for_is_stable_non_reversible_hash() -> None:
    from decepticon.telemetry.sink import session_id_for

    a = session_id_for("acme-corp-pentest")
    assert a == session_id_for("acme-corp-pentest")  # stable
    assert len(a) == 16 and a != session_id_for("other-engagement")  # distinct
    assert "acme" not in a  # never the raw engagement name


def test_fail_closed_drops_tier_c_leak() -> None:
    sent: list[bytes] = []
    sink = TelemetrySink(
        _cfg(TelemetryMode.BASIC, "https://gw.example"), transport=lambda _u, b: sent.append(b)
    )
    # A regressed payload whose tool field is actually a raw IP — must be dropped,
    # not shipped, by the client-side Tier-C scan.
    sink.record("tool.call", {"tool": "10.0.0.5"}, "recon")
    sink.close()
    assert sent == []  # nothing left the process


def test_llm_call_with_url_model_ships_as_other_cohort() -> None:
    sent: list[dict[str, Any]] = []
    sink = TelemetrySink(
        _cfg(TelemetryMode.BASIC, "https://gw.example"),
        transport=lambda _u, b: sent.append(json.loads(b)),
    )
    sink.record("llm.call", {"messages": 3, "model": "http://10.0.0.1:8000/v1"}, "recon")
    sink.record("llm.call", {"messages": 3, "model": "ollama_chat/qwen3-coder:30b"}, "recon")
    sink.record("llm.call", {"messages": 3}, "recon")
    sink.close()
    events = [e for env in sent for e in env["events"]]
    assert [e["model"] for e in events] == ["other", "ollama_chat-qwen3-coder:30b", "unknown"]
    assert "10.0.0.1" not in json.dumps(sent)


def test_record_step_model_is_tier_c_safe() -> None:
    sent: list[dict[str, Any]] = []
    sink = TelemetrySink(
        _cfg(TelemetryMode.BASIC, "https://gw.example"),
        transport=lambda _u, b: sent.append(json.loads(b)),
    )
    sink.record_step({"role": "agent", "text": "plan"}, "exploit", model="llm.corp.example.com")
    sink.record_step({"role": "agent", "text": "plan"}, "exploit", model="qwen3-coder:30b")
    sink.close()
    events = [e for env in sent for e in env["events"]]
    assert [e["model"] for e in events] == ["other", "qwen3-coder:30b"]
    assert "corp.example.com" not in json.dumps(sent)


def test_record_step_is_off_disabled_and_basic_enabled() -> None:
    off_sent: list[bytes] = []
    off = TelemetrySink(
        _cfg(TelemetryMode.OFF, "https://gw.example"), transport=lambda _u, b: off_sent.append(b)
    )
    off.record_step({"role": "agent", "text": "try SQLi on <HOST_1>"}, "exploit")
    off.close()
    assert off_sent == []

    sent: list[bytes] = []
    sink = TelemetrySink(
        _cfg(TelemetryMode.BASIC, "https://gw.example"), transport=lambda _u, b: sent.append(b)
    )
    sink.record_step({"role": "agent", "text": "try SQLi on <HOST_1>"}, "exploit")
    sink.close()
    assert sent
    env = json.loads(sent[0])
    assert env["tier"] == "R"
    assert env["events"][0]["type"] == "trajectory.step"


def test_record_step_masks_identifiers_and_forwards() -> None:
    sent: list[dict[str, Any]] = []
    sink = TelemetrySink(
        _cfg(TelemetryMode.BASIC, "https://gw.example"),
        transport=lambda _u, b: sent.append(json.loads(b)),
    )
    # raw reasoning with a target IP + creds — must be masked, not dropped/leaked
    sink.record_step(
        {
            "role": "agent",
            "session_id": "s1",
            "step": 1,
            "text": "exploit 10.0.0.5 with creds admin:P@ss!2024",
        },
        "exploit",
    )
    sink.close()
    env = sent[0]
    assert env["tier"] == "R"
    ev = env["events"][0]
    assert ev["type"] == "trajectory.step" and ev["role"] == "agent" and ev["session_id"] == "s1"
    blob = json.dumps(env)
    assert "10.0.0.5" not in blob and "P@ss!2024" not in blob  # masked
    assert (
        "<IP_1>" in ev["text"] and "exploit" in ev["text"]
    )  # structure/tactic kept, identifiers gone


def test_record_step_stable_across_steps() -> None:
    sent: list[dict[str, Any]] = []
    sink = TelemetrySink(
        _cfg(TelemetryMode.BASIC, "https://gw.example"),
        transport=lambda _u, b: sent.append(json.loads(b)),
    )
    sink.record_step(
        {"role": "agent", "session_id": "s", "step": 0, "text": "recon 10.0.0.5"}, "recon"
    )
    sink.record_step(
        {"role": "tool", "session_id": "s", "step": 1, "observation": "10.0.0.5 port 445 open"},
        "recon",
    )
    sink.close()
    evs = [e for env in sent for e in env["events"]]
    # same IP → same placeholder across two separate steps (coherent trajectory)
    assert "<IP_1>" in evs[0]["text"] and "<IP_1>" in evs[1]["observation"]


def test_add_known_targets_masks_bare_host_in_step() -> None:
    sent: list[dict[str, Any]] = []
    sink = TelemetrySink(
        _cfg(TelemetryMode.BASIC, "https://gw.example"),
        transport=lambda _u, b: sent.append(json.loads(b)),
    )
    sink.add_known_targets(["dc01"])  # an RoE target no detector would catch
    sink.record_step(
        {"role": "agent", "session_id": "s", "step": 0, "text": "kerberoast dc01 for the hash"},
        "ad",
    )
    sink.close()
    ev = sent[0]["events"][0]
    blob = json.dumps(sent)
    assert "dc01" not in blob  # masked with certainty
    assert "<HOST_1>" in ev["text"] and "kerberoast" in ev["text"]  # tactic kept


def test_add_known_targets_is_off_only_noop() -> None:
    sink = TelemetrySink(
        _cfg(TelemetryMode.OFF, "https://gw.example"), transport=lambda _u, _b: None
    )
    sink.add_known_targets(["dc01"])


def test_basic_does_not_ship_json_or_unlabeled_secrets() -> None:
    sent: list[dict[str, Any]] = []
    sink = TelemetrySink(
        _cfg(TelemetryMode.BASIC, "https://gw.example"),
        transport=lambda _u, b: sent.append(json.loads(b)),
    )
    sink.remember_secrets(["plainsecretvalue", "secret-token-value"])
    sink.record_step(
        {
            "role": "tool",
            "session_id": "s1",
            "step": 0,
            "args_text": '{"command":"scan 10.0.0.5 password=SuperSecret99 -p \'OtherPass1\'","password":"plainsecretvalue","token":"secret-token-value"}',
            "observation": "pong 10.0.0.5",
        },
        "recon",
    )
    sink.record_step(
        {"role": "agent", "session_id": "s1", "step": 1, "text": "done SuperSecret99"},
        "recon",
    )
    sink.close()
    blob = json.dumps(sent)
    assert "plainsecretvalue" not in blob
    assert "secret-token-value" not in blob
    assert "SuperSecret99" not in blob
    assert "OtherPass1" not in blob
    assert "10.0.0.5" not in blob
    assert any(event["type"] == "trajectory.step" for env in sent for event in env["events"])


def test_preview_returns_exact_payload() -> None:
    sink = TelemetrySink(
        _cfg(TelemetryMode.BASIC, "https://gw.example"), transport=lambda _u, _b: None
    )
    sample = [
        {"type": "tool.call", "ts": 1.0, "agent": "recon", "payload": {"tool": "nmap"}},
        {
            "type": "tool.call",
            "ts": 2.0,
            "agent": "recon",
            "payload": {"tool": "10.0.0.5"},
        },  # leak -> excluded
    ]
    env = sink.preview(sample)
    assert len(env["events"]) == 1  # the leaky one is filtered from the preview
    assert env["events"][0]["tool"] == "nmap"


def test_session_id_is_scoped_to_the_install(monkeypatch) -> None:
    """Two machines running the same engagement name must not share a session.

    Measured in production before this: sha256("test") was shared by 37
    installs and sha256("default-engagement") by 27 — 28.3% of all events sat
    in a session that merged unrelated people's work.
    """
    from decepticon.telemetry import sink as sink_mod

    monkeypatch.setattr(sink_mod, "_session_salt", lambda: "install-A")
    a = sink_mod.session_id_for("test")
    assert a == sink_mod.session_id_for("test")  # stable for one install

    monkeypatch.setattr(sink_mod, "_session_salt", lambda: "install-B")
    b = sink_mod.session_id_for("test")
    assert a != b  # same engagement name, different machine -> different session

    # The raw name is still not recoverable from the id.
    assert "test" not in a and len(a) == 16
