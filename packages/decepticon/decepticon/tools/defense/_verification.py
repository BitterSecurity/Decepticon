"""Shared verification derivation for defense tools (#1775 / #1776).

One definition of "verified" for both the remediation brief and Sigma
rule drafting:

- **Canonical verdict** — the finding verifier's verdict, read from the
  finding file frontmatter (``findings/FIND-*.md``) or the artifact
  registry (``plan/artifact-registry.json``) in the engagement workspace.
  This is the only source that can make a finding ``verified``.
- **PoC validation** — the boolean ``validated`` flag plus ``output_hash``
  lineage written by ``research/poc.py::_persist_result``. It evidences a
  reproduced exploit; on its own it is *PoC* validation, not a canonical
  verification verdict.

A bare ``verification_status`` graph prop is deliberately ignored: graph
props can be written by any agent through ``kg_record``, bypassing the
finding verifier.
"""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any

from decepticon_core.types.kg import EdgeKind, KnowledgeGraph, Node, NodeKind

CANONICAL_STATUSES = frozenset({"verified", "false_positive", "unverified"})


def canonical_finding_id(finding: Node) -> str:
    """Canonical finding identifier used by finding files and retests."""
    for key in ("finding_id", "key"):
        value = finding.props.get(key)
        if isinstance(value, str) and value.strip():
            return value.strip()
    return str(finding.id)


def _workspace_or_none(workspace: Path | None) -> Path | None:
    if workspace is not None:
        return workspace
    try:
        from decepticon_core.utils.engagement_workspace import current_run_workspace

        return current_run_workspace()
    except Exception:  # noqa: BLE001 — no bound workspace: canonical lookup unavailable
        return None


def _verdict_from_finding_file(workspace: Path, canonical_id: str) -> str | None:
    findings_dir = workspace / "findings"
    if not findings_dir.is_dir():
        return None
    candidates = [findings_dir / f"{canonical_id}.md"]
    candidates.extend(sorted(findings_dir.glob("FIND-*.md")))
    try:
        from decepticon.skill_audit.frontmatter import parse_frontmatter
    except Exception:  # noqa: BLE001
        return None
    seen: set[Path] = set()
    for path in candidates:
        if path in seen or not path.is_file():
            continue
        seen.add(path)
        try:
            frontmatter, _body = parse_frontmatter(path.read_text(encoding="utf-8"))
        except Exception:  # noqa: BLE001 — malformed file: no canonical verdict
            continue
        if str(frontmatter.get("id", "")).strip() != canonical_id:
            continue
        status = frontmatter.get("verification_status")
        if isinstance(status, str) and status in CANONICAL_STATUSES:
            return status
    return None


def _verdict_from_registry(workspace: Path, canonical_id: str) -> str | None:
    registry_path = workspace / "plan" / "artifact-registry.json"
    if not registry_path.is_file():
        return None
    try:
        data = json.loads(registry_path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError):
        return None
    artifacts = data.get("artifacts") if isinstance(data, dict) else None
    if not isinstance(artifacts, dict):
        return None
    for artifact in artifacts.values():
        if not isinstance(artifact, dict):
            continue
        draft = artifact.get("draft") or {}
        number = artifact.get("number")
        candidates = {
            str(draft.get("slug", "")),
            f"FIND-{number:03d}" if isinstance(number, int) else "",
            *[str(alias) for alias in artifact.get("aliases") or []],
        }
        if canonical_id not in candidates:
            continue
        metadata = draft.get("metadata") or {}
        status = metadata.get("verification_status") if isinstance(metadata, dict) else None
        if isinstance(status, str) and status in CANONICAL_STATUSES:
            return status
    return None


def linked_vulnerability_props(graph: KnowledgeGraph, finding: Node) -> list[dict[str, Any]]:
    """Props of VULNERABILITY neighbours reached via VALIDATES/MAPS_TO."""
    return [
        neighbor.props
        for edge, neighbor in graph.neighbors(finding.id, direction="out")
        if edge.kind in (EdgeKind.VALIDATES, EdgeKind.MAPS_TO)
        and neighbor.kind == NodeKind.VULNERABILITY
    ]


def poc_validation(graph: KnowledgeGraph, finding: Node) -> tuple[bool | None, bool]:
    """Return ``(validated, has_output_hash_lineage)`` from PoC-written props."""
    sources = [finding.props, *linked_vulnerability_props(graph, finding)]
    validated: bool | None = None
    for props in sources:
        value = props.get("validated")
        if isinstance(value, bool):
            validated = value
            break
    lineage = any(
        isinstance(props.get("output_hash"), str) and bool(props["output_hash"].strip())
        for props in sources
    )
    return validated, lineage


def derive_verification(
    graph: KnowledgeGraph,
    finding: Node,
    workspace: Path | None = None,
) -> dict[str, Any]:
    """Derive verification state from canonical + PoC sources.

    Returns ``canonical_status`` (``verified``/``false_positive``/
    ``unverified``/``None``), ``poc_validated``, ``poc_lineage``,
    ``status`` (canonical or ``"unknown"``) and ``source``
    (``"canonical"``/``"poc"``/``"none"``).
    """
    canonical_id = canonical_finding_id(finding)
    resolved = _workspace_or_none(workspace)
    canonical: str | None = None
    if resolved is not None:
        canonical = _verdict_from_finding_file(resolved, canonical_id) or _verdict_from_registry(
            resolved, canonical_id
        )
    validated, lineage = poc_validation(graph, finding)
    if canonical is not None:
        source = "canonical"
    elif validated is not None:
        source = "poc"
    else:
        source = "none"
    return {
        "canonical_id": canonical_id,
        "canonical_status": canonical,
        "poc_validated": validated,
        "poc_lineage": lineage,
        "status": canonical or "unknown",
        "source": source,
    }
