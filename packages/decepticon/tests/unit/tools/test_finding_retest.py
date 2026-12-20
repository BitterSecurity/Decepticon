"""Finding retest lifecycle: required controls, history, and status."""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from decepticon.tools.reporting.retest import (
    get_finding_retest_status,
    list_finding_retests,
    record_finding_retest,
)

from ._run_workspace import bind_run_workspace


def _json(raw: str) -> dict:
    return json.loads(raw)


def _base(**overrides: object) -> dict:
    payload: dict[str, object] = {
        "finding_id": "FIND-001",
        "verdict": "reproduced",
        "summary": "The injection still executes",
        "evidence": "request/response pair",
        "negative_control": "benign input returns 200",
    }
    payload.update(overrides)
    return payload


def test_reproduced_requires_negative_control(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    bind_run_workspace(monkeypatch, tmp_path)
    rejected = _json(record_finding_retest.invoke(_base(negative_control="")))
    assert "negative_control is required" in rejected["error"]


def test_fixed_requires_control_and_comparable_environment(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    bind_run_workspace(monkeypatch, tmp_path)
    no_env = _json(record_finding_retest.invoke(_base(verdict="fixed")))
    assert "environment_comparable must be true" in no_env["error"]
    recorded = _json(
        record_finding_retest.invoke(_base(verdict="fixed", environment_comparable=True))
    )
    assert recorded["recorded"] is True
    assert recorded["status"] == "fixed"
    assert recorded["auto_mark_fixed"] is True
    status = _json(get_finding_retest_status.invoke({"finding_id": "FIND-001"}))
    assert status["status"] == "fixed"
    assert status["retest_count"] == 1
    assert status["history"][0]["verdict"] == "fixed"


def test_history_is_append_only_and_list_returns_findings(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    bind_run_workspace(monkeypatch, tmp_path)
    record_finding_retest.invoke(_base())
    record_finding_retest.invoke(
        _base(verdict="inconclusive", summary="could not reproduce after restart")
    )
    status = _json(get_finding_retest_status.invoke({"finding_id": "FIND-001"}))
    assert status["retest_count"] == 2
    assert status["status"] == "inconclusive"
    assert [row["verdict"] for row in status["history"]] == ["reproduced", "inconclusive"]
    listed = _json(list_finding_retests.invoke({}))
    assert listed["total"] == 1
    assert listed["findings"][0]["finding_id"] == "FIND-001"


def test_unresolved_evidence_id_is_rejected(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    bind_run_workspace(monkeypatch, tmp_path)
    missing = _json(record_finding_retest.invoke(_base(evidence_ids="x-does-not-exist")))
    assert "referenced evidence does not exist" in missing["error"]
    exchanges = tmp_path / "evidence" / "exchanges"
    exchanges.mkdir(parents=True)
    (exchanges / "x-1.json").write_text(
        json.dumps({"id": "x-1", "url": "https://example.com"}), encoding="utf-8"
    )
    accepted = _json(record_finding_retest.invoke(_base(evidence_ids="x-1")))
    assert accepted["recorded"] is True
    assert accepted["retest"]["evidence_ids"] == ["x-1"]
