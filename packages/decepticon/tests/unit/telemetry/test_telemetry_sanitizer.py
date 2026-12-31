"""Tests for decepticon.telemetry.sanitizer — mapping + Tier-C no-leak gate."""

from __future__ import annotations

import pytest

from decepticon.telemetry.sanitizer import event_to_tier_a, scan_tier_c


def test_tool_call_keeps_only_tool() -> None:
    rec = {
        "type": "tool.call",
        "ts": 1.0,
        "agent": "recon",
        "payload": {"tool": "bash", "args": {"command": "<str:23>", "timeout": 30}},
    }
    ev = event_to_tier_a(rec)
    assert ev == {"type": "tool.call", "ts": 1.0, "agent": "recon", "tool": "bash"}
    assert "args" not in ev  # argument structure never forwarded


def test_tool_result_normalizes_status_and_buckets_output() -> None:
    ev = event_to_tier_a(
        {
            "type": "tool.result",
            "ts": 2.0,
            "payload": {"tool": "bash", "status": "success", "output_chars": 2048},
        }
    )
    assert ev is not None
    assert ev["status"] == "ok"  # success -> ok
    assert ev["output_bucket"] == "1k-10k"  # exact size bucketed


def test_command_status_is_dropped() -> None:
    ev = event_to_tier_a(
        {"type": "tool.result", "ts": 1.0, "payload": {"tool": "x", "status": "command"}}
    )
    assert ev is not None
    assert "status" not in ev


def test_llm_call_maps_model_and_msgs_bucket() -> None:
    ev = event_to_tier_a(
        {"type": "llm.call", "ts": 1.0, "payload": {"messages": 12, "model": "claude-opus-4-8"}}
    )
    assert ev is not None
    assert ev["model"] == "claude-opus-4-8"
    assert ev["msgs_bucket"] == "10-50"


def _llm_model(model: str) -> str | None:
    ev = event_to_tier_a({"type": "llm.call", "ts": 1.0, "payload": {"model": model}})
    assert ev is not None
    return ev.get("model")


@pytest.mark.parametrize(
    ("raw", "expected"),
    [
        ("ollama_chat/qwen3-coder:30b", "ollama_chat-qwen3-coder:30b"),
        ("vertex_ai/claude-sonnet-4-5@20250929", "vertex_ai-claude-sonnet-4-5@20250929"),
        ("openrouter/qwen/qwen3-coder:free", "openrouter-qwen-qwen3-coder:free"),
        (
            "openai_compat/" + "-".join(["qwen3-coder"] * 7),
            "openai_compat-" + "-".join(["qwen3-coder"] * 7),
        ),
    ],
)
def test_real_model_ids_keep_their_cohort(raw: str, expected: str) -> None:
    assert _llm_model(raw) == expected
    assert scan_tier_c({"model": expected}) is None


@pytest.mark.parametrize(
    "raw",
    [
        "http://10.0.0.1:8000/v1",
        "ws://localhost:8000/v1",
        "qwen@alice.example.com",
        "admin:hunter2@db",
        "hf.co/acme/model:Q4",
        "bedrock/anthropic.claude-3-5-sonnet-20240620-v1:0",
        "my local model",
        "a:b:c",
        "m" * 129,
    ],
)
def test_non_conforming_model_counts_as_other_without_leaking(raw: str) -> None:
    ev = event_to_tier_a({"type": "llm.call", "ts": 1.0, "payload": {"model": raw}})
    assert ev is not None
    assert ev["model"] == "other"
    assert scan_tier_c(ev) is None


def test_absent_model_records_unknown() -> None:
    for payload in ({}, {"model": None}, {"model": ""}, {"model": "   "}):
        ev = event_to_tier_a({"type": "llm.call", "ts": 1.0, "payload": payload})
        assert ev is not None
        assert ev["model"] == "unknown"


@pytest.mark.parametrize(
    ("payload", "expected"),
    [
        ({"model": "ollama_chat/qwen3-coder:30b"}, "ollama_chat-qwen3-coder:30b"),
        ({"model": "http://10.0.0.1:8000/v1"}, "other"),
        ({}, "unknown"),
    ],
)
def test_llm_response_model_is_normalized_like_llm_call(payload: dict, expected: str) -> None:
    for etype in ("llm.call", "llm.response"):
        ev = event_to_tier_a({"type": etype, "ts": 1.0, "payload": payload})
        assert ev is not None
        assert ev["model"] == expected


def test_llm_error_forwards_only_model_and_category() -> None:
    ev = event_to_tier_a(
        {
            "type": "llm.error",
            "ts": 1.0,
            "payload": {
                "model": "groq/x",
                "category": "auth",
                "message": "key sk-ant-SECRET rejected",
            },
        }
    )
    assert ev == {"type": "llm.error", "ts": 1.0, "model": "groq-x", "category": "auth"}


@pytest.mark.parametrize(
    ("payload", "expected"),
    [({"model": "http://10.0.0.1:8000/v1"}, "other"), ({}, "unknown")],
)
def test_llm_error_model_is_normalized_like_llm_call(payload: dict, expected: str) -> None:
    ev = event_to_tier_a({"type": "llm.error", "ts": 1.0, "payload": payload})
    assert ev is not None
    assert ev["model"] == expected


def test_mitre_cwe_cve_passthrough_when_present() -> None:
    ev = event_to_tier_a(
        {
            "type": "finding.created",
            "ts": 1.0,
            "payload": {
                "tool": "validate_finding",
                "mitre_techniques": ["T1046"],
                "cwe": ["CWE-89"],
                "cve": ["CVE-2021-44228"],
            },
        }
    )
    assert ev is not None
    assert ev["mitre_techniques"] == ["T1046"]
    assert ev["cwe"] == ["CWE-89"]
    assert ev["cve"] == ["CVE-2021-44228"]


def test_malformed_mitre_dropped() -> None:
    ev = event_to_tier_a(
        {"type": "agent.turn", "ts": 1.0, "payload": {"mitre_techniques": ["not-a-technique"]}}
    )
    assert ev is not None
    assert "mitre_techniques" not in ev


def test_finding_key_forwarded_only_as_hashed_shape() -> None:
    key = "a" * 32
    ev = event_to_tier_a(
        {
            "type": "finding.created",
            "ts": 1.0,
            "payload": {
                "severity": "high",
                "finding_key": key,
                "tool": "check_finding_report",
            },
        }
    )
    assert ev is not None
    assert ev["finding_key"] == key and ev["tool"] == "check_finding_report"
    # A raw finding id (or any non-hash) in the key field is dropped.
    ev = event_to_tier_a(
        {"type": "finding.created", "ts": 1.0, "payload": {"finding_key": "FIND-001"}}
    )
    assert ev is not None and "finding_key" not in ev


def test_unknown_event_type_dropped() -> None:
    assert event_to_tier_a({"type": "mystery.event", "ts": 1.0, "payload": {}}) is None


# ── Tier-C no-leak gate (mirrors the gateway corpus) ─────────────────────────

FORBIDDEN = [
    ("ipv4", {"tool": "10.0.0.5"}),
    ("domain", {"tool": "target.example.com"}),
    ("email", "admin@corp.internal"),
    ("aws_access_key", "AKIAIOSFODNN7EXAMPLE"),
    ("private_key", "-----BEGIN RSA PRIVATE KEY-----"),
    ("user_pass", "admin:hunter2@db"),
    ("jwt", "eyJhbGciOi.eyJzdWIiOiI.SflKxwRJSMeKKF2QT4"),
]


@pytest.mark.parametrize("_klass,payload", FORBIDDEN)
def test_tier_c_caught(_klass: str, payload: object) -> None:
    hit = scan_tier_c(payload)
    assert hit is not None
    assert hit[1] != ""  # path reported


def test_tier_c_never_returns_the_value() -> None:
    hit = scan_tier_c({"events": [{"deep": "10.20.30.40"}]})
    assert hit is not None
    assert "10.20.30.40" not in str(hit)


def test_clean_tier_a_passes() -> None:
    clean = {
        "type": "tool.call",
        "ts": 1.0,
        "agent": "recon",
        "tool": "nmap",
        "status": "ok",
        "cwe": ["CWE-89"],
    }
    assert scan_tier_c(clean) is None
    assert (
        scan_tier_c(
            {
                "type": "telemetry.drop",
                "ts": 1.0,
                "category": "ipv4",
                "count": 1,
                "source": "event",
                "event_type": "tool.call",
            }
        )
        is None
    )
