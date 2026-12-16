"""Read persisted engagement findings and summarise them as SARIF.

Findings reach the workspace through two contracts:

- The canonical artifact documents the agents actually write —
  ``findings/{severity}_{number}_{slug}.md`` (and legacy ``findings/FIND-NNN.md``)
  with YAML frontmatter. This is the primary source: it always exists after an
  engagement records a finding.
- A persisted KnowledgeGraph at ``graph.json`` (legacy bridge surface), which
  additionally supports full SARIF export.

This module reads whichever is present and reduces them to a compact,
agent-friendly summary (counts + optional full SARIF), so the MCP surface and
CI agree on findings.
"""

from __future__ import annotations

from pathlib import Path
from typing import TYPE_CHECKING, Any, NamedTuple

import yaml

from decepticon.mcp_server.models import FindingsResult
from decepticon_core.utils.engagement_scope import is_valid_engagement_label
from decepticon_core.utils.engagement_workspace import (
    EngagementBindingError,
    resolve_workspace_path,
)
from decepticon_core.utils.logging import get_logger

if TYPE_CHECKING:
    from decepticon_core.types.kg import KnowledgeGraph

log = get_logger("mcp_server.findings")

#: Canonical per-finding artifact names, severity first. The single
#: ``info_observations-and-negative-results.md`` doc and ``attack-paths/`` are
#: not severity-bearing findings and are not counted here.
_SEVERITY_TO_LEVEL = {"critical": "error", "high": "error", "medium": "warning", "low": "note"}


class CanonicalFinding(NamedTuple):
    """One parsed canonical finding document (frontmatter only)."""

    path: str
    severity: str
    sarif_level: str


def load_canonical_findings(engagement_name: str) -> list[CanonicalFinding]:
    """Parse canonical ``findings/*.md`` artifacts for one engagement.

    An unsafe ``engagement_name`` returns ``[]`` — treated exactly like "no
    findings" so a rejected label never reads an attacker-chosen path or
    distinguishes "rejected" from "absent". An engagement this stack cannot
    hold raises ``EngagementBindingError`` like the graph loader.
    """
    if not is_valid_engagement_label(engagement_name):
        log.warning("rejecting unsafe engagement name %r for findings load", engagement_name)
        return []
    findings_dir = Path(resolve_workspace_path(engagement_name)) / "findings"
    if not findings_dir.is_dir():
        return []
    parsed: list[CanonicalFinding] = []
    try:
        entries = sorted(findings_dir.iterdir())
    except OSError as exc:
        log.warning("cannot list %s: %s", findings_dir, exc)
        return []
    for entry in entries:
        if not entry.is_file() or entry.suffix != ".md":
            continue
        severity, label = _parse_finding_document(entry)
        if severity is None:
            continue
        parsed.append(
            CanonicalFinding(
                path=label, severity=severity, sarif_level=_SEVERITY_TO_LEVEL[severity]
            )
        )
    return parsed


def _parse_finding_document(path: Path) -> tuple[str | None, str]:
    """Return ``(severity, label)`` when ``path`` is a canonical finding doc.

    Accepts ``{critical,high,medium,low}_{number}_{slug}.md`` and legacy
    ``FIND-{number}.md``. Anything else (the aggregated info log, draft notes)
    returns ``(None, path.name)``. Frontmatter severity wins; the legacy
    ``FIND-`` prefix maps to ``info`` so old engagements still count without
    inventing a severity.
    """
    name = path.name
    stem = name.removesuffix(".md")
    severity: str | None = None
    for known in _SEVERITY_TO_LEVEL:
        if stem.startswith(f"{known}_"):
            severity = known
            break
    else:
        if stem.startswith("FIND-"):
            severity = "info"
    if severity is None:
        return None, name
    try:
        text = path.read_text(encoding="utf-8")
    except OSError as exc:
        log.warning("cannot read %s: %s", path, exc)
        return None, name
    if not text.startswith("---"):
        return severity, name
    lines = text.splitlines()
    end = lines.index("---", 1) if "---" in lines[1:] else None
    if end is None:
        return severity, name
    try:
        metadata = yaml.safe_load("\n".join(lines[1:end]))
    except yaml.YAMLError as exc:
        log.warning("invalid frontmatter in %s: %s", path, exc)
        return severity, name
    declared = metadata.get("severity") if isinstance(metadata, dict) else None
    if isinstance(declared, str) and declared.lower() in _SEVERITY_TO_LEVEL:
        severity = declared.lower()
    return severity, name


def load_findings_graph(engagement_name: str) -> KnowledgeGraph | None:
    """Load the engagement KnowledgeGraph, or ``None`` when none was persisted.

    An unsafe ``engagement_name`` is treated as "no findings" (returns ``None``)
    rather than reading an attacker-chosen path, so the findings tool never
    surfaces an out-of-tree file or distinguishes "rejected" from "absent". An
    engagement this stack cannot hold (a stack bound to a different one) raises
    ``EngagementBindingError`` so the caller sees why nothing is readable.
    """
    if not is_valid_engagement_label(engagement_name):
        log.warning("rejecting unsafe engagement name %r for findings load", engagement_name)
        return None
    graph_path = Path(resolve_workspace_path(engagement_name)) / "graph.json"
    if not graph_path.exists():
        log.info("no graph.json at %s; treating as zero findings", graph_path)
        return None
    from decepticon_core.types.kg import KnowledgeGraph

    return KnowledgeGraph.model_validate_json(graph_path.read_text(encoding="utf-8"))


def _count_levels(results: list[dict[str, Any]]) -> dict[str, int]:
    counts: dict[str, int] = {}
    for result in results:
        level = str(result.get("level") or "none")
        counts[level] = counts.get(level, 0) + 1
    return counts


def summarize_findings(
    graph: KnowledgeGraph | None,
    *,
    engagement_name: str,
    include_sarif: bool,
) -> FindingsResult:
    """Reduce a (possibly absent) KnowledgeGraph to a :class:`FindingsResult`.

    When no ``graph.json`` was persisted the canonical ``findings/*.md``
    artifacts are summarized instead — ``available`` reflects them and SARIF
    is not exported (SARIF needs the graph form).
    """
    if graph is None:
        try:
            canonical = load_canonical_findings(engagement_name)
        except EngagementBindingError:
            # A stack that cannot hold this engagement has nothing to read.
            canonical = []
        if not canonical:
            return FindingsResult(
                engagement_name=engagement_name,
                available=False,
                result_count=0,
                level_counts={},
                sarif=None,
            )
        level_counts: dict[str, int] = {}
        for finding in canonical:
            level_counts[finding.sarif_level] = level_counts.get(finding.sarif_level, 0) + 1
        return FindingsResult(
            engagement_name=engagement_name,
            available=True,
            result_count=len(canonical),
            level_counts=level_counts,
            sarif=None,
        )
    from decepticon.tools.research.sarif_export import export_findings_to_sarif

    doc = export_findings_to_sarif(graph, engagement_name=engagement_name)
    runs = doc.get("runs") or [{}]
    results = runs[0].get("results", [])
    return FindingsResult(
        engagement_name=engagement_name,
        available=True,
        result_count=len(results),
        level_counts=_count_levels(results),
        sarif=doc if include_sarif else None,
    )
