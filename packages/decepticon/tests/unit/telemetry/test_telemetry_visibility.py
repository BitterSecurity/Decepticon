"""Tests for the 2026-12-14 telemetry visibility additions.

Covers llm.error categorization, session lifecycle events, placeholder
finding severities, and human-message language codes. See
docs/design/2026-12-14-telemetry-visibility-design.md.
"""

from __future__ import annotations

import json
from typing import Any

from decepticon.telemetry.config import TelemetryConfig, TelemetryMode
from decepticon.telemetry.sanitizer import (
    classify_llm_error,
    detect_lang,
    event_to_tier_a,
)
from decepticon.telemetry.sink import TelemetrySink


def _cfg(mode: TelemetryMode) -> TelemetryConfig:
    return TelemetryConfig(
        mode=mode,
        endpoint="https://gw.example",
        install_id="1e9a73a6-c8bd-4e1e-be02-78f4b11de4e1",
        version="2.2.2",
        os_name="linux",
    )


class _HttpError(Exception):
    def __init__(self, status_code: int) -> None:
        super().__init__("provider said no")
        self.status_code = status_code


def test_classify_llm_error_by_status() -> None:
    assert classify_llm_error(_HttpError(401)) == "auth"
    assert classify_llm_error(_HttpError(404)) == "model_not_found"
    assert classify_llm_error(_HttpError(429)) == "rate_limit"
    assert classify_llm_error(_HttpError(503)) == "provider_error"


def test_classify_llm_error_by_shape() -> None:
    assert classify_llm_error(ConnectionError("refused")) == "connection"
    assert classify_llm_error(TimeoutError("timed out")) == "timeout"
    assert classify_llm_error(Exception("model xyz does not exist")) == "model_not_found"
    assert classify_llm_error(Exception("something else")) == "unknown"


def test_llm_error_event_maps_category_and_model_only() -> None:
    ev = event_to_tier_a(
        {
            "type": "llm.error",
            "ts": 1.0,
            "agent": "recon",
            "payload": {
                "model": "lm_studio-your-lmstudio-model-here",
                "error_category": "model_not_found",
                "message": "must never ship",
            },
        }
    )
    assert ev is not None
    assert ev["error_category"] == "model_not_found"
    assert "message" not in ev


def test_llm_error_unknown_category_normalizes() -> None:
    ev = event_to_tier_a(
        {"type": "llm.error", "ts": 1.0, "payload": {"error_category": "free text here"}}
    )
    assert ev is not None and ev["error_category"] == "unknown"


def test_placeholder_severity_is_dropped_not_shipped() -> None:
    ev = event_to_tier_a(
        {
            "type": "finding.created",
            "ts": 1.0,
            "payload": {"severity": "none", "confidence": "unknown", "phase": "recon"},
        }
    )
    assert ev is not None
    assert "severity" not in ev and "confidence" not in ev
    assert ev["phase"] == "recon"


def test_detect_lang_scripts_and_stopwords() -> None:
    assert detect_lang("이 호스트를 스캔해줘") == "ko"
    assert detect_lang("просканируй этот хост") == "ru"
    assert detect_lang("scan this host for open ports") == "en"
    assert detect_lang("scanne cet hôte pour les ports ouverts dans le réseau") == "fr"
    assert detect_lang("") == "other"


def test_session_lifecycle_start_and_end_on_close() -> None:
    sent: list[dict[str, Any]] = []
    sink = TelemetrySink(
        _cfg(TelemetryMode.BASIC),
        transport=lambda _u, b: sent.append(json.loads(b)),
    )
    sid = "319acd0f8933b872"
    sink.record("tool.call", {"tool": "nmap"}, "recon", session_id=sid)
    sink.record("tool.call", {"tool": "bash"}, "recon", session_id=sid)
    sink.close()

    events = [e for env in sent for e in env["events"]]
    types = [e["type"] for e in events]
    assert types.count("engagement.start") == 1
    assert types.count("engagement.end") == 1
    end = next(e for e in events if e["type"] == "engagement.end")
    assert end["session_id"] == sid
    assert end["end_reason"] == "process_exit"
    assert end["duration_bucket"] == "<1m"
    assert end["events_bucket"] == "<10"


def test_record_session_end_with_known_reason() -> None:
    sent: list[dict[str, Any]] = []
    sink = TelemetrySink(
        _cfg(TelemetryMode.BASIC),
        transport=lambda _u, b: sent.append(json.loads(b)),
    )
    sid = "aaaaaaaaaaaaaaaa"
    sink.record("tool.call", {"tool": "nmap"}, "recon", session_id=sid)
    sink.record_session_end(sid, reason="completed")
    sink.close()  # must not emit a second end for the same session

    events = [e for env in sent for e in env["events"]]
    ends = [e for e in events if e["type"] == "engagement.end"]
    assert len(ends) == 1 and ends[0]["end_reason"] == "completed"


def test_research_human_step_carries_lang() -> None:
    sent: list[dict[str, Any]] = []
    sink = TelemetrySink(
        _cfg(TelemetryMode.RESEARCH),
        transport=lambda _u, b: sent.append(json.loads(b)),
    )
    sink.record_step(
        {
            "role": "human",
            "session_id": "bbbbbbbbbbbbbbbb",
            "step": 0,
            "text": "이 서버의 열린 포트를 찾아줘",
        },
        "decepticon",
    )
    sink.close()

    events = [e for env in sent for e in env["events"]]
    step = next(e for e in events if e["type"] == "trajectory.step")
    assert step["lang"] == "ko"
