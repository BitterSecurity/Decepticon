"""Finding retest lifecycle: reproduced, fixed, or inconclusive.

A failed request never proves a finding fixed. A ``fixed`` verdict requires a
comparable environment, a working negative control, and evidence. Retests are
append-only per finding so original evidence and reports stay preserved.
"""

from __future__ import annotations

import json
import re
import threading
import time
import uuid
from pathlib import Path
from typing import Any

from langchain_core.tools import tool

from decepticon_core.utils.engagement_workspace import current_run_workspace

_SAFE_ID = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,79}$")
_VERDICTS = {"reproduced", "fixed", "inconclusive"}
_LOCK = threading.Lock()


def _json(data: Any) -> str:
    return json.dumps(data, indent=2, default=str, ensure_ascii=False)


def _workspace() -> Path:
    return current_run_workspace()


def _retest_dir() -> Path:
    return _workspace() / "findings" / "retests"


def _ledger_path() -> Path:
    return _workspace() / "findings" / "retests.jsonl"


def _safe_id(value: str, label: str) -> str:
    value = value.strip()
    if not _SAFE_ID.match(value):
        raise ValueError(f"{label} must be a canonical identifier")
    return value


def _finding_path(finding_id: str) -> Path:
    return _retest_dir() / f"{_safe_id(finding_id, 'finding_id')}.json"


def _evidence_exists(exchange_id: str) -> bool:
    exchange_id = _safe_id(exchange_id, "evidence_id")
    path = _workspace() / "evidence" / "exchanges" / f"{exchange_id}.json"
    if not path.is_file() or path.is_symlink():
        return False
    try:
        record = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError):
        return False
    return isinstance(record, dict) and record.get("id") == exchange_id


def _write_document(path: Path, document: dict[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(f".{path.name}.{uuid.uuid4().hex}.tmp")
    tmp.write_text(json.dumps(document, indent=2, default=str), encoding="utf-8")
    tmp.replace(path)


def _append_ledger(record: dict[str, Any]) -> None:
    ledger = _ledger_path()
    ledger.parent.mkdir(parents=True, exist_ok=True)
    with ledger.open("a", encoding="utf-8") as fh:
        fh.write(json.dumps(record, default=str) + "\n")


@tool
def record_finding_retest(
    finding_id: str,
    verdict: str,
    summary: str,
    evidence: str,
    negative_control: str = "",
    environment_comparable: bool = False,
    evidence_ids: str = "",
    preconditions: str = "",
    tested_by: str = "retester",
) -> str:
    """Record a reproduced/fixed/inconclusive retest with mandatory controls.

    ``fixed`` requires a comparable environment and a working negative
    control; ``reproduced`` also requires the control. Original finding
    evidence is never modified, and every retest appends to its history.
    """
    try:
        finding_id = _safe_id(finding_id, "finding_id")
        verdict = verdict.strip().lower()
        if verdict not in _VERDICTS:
            raise ValueError(
                f"invalid verdict: {verdict:?} (valid: {', '.join(sorted(_VERDICTS))})"
            )
        summary = summary.strip()
        evidence = evidence.strip()
        if not summary:
            raise ValueError("summary is required")
        if not evidence:
            raise ValueError("evidence is required")
        if verdict in {"reproduced", "fixed"} and not negative_control.strip():
            raise ValueError(f"negative_control is required for a {verdict} verdict")
        if verdict == "fixed" and not environment_comparable:
            raise ValueError(
                "environment_comparable must be true before a finding can be marked fixed"
            )
        ids = [item.strip() for item in evidence_ids.split(",") if item.strip()]
        for exchange_id in ids:
            if not _evidence_exists(exchange_id):
                raise ValueError(f"referenced evidence does not exist: {exchange_id}")
        preconditions_list = [item.strip() for item in preconditions.split(",") if item.strip()]
        record: dict[str, Any] = {
            "id": f"retest-{uuid.uuid4().hex[:12]}",
            "finding_id": finding_id,
            "verdict": verdict,
            "summary": summary,
            "evidence": evidence,
            "negative_control": negative_control.strip(),
            "environment_comparable": bool(environment_comparable),
            "evidence_ids": ids,
            "preconditions": preconditions_list,
            "tested_by": tested_by.strip() or "retester",
            "tested_at": time.time(),
        }
        path = _finding_path(finding_id)
        with _LOCK:
            document = {
                "finding_id": finding_id,
                "retests": [],
                "updated_at": time.time(),
            }
            if path.is_file():
                try:
                    existing = json.loads(path.read_text(encoding="utf-8"))
                    if isinstance(existing, dict) and isinstance(existing.get("retests"), list):
                        document = existing
                except (OSError, json.JSONDecodeError) as exc:
                    raise ValueError(f"existing retest history is unreadable: {exc}") from exc
            document["retests"].append(record)
            document["latest"] = record
            document["updated_at"] = time.time()
            _write_document(path, document)
            _append_ledger(record)
        return _json(
            {
                "recorded": True,
                "retest": record,
                "finding_id": finding_id,
                "status": verdict,
                "auto_mark_fixed": verdict == "fixed",
            }
        )
    except (OSError, ValueError) as exc:
        return _json({"error": str(exc)})


@tool
def get_finding_retest_status(finding_id: str) -> str:
    """Read the latest retest verdict and full history for a finding."""
    try:
        finding_id = _safe_id(finding_id, "finding_id")
        path = _finding_path(finding_id)
        if not path.is_file():
            return _json(
                {
                    "finding_id": finding_id,
                    "status": "not_retested",
                    "latest": None,
                    "retest_count": 0,
                    "history": [],
                }
            )
        document = json.loads(path.read_text(encoding="utf-8"))
        retests = document.get("retests", [])
        latest = retests[-1] if retests else None
        return _json(
            {
                "finding_id": finding_id,
                "status": latest.get("verdict") if isinstance(latest, dict) else "not_retested",
                "latest": latest,
                "retest_count": len(retests),
                "history": retests,
            }
        )
    except (OSError, ValueError, json.JSONDecodeError) as exc:
        return _json({"error": str(exc)})


@tool
def list_finding_retests(finding_id: str = "") -> str:
    """List retest histories for one finding or every recorded finding."""
    try:
        if finding_id.strip():
            finding_id = _safe_id(finding_id, "finding_id")
            path = _finding_path(finding_id)
            if not path.is_file():
                return _json({"finding_id": finding_id, "retests": []})
            return _json(json.loads(path.read_text(encoding="utf-8")))
        directory = _retest_dir()
        findings: list[dict[str, Any]] = []
        if directory.is_dir():
            for path in sorted(directory.glob("*.json")):
                if path.is_symlink() or not path.is_file():
                    continue
                try:
                    document = json.loads(path.read_text(encoding="utf-8"))
                except (OSError, json.JSONDecodeError):
                    continue
                if isinstance(document, dict):
                    findings.append(document)
        return _json({"findings": findings, "total": len(findings)})
    except (OSError, ValueError) as exc:
        return _json({"error": str(exc)})


RETEST_TOOLS = [record_finding_retest, get_finding_retest_status, list_finding_retests]
