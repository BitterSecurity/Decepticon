"""Tests for the Offensive Vaccine remediation brief builder."""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any

import pytest

from decepticon.tools.defense.remediation_brief import (
    build_remediation_brief,
    remediation_brief,
)
from decepticon.tools.defense.tools import DEFENSE_TOOLS
from decepticon_core.types.kg import Edge, EdgeKind, KnowledgeGraph, Node, NodeKind


def _graph_with_finding(label: str, **props: Any) -> tuple[KnowledgeGraph, Node]:
    graph = KnowledgeGraph()
    finding = Node.make(NodeKind.FINDING, label, **props)
    graph.upsert_node(finding)
    return graph, finding


def _write_finding_file(
    workspace: Path, finding_id: str, status: str, output_hash: str | None = None
) -> None:
    findings = workspace / "findings"
    findings.mkdir(parents=True, exist_ok=True)
    hash_line = f"output_hash: {output_hash}\n" if output_hash else ""
    (findings / f"{finding_id}.md").write_text(
        f"---\nid: {finding_id}\nverification_status: {status}\n{hash_line}---\n# Finding\n",
        encoding="utf-8",
    )


def test_complete_finding_populates_all_fields(tmp_path: Path) -> None:
    _write_finding_file(tmp_path, "FIND-001", "verified")
    graph, finding = _graph_with_finding(
        "SQL injection on /login",
        key="FIND-001",
        severity="high",
        technique="T1190",
        summary="Boolean-based SQL injection in the login POST handler allows auth bypass.",
        evidence_refs=["evidence/login-request.txt", "evidence/login-response.txt"],
        verification_status="verified",
    )

    brief = build_remediation_brief(graph, finding.id, workspace=tmp_path)

    assert brief["finding_id"] == finding.id
    assert brief["title"] == "SQL injection on /login"
    assert brief["severity"] == "high"
    assert "SQL injection" in brief["what_was_exploited"]
    assert brief["recommended_mitigations"]
    assert brief["priority"] == "immediate"
    assert "record_finding_retest" in brief["verify_instructions"]
    assert "FIND-001" in brief["verify_instructions"]  # canonical retest identity, not node hash
    assert "authorization" in brief["verify_instructions"]
    assert "scope" in brief["verify_instructions"]
    assert brief["verification_status"] == "verified"
    assert brief["evidence_status"] == "verified"
    assert brief["evidence_refs"] == ["evidence/login-request.txt", "evidence/login-response.txt"]
    assert brief["unknowns"] == []


def test_missing_evidence_fields_become_explicit_unknowns(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    graph, finding = _graph_with_finding("Bare finding")

    brief = build_remediation_brief(graph, finding.id)

    assert brief["severity"] == "unknown"
    assert brief["what_was_exploited"] == "unknown"
    assert brief["evidence_refs"] == []
    assert brief["priority"] == "unknown"
    assert "severity" in brief["unknowns"]
    assert "what_was_exploited" in brief["unknowns"]
    assert "evidence_refs" in brief["unknowns"]
    assert "technique" in brief["unknowns"]
    assert brief["verification_status"] == "unknown"
    assert brief["evidence_status"] == "unverified"
    assert "verification_status" in brief["unknowns"]
    assert all(
        value not in ("", None)
        for key, value in brief.items()
        if key not in ("recommended_mitigations", "evidence_refs", "unknowns")
    )

    monkeypatch.setattr(
        "decepticon.tools.defense.remediation_brief._load",
        lambda: (graph, None),
    )
    payload = json.loads(remediation_brief.func(finding.id))
    assert payload["severity"] == "unknown"
    assert "severity" in payload["unknowns"]


def test_unknown_technique_is_listed_in_unknowns() -> None:
    graph, finding = _graph_with_finding(
        "Custom exploit",
        severity="medium",
        technique="T9999",
        summary="Custom exploit against the review endpoint.",
        evidence_refs="evidence/custom.txt",
    )

    brief = build_remediation_brief(graph, finding.id)

    assert any("mitigation_template" in item and "T9999" in item for item in brief["unknowns"])
    assert brief["recommended_mitigations"]
    assert brief["priority"] == "short-term"


def test_linked_vulnerability_enriches_missing_finding_fields() -> None:
    graph = KnowledgeGraph()
    vuln = Node.make(
        NodeKind.VULNERABILITY,
        "Reflected XSS in search",
        severity="medium",
        mitre=["T1059.001"],
    )
    finding = Node.make(NodeKind.FINDING, "Validated reflected XSS", key="FIND-002")
    graph.upsert_node(vuln)
    graph.upsert_node(finding)
    graph.upsert_edge(Edge.make(finding.id, vuln.id, EdgeKind.VALIDATES))

    brief = build_remediation_brief(graph, finding.id)

    assert brief["severity"] == "medium"
    assert brief["what_was_exploited"] == "Reflected XSS in search"
    assert any("PowerShell" in item for item in brief["recommended_mitigations"])
    assert "severity" not in brief["unknowns"]


def test_poc_validated_flag_does_not_upgrade_canonical_status(tmp_path: Path) -> None:
    # PoC validated=True without a canonical verdict: poc_validation only.
    graph, finding = _graph_with_finding(
        "PoC validated finding",
        severity="high",
        technique="T1190",
        summary="PoC succeeded against the login handler.",
        evidence_refs="evidence/poc.txt",
        validated=True,
        output_hash="abc123",
    )
    brief = build_remediation_brief(graph, finding.id, workspace=tmp_path)
    assert brief["verification_status"] == "unknown"
    assert brief["poc_validation"] == "validated"
    assert brief["evidence_status"] == "unverified"
    assert "verification_status" in brief["unknowns"]

    # Canonical false_positive verdict wins over validated=True.
    _write_finding_file(tmp_path, "FIND-002", "false_positive")
    graph2, finding2 = _graph_with_finding(
        "PoC validated but canonically refuted",
        key="FIND-002",
        severity="high",
        technique="T1190",
        summary="PoC succeeded but the verifier refuted the finding.",
        evidence_refs="evidence/poc2.txt",
        validated=True,
        output_hash="def456",
    )
    brief2 = build_remediation_brief(graph2, finding2.id, workspace=tmp_path)
    assert brief2["verification_status"] == "false_positive"
    assert brief2["poc_validation"] == "validated"
    assert brief2["evidence_status"] == "unverified"


def test_persist_result_shaped_fixture(tmp_path: Path) -> None:
    # Shape produced by research/poc.py::_persist_result: finding carries
    # validated/summary/vuln_id/stdout_excerpt; vuln carries output_hash.
    graph = KnowledgeGraph()
    vuln = Node.make(
        NodeKind.VULNERABILITY,
        "SQL injection in login",
        severity="high",
        validated=True,
        output_hash="cafe01",
    )
    finding = Node.make(
        NodeKind.FINDING,
        "validated: SQL injection in login",
        key="finding::cafe01",
        validated=True,
        vuln_id=vuln.id,
        summary="Boolean-based SQLi confirmed by PoC.",
        stdout_excerpt="row returned",
    )
    graph.upsert_node(vuln)
    graph.upsert_node(finding)
    graph.upsert_edge(Edge.make(finding.id, vuln.id, EdgeKind.VALIDATES))

    brief = build_remediation_brief(graph, finding.id, workspace=tmp_path)

    assert brief["verification_status"] == "unknown"
    assert brief["poc_validation"] == "validated"
    assert brief["severity"] == "high"
    assert "SQLi confirmed" in brief["what_was_exploited"]


def test_persist_result_uses_canonical_finding_file(tmp_path: Path) -> None:
    _write_finding_file(tmp_path, "FIND-001", "false_positive", output_hash="cafe01")
    graph = KnowledgeGraph()
    vuln = Node.make(
        NodeKind.VULNERABILITY,
        "SQL injection in login",
        severity="high",
        validated=True,
        output_hash="cafe01",
    )
    finding = Node.make(
        NodeKind.FINDING,
        "validated: SQL injection in login",
        key="finding::cafe01",
        validated=True,
        vuln_id=vuln.id,
        summary="Boolean-based SQLi confirmed by PoC.",
        stdout_excerpt="row returned",
    )
    graph.upsert_node(vuln)
    graph.upsert_node(finding)
    graph.upsert_edge(Edge.make(finding.id, vuln.id, EdgeKind.VALIDATES))

    brief = build_remediation_brief(graph, finding.id, workspace=tmp_path)

    assert brief["verification_status"] == "false_positive"
    assert brief["poc_validation"] == "validated"
    assert "FIND-001" in brief["verify_instructions"]
    assert "finding::cafe01" not in brief["verify_instructions"]


def test_persist_result_reads_readable_finding_filename(tmp_path: Path) -> None:
    findings = tmp_path / "findings"
    findings.mkdir()
    (findings / "high_01_sql-injection.md").write_text(
        "---\nid: FIND-01\nverification_status: false_positive\noutput_hash: cafe01\n---\n# Finding\n",
        encoding="utf-8",
    )
    graph = KnowledgeGraph()
    vuln = Node.make(
        NodeKind.VULNERABILITY, "SQL injection in login", validated=True, output_hash="cafe01"
    )
    finding = Node.make(
        NodeKind.FINDING,
        "validated: SQL injection in login",
        key="finding::cafe01",
        validated=True,
        vuln_id=vuln.id,
        summary="Boolean-based SQLi confirmed by PoC.",
    )
    graph.upsert_node(vuln)
    graph.upsert_node(finding)
    graph.upsert_edge(Edge.make(finding.id, vuln.id, EdgeKind.VALIDATES))

    brief = build_remediation_brief(graph, finding.id, workspace=tmp_path)

    assert brief["verification_status"] == "false_positive"
    assert "FIND-01" in brief["verify_instructions"]
    assert "finding::cafe01" not in brief["verify_instructions"]


def test_persist_result_matches_hash_among_multiple_findings(tmp_path: Path) -> None:
    findings = tmp_path / "findings"
    findings.mkdir()
    (findings / "FIND-001.md").write_text(
        "---\nid: FIND-001\nverification_status: verified\n---\n# Other\n",
        encoding="utf-8",
    )
    (findings / "FIND-002.md").write_text(
        "---\nid: FIND-002\nverification_status: false_positive\noutput_hash: cafe01\n---\n# Finding\n",
        encoding="utf-8",
    )
    graph = KnowledgeGraph()
    vuln = Node.make(
        NodeKind.VULNERABILITY, "SQL injection in login", validated=True, output_hash="cafe01"
    )
    finding = Node.make(
        NodeKind.FINDING,
        "validated: SQL injection in login",
        key="finding::cafe01",
        validated=True,
        vuln_id=vuln.id,
    )
    graph.upsert_node(vuln)
    graph.upsert_node(finding)

    brief = build_remediation_brief(graph, finding.id, workspace=tmp_path)

    assert brief["verification_status"] == "false_positive"
    assert "FIND-002" in brief["verify_instructions"]


def test_mixed_techniques_report_unsupported_technique_in_unknowns() -> None:
    graph, finding = _graph_with_finding(
        "Mixed technique exploit",
        severity="high",
        technique=["T1190", "T9999"],
        summary="Exploit mapped to one templated and one untemplated technique.",
        evidence_refs="evidence/mixed.txt",
        verification_status="verified",
    )

    brief = build_remediation_brief(graph, finding.id)

    assert any("mitigation_template" in item and "T9999" in item for item in brief["unknowns"])
    assert not any("T1190" in item for item in brief["unknowns"])
    assert any("vendor patch" in item for item in brief["recommended_mitigations"])


def test_unrelated_linked_node_is_ignored() -> None:
    graph = KnowledgeGraph()
    host = Node.make(
        NodeKind.HOST,
        "unrelated-host",
        severity="critical",
        mitre=["T1059.001"],
        summary="Host summary that must not enrich the brief.",
    )
    finding = Node.make(
        NodeKind.FINDING,
        "Bare finding linked to a host",
        key="FIND-003",
        verification_status="verified",
    )
    graph.upsert_node(host)
    graph.upsert_node(finding)
    graph.upsert_edge(Edge.make(finding.id, host.id, EdgeKind.VALIDATES))

    brief = build_remediation_brief(graph, finding.id)

    assert brief["severity"] == "unknown"
    assert "technique" in brief["unknowns"]
    assert not any("PowerShell" in item for item in brief["recommended_mitigations"])


def test_unknown_finding_returns_structured_error_without_exception(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    graph = KnowledgeGraph()
    monkeypatch.setattr(
        "decepticon.tools.defense.remediation_brief._load",
        lambda: (graph, None),
    )

    brief = build_remediation_brief(graph, "missing-id")
    assert "error" in brief
    assert "missing-id" in brief["error"]

    payload = json.loads(remediation_brief.func("missing-id"))
    assert "error" in payload
    assert "Traceback" not in json.dumps(payload)


def test_loader_failure_returns_structured_error(monkeypatch: pytest.MonkeyPatch) -> None:
    def _boom() -> tuple[KnowledgeGraph, None]:
        raise RuntimeError("kg unavailable")

    monkeypatch.setattr("decepticon.tools.defense.remediation_brief._load", _boom)

    payload = json.loads(remediation_brief.func("any-id"))
    assert "error" in payload
    assert "kg unavailable" in payload["error"]


def test_unrelated_finding_does_not_inherit_single_verified_file(tmp_path: Path) -> None:
    # One verified finding file in the workspace must not lend its verdict
    # to an unrelated finding with no link to that file.
    _write_finding_file(tmp_path, "FIND-001", "verified")
    graph, finding = _graph_with_finding(
        "Unrelated unverified finding",
        key="finding::dead99",
        severity="high",
        technique="T1190",
        summary="No link to the verified finding file.",
        evidence_refs="evidence/poc.txt",
        validated=False,
        output_hash="dead99",
    )

    brief = build_remediation_brief(graph, finding.id, workspace=tmp_path)

    assert brief["verification_status"] == "unknown"
    assert brief["evidence_status"] == "unverified"
    assert brief["poc_validation"] == "failed"


def test_non_finding_registry_artifact_does_not_supply_finding_id(tmp_path: Path) -> None:
    from decepticon.tools.defense._verification import canonical_finding_id

    plan = tmp_path / "plan"
    plan.mkdir(parents=True)
    registry = plan / "artifact-registry.json"
    graph, finding = _graph_with_finding(
        "validated: SQL injection in login",
        key="finding::cafe01",
        validated=True,
        output_hash="cafe01",
    )

    # A non-finding artifact merely mentioning the token in free text must
    # not supply a FIND-* identity.
    registry.write_text(
        json.dumps(
            {
                "artifacts": {
                    "doc-1": {
                        "number": 7,
                        "path": "findings/info.md",
                        "draft": {
                            "kind": "info_entry",
                            "slug": "weekly-notes",
                            "metadata": {"notes": "mentions cafe01"},
                        },
                    }
                }
            }
        ),
        encoding="utf-8",
    )
    assert canonical_finding_id(finding, workspace=tmp_path) == "finding::cafe01"

    # A finding artifact whose exact identifier is the token still resolves.
    registry.write_text(
        json.dumps(
            {
                "artifacts": {
                    "doc-2": {
                        "number": 7,
                        "path": "findings/FIND-007.md",
                        "draft": {"kind": "finding", "slug": "cafe01", "metadata": {}},
                    }
                }
            }
        ),
        encoding="utf-8",
    )
    assert canonical_finding_id(finding, workspace=tmp_path) == "FIND-007"


def test_remediation_brief_is_registered_in_defense_tools() -> None:
    names = {getattr(item, "name", "") for item in DEFENSE_TOOLS}
    assert "remediation_brief" in names
