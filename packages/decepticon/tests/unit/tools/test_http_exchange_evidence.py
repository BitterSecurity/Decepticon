"""HTTP exchange evidence capture, immutable digests, and quote verification."""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from decepticon.tools.evidence.exchange import (
    attach_finding_evidence,
    capture_http_exchange,
    get_http_exchange,
    list_http_exchanges,
    verify_finding_evidence,
)

from ._run_workspace import bind_run_workspace


def _json(raw: str) -> dict:
    return json.loads(raw)


def _capture(**overrides: object) -> dict:
    payload: dict[str, object] = {
        "url": "https://api.example.com/orders/1",
        "method": "GET",
        "response_status": 200,
        "response_body": '{"owner":"victim","order":42}',
        "finding_id": "FIND-001",
    }
    payload.update(overrides)
    return _json(capture_http_exchange.invoke(payload))


def test_capture_round_trip_and_list(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    bind_run_workspace(monkeypatch, tmp_path)
    result = _capture(exchange_id="x-100")
    assert result["captured"] is True
    assert result["finding"]["attached"] is True
    record = result["exchange"]
    assert record["id"] == "x-100"
    assert len(record["request_sha256"]) == 64
    assert len(record["response_sha256"]) == 64
    fetched = _json(get_http_exchange.invoke({"exchange_id": "x-100"}))
    assert fetched["exchange"]["response_body"] == '{"owner":"victim","order":42}'
    listed = _json(list_http_exchanges.invoke({"host": "api.example.com"}))
    assert listed["total"] == 1
    assert listed["exchanges"][0]["id"] == "x-100"
    assert "response_body" not in listed["exchanges"][0]


def test_duplicate_exchange_id_is_rejected(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    bind_run_workspace(monkeypatch, tmp_path)
    assert _capture(exchange_id="x-dup")["captured"] is True
    duplicate = _capture(exchange_id="x-dup")
    assert duplicate["error"] == "exchange already exists: x-dup"


def test_verify_quotes_fails_closed_for_wrong_quote(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    bind_run_workspace(monkeypatch, tmp_path)
    _capture(exchange_id="x-200")
    verified = _json(
        verify_finding_evidence.invoke({"finding_id": "FIND-001", "quotes": '"owner":"victim"'})
    )
    assert verified["verified"] is True
    failed = _json(
        verify_finding_evidence.invoke(
            {"finding_id": "FIND-001", "quotes": "owner is definitely victim"}
        )
    )
    assert failed["verified"] is False
    assert failed["missing_quotes"] == ["owner is definitely victim"]


def test_tampered_exchange_fails_verification(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    bind_run_workspace(monkeypatch, tmp_path)
    _capture(exchange_id="x-300")
    path = tmp_path / "evidence" / "exchanges" / "x-300.json"
    record = json.loads(path.read_text(encoding="utf-8"))
    record["response_body"] = '{"owner":"admin"}'
    path.write_text(json.dumps(record), encoding="utf-8")
    result = _json(
        verify_finding_evidence.invoke({"finding_id": "FIND-001", "quotes": '{"owner":"admin"}'})
    )
    assert result["verified"] is False
    assert result["tampered_exchanges"] == ["x-300"]


def test_attach_rejects_missing_exchange(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    bind_run_workspace(monkeypatch, tmp_path)
    result = _json(
        attach_finding_evidence.invoke({"finding_id": "FIND-002", "exchange_ids": "x-missing"})
    )
    assert "exchange not found" in result["error"]
