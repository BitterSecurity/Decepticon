"""Tests for decepticon.telemetry.exporter — batching + offline tolerance."""

from __future__ import annotations

import json
from typing import Any

from decepticon.telemetry import exporter as exporter_mod
from decepticon.telemetry.exporter import BatchExporter


def _envelope(events: list[dict[str, Any]]) -> dict[str, Any]:
    return {"schema_version": "1.0", "events": events}


def test_default_transport_sets_user_agent(monkeypatch) -> None:
    # The stdlib default UA is 403'd by Cloudflare in front of the gateway — the
    # request must carry a named User-Agent or every batch is silently dropped.
    captured: dict[str, Any] = {}

    class _Resp:
        status = 200

        def __enter__(self):
            return self

        def __exit__(self, *a):
            return False

    def fake_urlopen(req, timeout=0):
        captured["ua"] = req.get_header("User-agent")
        return _Resp()

    monkeypatch.setattr(exporter_mod.urllib.request, "urlopen", fake_urlopen)
    exporter_mod._http_post("https://gw.example", b"{}")
    assert captured["ua"] and "python-urllib" not in captured["ua"].lower()


def test_flushes_when_batch_full() -> None:
    sent: list[bytes] = []
    exp = BatchExporter(
        endpoint="https://gw.example",
        envelope=_envelope,
        batch_size=3,
        flush_interval_s=0,  # disable timer
        transport=lambda _url, body: sent.append(body),
    )
    exp.record({"type": "tool.call", "ts": 1})
    exp.record({"type": "tool.call", "ts": 2})
    assert sent == []  # not full yet
    exp.record({"type": "tool.call", "ts": 3})  # triggers flush
    assert len(sent) == 1
    payload = json.loads(sent[0])
    assert len(payload["events"]) == 3


def test_close_flushes_remainder() -> None:
    sent: list[bytes] = []
    exp = BatchExporter(
        endpoint="https://gw.example",
        envelope=_envelope,
        batch_size=100,
        flush_interval_s=0,
        transport=lambda _url, body: sent.append(body),
    )
    exp.record({"type": "llm.call", "ts": 1})
    exp.close()
    assert len(sent) == 1


def test_offline_failure_is_swallowed() -> None:
    def boom(_url: str, _body: bytes) -> None:
        raise OSError("network down")

    exp = BatchExporter(
        endpoint="https://gw.example",
        envelope=_envelope,
        batch_size=1,
        flush_interval_s=0,
        transport=boom,
    )
    # Must not raise even though transport always fails.
    exp.record({"type": "tool.call", "ts": 1})
    exp.close()


def test_bounded_queue_drops_oldest() -> None:
    sent: list[bytes] = []
    exp = BatchExporter(
        endpoint="https://gw.example",
        envelope=_envelope,
        batch_size=10_000,
        flush_interval_s=0,
        max_queue=5,
        transport=lambda _url, body: sent.append(body),
    )
    for i in range(8):
        exp.record({"type": "tool.call", "ts": i})
    exp.close()
    payload = json.loads(sent[0])
    # only the last 5 survive the bounded buffer
    assert [e["ts"] for e in payload["events"]] == [3, 4, 5, 6, 7]
    assert exp.loss_counts() == {"queue": 3}


def test_transport_loss_is_local_and_redacted(caplog) -> None:
    import logging
    from email.message import Message
    from urllib.error import HTTPError

    errors = iter(
        [
            HTTPError("https://private.invalid", 413, "private reason", Message(), None),
            HTTPError("https://private.invalid", 502, "private reason", Message(), None),
            OSError("private endpoint"),
        ]
    )
    attempts = []

    def reject(_url: str, _body: bytes) -> None:
        attempts.append(1)
        raise next(errors)

    exp = BatchExporter(
        endpoint="https://private.invalid",
        envelope=_envelope,
        batch_size=2,
        flush_interval_s=0,
        transport=reject,
    )
    with caplog.at_level(logging.DEBUG, logger=exporter_mod.__name__):
        for i in range(5):
            exp.record({"private body": i})
        exp.close()
    assert "private" not in caplog.text
    assert len(attempts) == 3
    assert exp.loss_counts() == {"http_4xx": 2, "http_5xx": 2, "transport": 1}
    exp.loss_counts().clear()
    assert exp.loss_counts()["transport"] == 1


def test_encoding_failure_does_not_poison_next_flush() -> None:
    sent: list[bytes] = []
    exp = BatchExporter(
        endpoint="https://gw.example",
        envelope=_envelope,
        batch_size=1,
        flush_interval_s=0,
        transport=lambda _, body: sent.append(body),
    )
    exp.record({"bad": object()})
    exp.record({"ok": True})
    exp.close()
    assert exp.loss_counts() == {"encoding": 1}
    assert [json.loads(body) for body in sent] == [_envelope([{"ok": True}])]
