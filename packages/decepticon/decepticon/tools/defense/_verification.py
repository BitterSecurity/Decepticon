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

``_persist_result`` keys FINDING nodes as ``finding::{output_hash}``.
Canonical files and retests use ``FIND-*`` ids, so lookup resolves that
graph key through the workspace before reading a verdict.
"""

from __future__ import annotations

import json
import re
from pathlib import Path
from typing import Any

from decepticon_core.types.kg import EdgeKind, KnowledgeGraph, Node, NodeKind

CANONICAL_STATUSES = frozenset({"verified", "false_positive", "unverified"})
_SAFE_FINDING_ID = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,79}$")
_FINDING_FILE = re.compile(
    r"^(?:FIND-.+|(?:critical|high|medium|low)_\d{2,}_[a-z0-9]+(?:-[a-z0-9]+)*)\.md$"
)


def _prop_text(finding: Node, key: str) -> str:
    value = finding.props.get(key)
    return value.strip() if isinstance(value, str) else ""


def _graph_canonical_hint(finding: Node) -> str:
    for key in ("finding_id", "key"):
        text = _prop_text(finding, key)
        if text:
            return text
    return str(finding.id)


def _lookup_tokens(finding: Node) -> set[str]:
    tokens = {str(finding.id)}
    for key in ("finding_id", "key", "output_hash", "vuln_id"):
        text = _prop_text(finding, key)
        if not text:
            continue
        tokens.add(text)
        if text.startswith("finding::") and len(text) > len("finding::"):
            tokens.add(text.split("::", 1)[1])
    return {token for token in tokens if len(token) >= 4}


def _workspace_or_none(workspace: Path | None) -> Path | None:
    if workspace is not None:
        return workspace
    try:
        from decepticon_core.utils.engagement_workspace import current_run_workspace

        return current_run_workspace()
    except Exception:  # noqa: BLE001 — no bound workspace: canonical lookup unavailable
        return None


def _finding_records(workspace: Path) -> list[tuple[str, str]]:
    findings_dir = workspace / "findings"
    if not findings_dir.is_dir():
        return []
    try:
        from decepticon.skill_audit.frontmatter import parse_frontmatter
    except Exception:  # noqa: BLE001
        return []
    records: list[tuple[str, str]] = []
    for path in sorted(findings_dir.glob("*.md")):
        if not path.is_file() or _FINDING_FILE.fullmatch(path.name) is None:
            continue
        try:
            text = path.read_text(encoding="utf-8")
            frontmatter, body = parse_frontmatter(text)
        except Exception:  # noqa: BLE001 — malformed file: skip
            continue
        finding_id = str(frontmatter.get("id", "")).strip() or path.stem
        records.append((finding_id, f"{path.name}\n{json.dumps(frontmatter, default=str)}\n{body}"))
    return records


def _is_finding_artifact(artifact: dict[str, Any]) -> bool:
    draft = artifact.get("draft")
    return isinstance(draft, dict) and str(draft.get("kind") or "") == "finding"


def _artifact_identifiers(artifact: dict[str, Any]) -> set[str]:
    draft = artifact.get("draft") or {}
    number = artifact.get("number")
    path = str(artifact.get("path") or artifact.get("current_path") or "")
    return {
        str(draft.get("slug", "")) if isinstance(draft, dict) else "",
        f"FIND-{number:03d}" if isinstance(number, int) else "",
        path,
        Path(path).name if path else "",
        Path(path).stem if path else "",
        *[str(alias) for alias in artifact.get("aliases") or []],
    }


def _registry_finding_ids(workspace: Path, tokens: set[str]) -> list[str]:
    registry_path = workspace / "plan" / "artifact-registry.json"
    if not registry_path.is_file():
        return []
    try:
        data = json.loads(registry_path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError):
        return []
    artifacts = data.get("artifacts") if isinstance(data, dict) else None
    if not isinstance(artifacts, dict):
        return []
    matched: list[str] = []
    for artifact in artifacts.values():
        if not isinstance(artifact, dict) or not _is_finding_artifact(artifact):
            continue
        draft = artifact.get("draft") or {}
        number = artifact.get("number")
        metadata = draft.get("metadata") if isinstance(draft, dict) else None
        # Exact identifier matches only: a token merely mentioned somewhere
        # in a non-finding artifact must not supply a FIND-* identity.
        if tokens & {item for item in _artifact_identifiers(artifact) if item}:
            if isinstance(number, int):
                matched.append(f"FIND-{number:03d}")
            elif isinstance(metadata, dict) and str(metadata.get("id", "")).startswith("FIND-"):
                matched.append(str(metadata.get("id")).strip())
    return matched


def canonical_finding_id(finding: Node, workspace: Path | None = None) -> str:
    """Canonical finding identifier used by finding files and retests."""
    hint = _graph_canonical_hint(finding)
    if hint.startswith("FIND-"):
        return hint
    resolved = _workspace_or_none(workspace)
    if resolved is None:
        return hint
    tokens = _lookup_tokens(finding)
    matched = [
        finding_id
        for finding_id, blob in _finding_records(resolved)
        if finding_id in tokens or any(token in blob for token in tokens)
    ]
    matched.extend(_registry_finding_ids(resolved, tokens))
    unique = list(dict.fromkeys(item for item in matched if _SAFE_FINDING_ID.match(item)))
    if len(unique) == 1:
        return unique[0]
    # No single-record fallback: resolving to the workspace's only finding
    # file would let an unrelated finding inherit that file's verdict.
    return hint


def _verdict_from_finding_file(workspace: Path, canonical_id: str) -> str | None:
    findings_dir = workspace / "findings"
    if not findings_dir.is_dir():
        return None
    candidates = [findings_dir / f"{canonical_id}.md"]
    candidates.extend(
        path for path in sorted(findings_dir.glob("*.md")) if _FINDING_FILE.fullmatch(path.name)
    )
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
        if not isinstance(artifact, dict) or not _is_finding_artifact(artifact):
            continue
        draft = artifact.get("draft") or {}
        if canonical_id not in _artifact_identifiers(artifact):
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

    Returns ``canonical_id``, ``canonical_status`` (``verified``/
    ``false_positive``/``unverified``/``None``), ``poc_validated``,
    ``poc_lineage``, ``status`` (canonical or ``"unknown"``) and
    ``source`` (``"canonical"``/``"poc"``/``"none"``).
    """
    resolved = _workspace_or_none(workspace)
    canonical_id = canonical_finding_id(finding, workspace=resolved)
    canonical: str | None = None
    if resolved is not None:
        canonical = _verdict_from_finding_file(resolved, canonical_id) or _verdict_from_registry(
            resolved, canonical_id
        )
    validated, lineage = poc_validation(graph, finding)
    unresolved = (
        resolved is not None
        and _graph_canonical_hint(finding).startswith("finding::")
        and not canonical_id.startswith("FIND-")
        and bool(_finding_records(resolved))
    )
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
        "unresolved_canonical": unresolved,
        "status": canonical or "unknown",
        "source": source,
    }


def defense_eligible(verification: dict[str, Any]) -> bool:
    """True when a finding may drive a brief retest identity or a Sigma draft.

    A present canonical verdict wins: only ``verified`` is eligible.
    With no canonical verdict, PoC ``validated`` plus ``output_hash``
    lineage is enough. A bare graph ``verification_status`` never is.
    """
    if verification.get("unresolved_canonical"):
        return False
    canonical = verification.get("canonical_status")
    if canonical is not None:
        return canonical == "verified"
    return verification.get("poc_validated") is True and bool(verification.get("poc_lineage"))
