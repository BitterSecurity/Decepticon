"""Tests for the Offensive Vaccine remediation brief builder."""

from __future__ import annotations

import json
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


def test_complete_finding_populates_all_fields() -> None:
    graph, finding = _graph_with_finding(
        "SQL injection on /login",
        key="FIND-001",
        severity="high",
        technique="T1190",
        summary="Boolean-based SQL injection in the login POST handler allows auth bypass.",
        evidence_refs=["evidence/login-request.txt", "evidence/login-response.txt"],
        verification_status="verified",
    )

    brief = build_remediation_brief(graph, finding.id)

    assert brief["finding_id"] == finding.id
    assert brief["title"] == "SQL injection on /login"
    assert brief["severity"] == "high"
    assert "SQL injection" in brief["what_was_exploited"]
    assert brief["recommended_mitigations"]
    assert brief["priority"] == "immediate"
    assert "record_finding_retest" in brief["verify_instructions"]
    assert finding.id in brief["verify_instructions"]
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


def test_validated_flag_from_poc_derives_verification_status() -> None:
    graph, finding = _graph_with_finding(
        "PoC validated finding",
        severity="high",
        technique="T1190",
        summary="PoC succeeded against the login handler.",
        evidence_refs="evidence/poc.txt",
        validated=True,
    )
    brief = build_remediation_brief(graph, finding.id)
    assert brief["verification_status"] == "verified"
    assert brief["evidence_status"] == "verified"
    assert "verification_status" not in brief["unknowns"]

    graph2, finding2 = _graph_with_finding(
        "PoC failed finding",
        severity="high",
        technique="T1190",
        summary="PoC did not succeed.",
        evidence_refs="evidence/poc-fail.txt",
        validated=False,
    )
    brief2 = build_remediation_brief(graph2, finding2.id)
    assert brief2["verification_status"] == "unverified"
    assert brief2["evidence_status"] == "unverified"
    assert "verification_status" in brief2["unknowns"]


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


def test_remediation_brief_is_registered_in_defense_tools() -> None:
    names = {getattr(item, "name", "") for item in DEFENSE_TOOLS}
    assert "remediation_brief" in names
