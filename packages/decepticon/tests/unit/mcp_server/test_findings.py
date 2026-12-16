"""Tests for decepticon.mcp_server.findings (KG -> summary/SARIF)."""

from __future__ import annotations

from pathlib import Path
from typing import Any

import pytest

from decepticon.mcp_server.findings import (
    load_canonical_findings,
    load_findings_graph,
    summarize_findings,
)
from decepticon_core.utils.engagement_workspace import (
    BOUND_ENGAGEMENT_ENV,
    EngagementBindingError,
    resolve_workspace_path,
)


class _Node:
    """Duck-typed KnowledgeGraph node (matches the shape sarif_export reads)."""

    def __init__(self, node_id: str, kind: str, label: str, props: dict[str, Any]) -> None:
        self.id = node_id
        self.kind = kind
        self.label = label
        self.properties = props


class _Graph:
    def __init__(self, nodes: list[_Node]) -> None:
        self.nodes = {n.id: n for n in nodes}


def test_summarize_absent_graph_is_unavailable() -> None:
    result = summarize_findings(None, engagement_name="eng", include_sarif=False)
    assert result.available is False
    assert result.result_count == 0
    assert result.level_counts == {}
    assert result.sarif is None


def test_summarize_high_finding_counts_error_level() -> None:
    graph = _Graph([_Node("f1", "finding", "f1", {"severity": "high", "vuln_class": "sqli"})])
    result = summarize_findings(graph, engagement_name="eng", include_sarif=False)
    assert result.available is True
    assert result.result_count == 1
    assert result.level_counts.get("error") == 1
    assert result.sarif is None


def test_summarize_include_sarif_attaches_document() -> None:
    graph = _Graph([_Node("f1", "finding", "f1", {"severity": "high"})])
    result = summarize_findings(graph, engagement_name="eng", include_sarif=True)
    assert result.sarif is not None
    assert result.sarif["version"] == "2.1.0"


def test_load_findings_graph_absent_returns_none(runtime_root: Path) -> None:
    assert load_findings_graph("eng") is None


def test_load_findings_graph_reads_the_run_workspace(runtime_root: Path) -> None:
    from decepticon_core.types.kg import KnowledgeGraph

    (runtime_root / "eng").mkdir()
    (runtime_root / "eng" / "graph.json").write_text("{}", encoding="utf-8")
    graph = load_findings_graph("eng")
    assert isinstance(graph, KnowledgeGraph)
    assert graph.nodes == {}


def test_load_findings_graph_on_a_bound_stack_reads_only_the_bound_engagement(
    runtime_root: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from decepticon_core.types.kg import KnowledgeGraph

    monkeypatch.setenv(BOUND_ENGAGEMENT_ENV, "bound")
    (runtime_root / "graph.json").write_text("{}", encoding="utf-8")
    graph = load_findings_graph("bound")
    assert isinstance(graph, KnowledgeGraph)
    assert graph.nodes == {}
    with pytest.raises(EngagementBindingError, match="bound to engagement 'bound'"):
        load_findings_graph("other")


# ── canonical findings/*.md artifacts (the source agents actually write) ─────


def _write_finding(runtime_root: Path, engagement: str, name: str, body: str) -> None:
    findings_dir = runtime_root / engagement / "findings"
    findings_dir.mkdir(parents=True, exist_ok=True)
    (findings_dir / name).write_text(body, encoding="utf-8")


def test_load_canonical_findings_counts_severity_named_documents(
    runtime_root: Path,
) -> None:
    _write_finding(
        runtime_root,
        "eng",
        "high_01_sql-injection.md",
        "---\nid: FIND-01\nseverity: high\n---\n\nbody\n",
    )
    _write_finding(
        runtime_root,
        "eng",
        "low_02_missing-header.md",
        "---\nid: FIND-02\nseverity: low\n---\n\nbody\n",
    )
    findings = load_canonical_findings("eng")
    assert [(f.severity, f.sarif_level) for f in findings] == [
        ("high", "error"),
        ("low", "note"),
    ]


def test_load_canonical_findings_frontmatter_severity_wins(runtime_root: Path) -> None:
    _write_finding(
        runtime_root,
        "eng",
        "medium_03_reclassified.md",
        "---\nid: FIND-03\nseverity: high\n---\n\nbody\n",
    )
    findings = load_canonical_findings("eng")
    assert len(findings) == 1
    assert findings[0].severity == "high"


def test_load_canonical_findings_skips_info_log_and_other_files(
    runtime_root: Path,
) -> None:
    _write_finding(
        runtime_root,
        "eng",
        "high_04_real.md",
        "---\nseverity: high\n---\n\nbody\n",
    )
    _write_finding(
        runtime_root,
        "eng",
        "info_observations-and-negative-results.md",
        "## INFO-01 a note\n",
    )
    (runtime_root / "eng" / "findings" / "evidence").mkdir()
    (runtime_root / "eng" / "findings" / "evidence" / "req.txt").write_text("x")
    (runtime_root / "eng" / "findings" / "notes.txt").write_text("x")
    assert [f.path for f in load_canonical_findings("eng")] == ["high_04_real.md"]


def test_load_canonical_findings_absent_or_unsafe_names_return_empty(
    runtime_root: Path,
) -> None:
    (runtime_root / "eng").mkdir()
    assert load_canonical_findings("eng") == []
    for bad_name in _UNSAFE_NAMES:
        assert load_canonical_findings(bad_name) == []


def test_summarize_uses_canonical_documents_when_no_graph(
    runtime_root: Path,
) -> None:
    _write_finding(
        runtime_root,
        "eng",
        "high_05_sqli.md",
        "---\nseverity: high\n---\n\nbody\n",
    )
    _write_finding(
        runtime_root,
        "eng",
        "medium_06_xss.md",
        "---\nseverity: medium\n---\n\nbody\n",
    )
    result = summarize_findings(None, engagement_name="eng", include_sarif=True)
    assert result.available is True
    assert result.result_count == 2
    assert result.level_counts == {"error": 1, "warning": 1}
    # SARIF requires the persisted graph form; md-only engagements export none.
    assert result.sarif is None


def test_summarize_absent_everything_is_unavailable(runtime_root: Path) -> None:
    (runtime_root / "eng").mkdir()
    result = summarize_findings(None, engagement_name="eng", include_sarif=True)
    assert result.available is False
    assert result.result_count == 0


# ── path-traversal hardening (engagement_name is remote MCP input) ──────────
# A malicious engagement name must never resolve outside the workspace root.
# pathlib drops the left operand of ``/`` when the right side is absolute, and
# treats ``..`` as a real parent step, so an unvalidated name is an arbitrary
# file read + existence oracle on the bridge host.
_UNSAFE_NAMES = [
    "../../../../etc/ssl",
    "/root/.ssh",
    "a/b",
    "..",
    "",
    "with space",
    "x" * 200,
    "name\x00.json",
]


@pytest.mark.parametrize("bad_name", _UNSAFE_NAMES)
def test_workspace_resolution_rejects_unsafe_names(bad_name: str, runtime_root: Path) -> None:
    with pytest.raises(ValueError):
        resolve_workspace_path(bad_name)
    assert load_findings_graph(bad_name) is None


@pytest.mark.parametrize("bad_name", _UNSAFE_NAMES)
def test_load_findings_graph_rejects_unsafe_names(bad_name: str) -> None:
    # Treated as "no findings" rather than reading an attacker-chosen path.
    # No env override is set, so a valid name would resolve under $HOME; the
    # unsafe names must short-circuit to None before any filesystem access.
    assert load_findings_graph(bad_name) is None
