"""Coverage ledger — tracks what was tested and the outcome.

Records per-surface × risk_area entries with outcomes (reported, no_issue_found,
ruled_out, not_applicable, needs_follow_up). Evidence required for non-clean
outcomes. Persisted to workspace/coverage.json atomically.

This enables compliance-grade reporting: proving not just what was found,
but what was checked and found clean.
"""

from __future__ import annotations

import hashlib
import json
import os
import threading
import time
import uuid
from enum import StrEnum
from pathlib import Path
from typing import Any

from langchain_core.tools import tool


def _json(data: Any) -> str:
    return json.dumps(data, indent=2, default=str, ensure_ascii=False)


class CoverageOutcome(StrEnum):
    REPORTED = "reported"
    NO_ISSUE_FOUND = "no_issue_found"
    RULED_OUT = "ruled_out"
    NOT_APPLICABLE = "not_applicable"
    NEEDS_FOLLOW_UP = "needs_follow_up"


# Outcomes requiring evidence explanation
_EVIDENCE_REQUIRED = {
    CoverageOutcome.RULED_OUT,
    CoverageOutcome.NOT_APPLICABLE,
    CoverageOutcome.NEEDS_FOLLOW_UP,
}


def _workspace() -> Path:
    return Path(os.environ.get("DECEPTICON_WORKSPACE_PATH", "/workspace"))


def _coverage_path() -> Path:
    return _workspace() / "coverage.json"


_lock = threading.Lock()


def _default_document() -> dict:
    return {
        "entries": [],
        "frontier": {"cells": {}},
        "metadata": {"created_at": time.time()},
    }


def _normalize_document(data: dict) -> dict:
    data.setdefault("entries", [])
    data.setdefault("metadata", {"created_at": time.time()})
    frontier = data.get("frontier")
    if not isinstance(frontier, dict):
        frontier = {"cells": {}}
        data["frontier"] = frontier
    if not isinstance(frontier.get("cells"), dict):
        frontier["cells"] = {}
    return data


def _load_coverage() -> dict:
    p = _coverage_path()
    if p.exists():
        try:
            loaded = json.loads(p.read_text("utf-8"))
            if isinstance(loaded, dict):
                return _normalize_document(loaded)
        except (OSError, json.JSONDecodeError):
            pass
    return _default_document()


def _save_coverage(data: dict) -> None:
    p = _coverage_path()
    p.parent.mkdir(parents=True, exist_ok=True)
    tmp = p.with_suffix(".tmp")
    tmp.write_text(json.dumps(data, indent=2, default=str), "utf-8")
    tmp.replace(p)


_FRONTIER_STATES = {
    "reported": "vulnerable",
    "no_issue_found": "verified_clean",
    "ruled_out": "verified_clean",
    "not_applicable": "waived",
    "needs_follow_up": "running",
}


def _cell_id(surface: str, risk_area: str, vector: str = "", actor: str = "") -> str:
    digest = hashlib.sha1(
        "\x00".join(part.strip().lower() for part in (surface, risk_area, vector, actor)).encode(
            "utf-8"
        )
    ).hexdigest()
    return f"cell:{digest[:20]}"


def _sync_frontier(data: dict, entry: dict) -> dict:
    cell_id = _cell_id(
        entry.get("surface", ""),
        entry.get("risk_area", ""),
        entry.get("vector", ""),
        entry.get("actor", ""),
    )
    cell = {
        "id": cell_id,
        "surface": entry["surface"],
        "risk_area": entry["risk_area"],
        "vector": entry.get("vector", ""),
        "actor": entry.get("actor", ""),
        "state": _FRONTIER_STATES.get(entry.get("outcome", ""), "untested"),
        "entry_id": entry["id"],
        "evidence": entry.get("evidence", ""),
        "waiver": None,
        "updated_at": time.time(),
    }
    data["frontier"]["cells"][cell_id] = cell
    return cell


def _open_frontier_cells(data: dict) -> list[dict]:
    return [
        cell
        for cell in data.get("frontier", {}).get("cells", {}).values()
        if isinstance(cell, dict) and cell.get("state", "untested") in {"untested", "running"}
    ]


@tool
def record_coverage(
    surface: str,
    risk_area: str,
    outcome: str,
    evidence: str = "",
    agent_name: str = "",
    vector: str = "",
    actor: str = "",
) -> str:
    """Record a coverage entry for a tested surface and risk area.

    WHEN TO USE: After testing a specific attack surface for a specific
    vulnerability class, record the outcome — whether you found something,
    ruled it out, or need follow-up. This builds the coverage map showing
    what was actually tested.

    Args:
        surface: The attack surface tested (e.g. "POST /api/users", "login form", "S3 bucket")
        risk_area: The vulnerability class tested (e.g. "sql_injection", "idor", "xss", "ssrf")
        outcome: One of: reported, no_issue_found, ruled_out, not_applicable, needs_follow_up
        evidence: Required for ruled_out/not_applicable/needs_follow_up — explain why.
        agent_name: The agent recording this (auto-detected if empty)
    """
    try:
        outcome_enum = CoverageOutcome(outcome)
    except ValueError:
        return _json(
            {"error": f"invalid outcome: {outcome!r}", "valid": [o.value for o in CoverageOutcome]}
        )

    if outcome_enum in _EVIDENCE_REQUIRED and not evidence.strip():
        return _json(
            {
                "error": f"evidence required for outcome '{outcome}'",
                "hint": "Explain why this was ruled out or needs follow-up",
            }
        )

    with _lock:
        data = _load_coverage()
        # Check for duplicates
        for entry in data["entries"]:
            if entry["surface"] == surface and entry["risk_area"] == risk_area:
                return _json(
                    {
                        "error": "duplicate",
                        "hint": f"Use update_coverage with entry_id={entry['id']}",
                        "existing": entry,
                    }
                )

        entry = {
            "id": str(uuid.uuid4())[:8],
            "surface": surface,
            "risk_area": risk_area,
            "vector": vector,
            "actor": actor,
            "outcome": outcome,
            "evidence": evidence,
            "agent": agent_name,
            "recorded_at": time.time(),
            "history": [],
        }
        data["entries"].append(entry)
        cell = _sync_frontier(data, entry)
        data["metadata"]["last_updated"] = time.time()
        _save_coverage(data)

    return _json({"recorded": True, "entry": entry, "frontier_cell": cell})


@tool
def update_coverage(entry_id: str, outcome: str, evidence: str = "") -> str:
    """Update an existing coverage entry with a new outcome.

    WHEN TO USE: When revisiting a previously tested surface/risk_area
    with new information (e.g. ruled_out → reported after finding a vuln).

    Args:
        entry_id: The coverage entry ID from record_coverage or list_coverage
        outcome: New outcome
        evidence: Required for non-clean outcomes
    """
    try:
        outcome_enum = CoverageOutcome(outcome)
    except ValueError:
        return _json({"error": f"invalid outcome: {outcome!r}"})

    if outcome_enum in _EVIDENCE_REQUIRED and not evidence.strip():
        return _json({"error": f"evidence required for outcome '{outcome}'"})

    with _lock:
        data = _load_coverage()
        for entry in data["entries"]:
            if entry["id"] == entry_id:
                entry["history"].append(
                    {
                        "previous_outcome": entry["outcome"],
                        "previous_evidence": entry.get("evidence", ""),
                        "superseded_at": time.time(),
                    }
                )
                entry["outcome"] = outcome
                entry["evidence"] = evidence
                entry["updated_at"] = time.time()
                cell = _sync_frontier(data, entry)
                _save_coverage(data)
                return _json({"updated": True, "entry": entry, "frontier_cell": cell})
        return _json({"error": f"entry not found: {entry_id}"})


@tool
def list_coverage(outcome: str = "", surface: str = "", risk_area: str = "") -> str:
    """List coverage entries with optional filtering.

    WHEN TO USE: To review what has been tested, find gaps, or check if
    a surface/risk_area has already been covered.

    Args:
        outcome: Filter by outcome (e.g. "needs_follow_up")
        surface: Filter by surface substring
        risk_area: Filter by risk area substring
    """
    data = _load_coverage()
    entries = data.get("entries", [])

    if outcome:
        entries = [e for e in entries if e["outcome"] == outcome]
    if surface:
        entries = [e for e in entries if surface.lower() in e["surface"].lower()]
    if risk_area:
        entries = [e for e in entries if risk_area.lower() in e["risk_area"].lower()]

    outcome_counts = {}
    for e in data.get("entries", []):
        o = e["outcome"]
        outcome_counts[o] = outcome_counts.get(o, 0) + 1

    return _json(
        {
            "total": len(entries),
            "outcome_counts": outcome_counts,
            "entries": [
                {
                    "id": e["id"],
                    "surface": e["surface"],
                    "risk_area": e["risk_area"],
                    "outcome": e["outcome"],
                    "agent": e.get("agent", ""),
                }
                for e in entries
            ],
        }
    )


@tool
def coverage_gaps(skills_json: str = "[]") -> str:
    """Detect coverage gaps — risk areas that were assigned but never tested.

    WHEN TO USE: Before finishing an engagement, check what was missed.

    Args:
        skills_json: JSON array of skill/risk_area names that were assigned
    """
    data = _load_coverage()
    covered_areas = {e["risk_area"] for e in data.get("entries", [])}

    try:
        assigned = json.loads(skills_json) if skills_json.strip() else []
    except json.JSONDecodeError:
        assigned = []

    gaps = [s for s in assigned if s not in covered_areas]
    follow_ups = [e for e in data.get("entries", []) if e["outcome"] == "needs_follow_up"]

    return _json(
        {
            "total_covered": len(covered_areas),
            "assigned_skills": len(assigned),
            "gaps": gaps,
            "gap_count": len(gaps),
            "needs_follow_up": [
                {"id": e["id"], "surface": e["surface"], "risk_area": e["risk_area"]}
                for e in follow_ups
            ],
        }
    )


@tool
def seed_coverage_frontier(cells_json: str, replace: bool = False) -> str:
    """Seed surface × risk_area frontier cells that must be closed or waived.

    WHEN TO USE: At engagement start after mapping scope and assigned risk
    areas, so completion is judged by untested cells rather than finding count.

    Args:
        cells_json: JSON array of objects with surface, risk_area and optional vector/actor.
        replace: Explicitly overwrite an existing seeded cell with an untested cell.
    """
    try:
        raw_cells = json.loads(cells_json)
    except json.JSONDecodeError as exc:
        return _json({"error": f"cells_json must be a JSON array: {exc}"})
    if not isinstance(raw_cells, list):
        return _json({"error": "cells_json must be a JSON array"})
    if not raw_cells:
        return _json({"error": "at least one frontier cell is required"})
    seeds: list[dict[str, str]] = []
    for index, raw in enumerate(raw_cells):
        if not isinstance(raw, dict):
            return _json({"error": f"cell {index} must be an object"})
        surface = str(raw.get("surface", "")).strip()
        risk_area = str(raw.get("risk_area", "")).strip()
        if not surface or not risk_area:
            return _json({"error": f"cell {index} requires surface and risk_area"})
        seeds.append(
            {
                "surface": surface,
                "risk_area": risk_area,
                "vector": str(raw.get("vector", "")).strip(),
                "actor": str(raw.get("actor", "")).strip(),
            }
        )
    with _lock:
        data = _load_coverage()
        cells = data["frontier"]["cells"]
        conflicts = [
            seed
            for seed in seeds
            if _cell_id(seed["surface"], seed["risk_area"], seed["vector"], seed["actor"]) in cells
        ]
        if conflicts and not replace:
            return _json(
                {
                    "error": "frontier cell already exists",
                    "hint": "Pass replace=true to reset existing seeded cells explicitly.",
                    "conflicts": [
                        _cell_id(seed["surface"], seed["risk_area"], seed["vector"], seed["actor"])
                        for seed in conflicts
                    ],
                }
            )
        seeded = []
        for seed in seeds:
            cell_id = _cell_id(seed["surface"], seed["risk_area"], seed["vector"], seed["actor"])
            cell = {
                "id": cell_id,
                "surface": seed["surface"],
                "risk_area": seed["risk_area"],
                "vector": seed["vector"],
                "actor": seed["actor"],
                "state": "untested",
                "entry_id": None,
                "evidence": "",
                "waiver": None,
                "updated_at": time.time(),
            }
            cells[cell_id] = cell
            seeded.append(cell)
        data["metadata"]["last_updated"] = time.time()
        _save_coverage(data)
    return _json({"seeded": len(seeded), "cells": seeded, "total": len(cells)})


@tool
def waive_coverage_cell(cell_id: str, reason: str, operator: str = "operator") -> str:
    """Waive one open frontier cell with an auditable reason and operator."""
    if not reason.strip():
        return _json({"error": "reason is required"})
    with _lock:
        data = _load_coverage()
        cell = data["frontier"]["cells"].get(cell_id)
        if not isinstance(cell, dict):
            return _json({"error": f"frontier cell not found: {cell_id}"})
        if cell.get("state") not in {"untested", "running", "waived"}:
            return _json(
                {
                    "error": f"only untested or running cells can be waived (state={cell.get('state')})"
                }
            )
        waiver = {
            "reason": reason.strip(),
            "operator": operator.strip() or "operator",
            "waived_at": time.time(),
        }
        cell["state"] = "waived"
        cell["waiver"] = waiver
        cell["updated_at"] = time.time()
        data["metadata"]["last_updated"] = time.time()
        _save_coverage(data)
        waivers_path = _workspace() / "coverage-waivers.jsonl"
        waivers_path.parent.mkdir(parents=True, exist_ok=True)
        with waivers_path.open("a", encoding="utf-8") as fh:
            fh.write(
                json.dumps(
                    {
                        "cell_id": cell_id,
                        **waiver,
                        "surface": cell.get("surface"),
                        "risk_area": cell.get("risk_area"),
                    },
                    default=str,
                )
                + "\n"
            )
    return _json({"waived": True, "cell": cell})


@tool
def coverage_summary() -> str:
    """Summarize recorded outcomes and open frontier cells before finishing."""
    data = _load_coverage()
    state_counts: dict[str, int] = {}
    for cell in data["frontier"]["cells"].values():
        state = cell.get("state", "untested") if isinstance(cell, dict) else "untested"
        state_counts[state] = state_counts.get(state, 0) + 1
    open_cells = _open_frontier_cells(data)
    outcome_counts: dict[str, int] = {}
    for entry in data.get("entries", []):
        outcome = entry.get("outcome", "unknown")
        outcome_counts[outcome] = outcome_counts.get(outcome, 0) + 1
    return _json(
        {
            "entries": len(data.get("entries", [])),
            "outcome_counts": outcome_counts,
            "frontier": {
                "total": sum(state_counts.values()),
                "state_counts": state_counts,
                "open": len(open_cells),
                "open_cells": open_cells,
            },
            "blocking": bool(open_cells),
        }
    )


COVERAGE_TOOLS = [
    record_coverage,
    update_coverage,
    list_coverage,
    coverage_gaps,
    seed_coverage_frontier,
    waive_coverage_cell,
    coverage_summary,
]
