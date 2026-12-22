"""Coverage frontier seeding, waivers, and finish-gate blocking."""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from decepticon.tools.orchestration.finish_gate import finish_engagement
from decepticon.tools.research.coverage_ledger import (
    coverage_summary,
    record_coverage,
    seed_coverage_frontier,
    waive_coverage_cell,
)


def _json(raw: str) -> dict:
    return json.loads(raw)


def _finish() -> dict:
    raw = finish_engagement.invoke(
        {
            "executive_summary": "Synthetic fixture only.",
            "methodology": "No network calls.",
            "technical_analysis": "Coverage frontier fixture.",
            "recommendations": "Close or waive open cells.",
            "attack_chaining_considered": True,
            "attack_chaining_notes": "No findings exist in this fixture.",
        }
    )
    return json.loads(raw)


def test_seed_requires_explicit_replace_for_existing_cell(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("DECEPTICON_WORKSPACE_PATH", str(tmp_path))
    cells = json.dumps([{"surface": "/login", "risk_area": "authz"}])
    first = _json(seed_coverage_frontier.invoke({"cells_json": cells}))
    assert first["seeded"] == 1
    second = _json(seed_coverage_frontier.invoke({"cells_json": cells}))
    assert second["error"] == "frontier cell already exists"
    replaced = _json(seed_coverage_frontier.invoke({"cells_json": cells, "replace": True}))
    assert replaced["seeded"] == 1


def test_record_coverage_closes_frontier_cell(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("DECEPTICON_WORKSPACE_PATH", str(tmp_path))
    seed_coverage_frontier.invoke(
        {"cells_json": json.dumps([{"surface": "/login", "risk_area": "authz"}])}
    )
    before = _json(coverage_summary.invoke({}))
    assert before["frontier"]["open"] == 1
    assert before["blocking"] is True

    recorded = _json(
        record_coverage.invoke(
            {
                "surface": "/login",
                "risk_area": "authz",
                "outcome": "no_issue_found",
                "evidence": "negative authz test returned 403",
            }
        )
    )
    assert recorded["recorded"] is True
    assert recorded["frontier_cell"]["state"] == "verified_clean"
    after = _json(coverage_summary.invoke({}))
    assert after["frontier"]["open"] == 0
    assert after["blocking"] is False


def test_waive_cell_requires_reason_and_audits(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("DECEPTICON_WORKSPACE_PATH", str(tmp_path))
    seeded = _json(
        seed_coverage_frontier.invoke(
            {"cells_json": json.dumps([{"surface": "/api/export", "risk_area": "ssrf"}])}
        )
    )
    cell_id = seeded["cells"][0]["id"]
    missing = _json(waive_coverage_cell.invoke({"cell_id": cell_id, "reason": ""}))
    assert missing["error"] == "reason is required"
    waived = _json(
        waive_coverage_cell.invoke(
            {"cell_id": cell_id, "reason": "out of approved window", "operator": "tester"}
        )
    )
    assert waived["waived"] is True
    assert waived["cell"]["state"] == "waived"
    audit = tmp_path / "coverage-waivers.jsonl"
    record = json.loads(audit.read_text(encoding="utf-8").splitlines()[0])
    assert record["cell_id"] == cell_id
    assert record["operator"] == "tester"


def test_finish_gate_blocks_open_frontier_until_closed_or_waived(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("DECEPTICON_WORKSPACE_PATH", str(tmp_path))
    seeded = _json(
        seed_coverage_frontier.invoke(
            {"cells_json": json.dumps([{"surface": "/orders", "risk_area": "idor"}])}
        )
    )
    blocked = _finish()
    assert blocked["error"] == "coverage frontier has open cells"
    assert blocked["open_frontier"][0]["surface"] == "/orders"
    assert not (tmp_path / "final_report.json").exists()

    cell_id = seeded["cells"][0]["id"]
    waive_coverage_cell.invoke({"cell_id": cell_id, "reason": "out of scope for this run"})
    finished = _finish()
    assert finished["finished"] is True
    assert finished["open_frontier_remaining"] == 0
