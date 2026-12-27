"""Tests for drafting Sigma detection rules from findings."""

from __future__ import annotations

import json
from typing import Any

import pytest
import yaml

from decepticon.tools.defense import elastic, sentinel, splunk
from decepticon.tools.defense.rule_draft import build_rule_draft, draft_detection_rule
from decepticon.tools.defense.tools import (
    DEFENSE_TOOLS,
    _coerce_sigma,
    sigma_to_splunk_savedsearch,
)
from decepticon_core.types.kg import Edge, EdgeKind, KnowledgeGraph, Node, NodeKind


def _graph_with_finding(label: str, **props: Any) -> tuple[KnowledgeGraph, Node]:
    graph = KnowledgeGraph()
    finding = Node.make(NodeKind.FINDING, label, **props)
    graph.upsert_node(finding)
    return graph, finding


def _indicators_finding(**props: Any) -> tuple[KnowledgeGraph, Node]:
    defaults: dict[str, Any] = {
        "key": "FIND-RULE-1",
        "severity": "high",
        "technique": "T1059.001",
        "description": "PowerShell download cradle executed from the login host.",
        "indicators": {
            "Image|endswith": "\\powershell.exe",
            "CommandLine|contains": "Invoke-WebRequest",
        },
        "validated": True,
        "output_hash": "output-hash-1",
    }
    defaults.update(props)
    return _graph_with_finding("PowerShell download cradle", **defaults)


def test_drafts_sigma_yaml_with_lineage_and_round_trips_converters(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    graph, finding = _indicators_finding()
    monkeypatch.setattr(
        "decepticon.tools.defense.rule_draft._load",
        lambda: (graph, None),
    )

    text = draft_detection_rule.func(finding.id)

    lines = text.splitlines()
    assert lines[0].startswith("# lineage:")
    assert finding.id in lines[0]
    assert json.loads(lines[0].split("lineage:", 1)[1])["finding_id"] == finding.id

    rule = yaml.safe_load(text)
    assert rule["title"] == f"Detection draft for finding {finding.id}"
    assert rule["logsource"] == {"product": "windows", "category": "process_creation"}
    assert rule["detection"]["condition"] == "selection"
    assert rule["detection"]["selection"]["Image|endswith"] == "\\powershell.exe"
    assert rule["detection"]["selection"]["CommandLine|contains"] == "Invoke-WebRequest"
    assert rule["tags"] == ["attack.t1059.001"]
    assert rule["level"] == "high"

    # Reuses the existing coercion helper and all three Sigma converters.
    coerced = _coerce_sigma(text)
    assert coerced == rule
    assert "Image" in splunk.sigma_to_spl(coerced)
    assert "SecurityEvent" in sentinel.sigma_to_kql(coerced)
    assert "Image" in elastic.sigma_to_lucene(coerced)


def test_drafted_rule_feeds_splunk_savedsearch_wrapper(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    graph, finding = _indicators_finding()
    monkeypatch.setattr(
        "decepticon.tools.defense.rule_draft._load",
        lambda: (graph, None),
    )
    captured: dict[str, Any] = {}

    def _fake_push(**kwargs: Any) -> dict[str, Any]:
        captured.update(kwargs)
        return {"status": "pushed", "saved_search": kwargs["title"]}

    monkeypatch.setattr("decepticon.tools.defense.tools.splunk.push_savedsearch", _fake_push)
    text = draft_detection_rule.func(finding.id)

    payload = json.loads(
        sigma_to_splunk_savedsearch.func(
            sigma_rule=text,
            title="PowerShell download cradle",
            severity="high",
            technique_id="T1059.001",
        )
    )

    assert payload["status"] == "pushed"
    assert "Image" in captured["spl_query"]
    assert "Invoke-WebRequest" in captured["spl_query"]


def test_finding_without_indicators_returns_cannot_draft(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    graph, finding = _graph_with_finding(
        "Finding with only prose",
        summary="Observed a suspicious login, but no request artifact was recorded.",
        severity="high",
        technique="T1059.001",
        validated=True,
        output_hash="output-hash-1",
    )
    monkeypatch.setattr(
        "decepticon.tools.defense.rule_draft._load",
        lambda: (graph, None),
    )

    result = build_rule_draft(graph, finding.id)
    assert result["error"] == "cannot_draft"
    assert any("no evidence indicators" in reason for reason in result["reasons"])

    payload = json.loads(draft_detection_rule.func(finding.id))
    assert payload["error"] == "cannot_draft"
    assert payload["status"] == "cannot_draft"
    assert "reasons" in payload
    assert "detection" not in payload


def test_technique_id_and_mitre_techniques_spellings_are_read() -> None:
    graph, finding = _indicators_finding(
        technique=None,
        technique_id="T1059.001",
        key="FIND-RULE-TECHID",
    )
    result = build_rule_draft(graph, finding.id)
    assert result["status"] == "drafted"
    assert result["rule"]["tags"] == ["attack.t1059.001"]
    assert result["rule"]["logsource"] == {"product": "windows", "category": "process_creation"}

    graph2, finding2 = _indicators_finding(
        technique=None,
        mitre_techniques=["T1078"],
        key="FIND-RULE-MITRETECH",
    )
    # T1078 has no valid default logsource: caller must supply one.
    assert build_rule_draft(graph2, finding2.id)["error"] == "cannot_draft"
    result2 = build_rule_draft(graph2, finding2.id, logsource_service="security")
    assert result2["status"] == "drafted"
    assert result2["rule"]["tags"] == ["attack.t1078"]


def test_unknown_logsource_service_is_used_without_technique_default(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    graph, finding = _indicators_finding(
        technique="T9999",
        key="FIND-RULE-2",
    )
    monkeypatch.setattr(
        "decepticon.tools.defense.rule_draft._load",
        lambda: (graph, None),
    )

    result = build_rule_draft(graph, finding.id, logsource_service="security")
    assert result["status"] == "drafted"
    assert result["rule"]["logsource"] == {"service": "security"}

    no_service = build_rule_draft(graph, finding.id)
    assert no_service["error"] == "cannot_draft"
    assert any("logsource" in reason for reason in no_service["reasons"])


@pytest.mark.parametrize(
    "status",
    ["absent", None, "", "yes", "verified", "unverified", "false_positive", 123, True],
)
def test_unverified_finding_returns_cannot_draft(status: Any) -> None:
    props: dict[str, Any] = {} if status == "absent" else {"verification_status": status}
    graph, finding = _indicators_finding(**props)
    # Strip PoC lineage: a bare verification_status prop (even "verified",
    # possibly agent-written) must never be sufficient on its own.
    finding.props.pop("output_hash", None)
    finding.props["validated"] = False
    if status == "absent":
        finding.props.pop("verification_status", None)

    result = build_rule_draft(graph, finding.id)

    assert result["error"] == "cannot_draft"
    assert any("verification_status" in reason for reason in result["reasons"])


def test_unrelated_linked_node_indicators_are_not_used() -> None:
    graph = KnowledgeGraph()
    host = Node.make(
        NodeKind.HOST,
        "login-host",
        indicators={"CommandLine|contains": "unrelated-host-evidence"},
    )
    finding = Node.make(
        NodeKind.FINDING,
        "Verified finding without own indicators",
        key="FIND-RULE-4",
        validated=True,
        output_hash="output-hash-1",
        technique="T1059.001",
    )
    graph.upsert_node(host)
    graph.upsert_node(finding)
    graph.upsert_edge(Edge.make(finding.id, host.id, EdgeKind.VALIDATES))

    result = build_rule_draft(graph, finding.id)

    assert result["error"] == "cannot_draft"
    assert any("no evidence indicators" in reason for reason in result["reasons"])


def test_linked_vulnerability_indicators_are_used() -> None:
    graph = KnowledgeGraph()
    vuln = Node.make(
        NodeKind.VULNERABILITY,
        "Process creation evidence",
        technique="T1059.001",
        severity="medium",
        indicators={"CommandLine|contains": "certutil -urlcache"},
    )
    finding = Node.make(
        NodeKind.FINDING,
        "Validated certutil download",
        key="FIND-RULE-3",
        validated=True,
        output_hash="output-hash-1",
    )
    graph.upsert_node(vuln)
    graph.upsert_node(finding)
    graph.upsert_edge(Edge.make(finding.id, vuln.id, EdgeKind.VALIDATES))

    result = build_rule_draft(graph, finding.id)

    assert result["status"] == "drafted"
    selection = result["rule"]["detection"]["selection"]
    assert selection["CommandLine|contains"] == "certutil -urlcache"
    assert result["rule"]["level"] == "medium"


def test_unknown_finding_returns_cannot_draft() -> None:
    result = build_rule_draft(KnowledgeGraph(), "missing-id")

    assert result["error"] == "finding not found"
    assert result["status"] == "cannot_draft"


def test_flattened_props_round_trip_still_drafts() -> None:
    from decepticon.middleware.kg_internal.store import _flatten_props

    _graph, finding = _indicators_finding()
    flattened = _flatten_props(dict(finding.props))
    # Neo4j round-trip serialises nested dicts to JSON strings.
    assert isinstance(flattened["indicators"], str)
    graph2, finding2 = _graph_with_finding(finding.label, **flattened)

    result = build_rule_draft(graph2, finding2.id)

    assert result["status"] == "drafted"
    assert result["rule"]["detection"]["selection"]["CommandLine|contains"] == "Invoke-WebRequest"
    # Fixed-template description: finding prose must not leak into the rule.
    assert "login host" not in result["rule"]["description"]
    assert result["rule"]["description"].startswith("Experimental detection draft")


def test_persist_result_shaped_fixture_drafts_via_poc_lineage() -> None:
    graph = KnowledgeGraph()
    vuln = Node.make(
        NodeKind.VULNERABILITY,
        "PowerShell download cradle",
        validated=True,
        output_hash="cafe01",
        technique_id="T1059.001",
        severity="high",
        indicators={"CommandLine|contains": "Invoke-WebRequest"},
    )
    finding = Node.make(
        NodeKind.FINDING,
        "validated: PowerShell download cradle",
        key="finding::cafe01",
        validated=True,
        vuln_id=vuln.id,
        summary="PoC confirmed the download cradle.",
        stdout_excerpt="downloaded payload",
    )
    graph.upsert_node(vuln)
    graph.upsert_node(finding)
    graph.upsert_edge(Edge.make(finding.id, vuln.id, EdgeKind.VALIDATES))
    graph.upsert_edge(Edge.make(finding.id, vuln.id, EdgeKind.MAPS_TO))

    result = build_rule_draft(graph, finding.id)

    assert result["status"] == "drafted"
    assert result["rule"]["tags"] == ["attack.t1059.001"]


def test_canonical_false_positive_blocks_poc_eligible_draft(tmp_path) -> None:
    findings = tmp_path / "findings"
    findings.mkdir(parents=True)
    (findings / "FIND-001.md").write_text(
        "---\nid: FIND-001\nverification_status: false_positive\n---\n# Finding\n",
        encoding="utf-8",
    )
    graph, finding = _indicators_finding(key="FIND-001")

    matched = build_rule_draft(graph, finding.id, workspace=tmp_path)
    assert matched["status"] == "cannot_draft"

    persist_graph = KnowledgeGraph()
    vuln = Node.make(
        NodeKind.VULNERABILITY,
        "PowerShell download cradle",
        validated=True,
        output_hash="cafe01",
        technique_id="T1059.001",
        severity="high",
        indicators={"CommandLine|contains": "Invoke-WebRequest"},
    )
    persist = Node.make(
        NodeKind.FINDING,
        "validated: PowerShell download cradle",
        key="finding::cafe01",
        validated=True,
        vuln_id=vuln.id,
        summary="PoC confirmed the download cradle.",
        stdout_excerpt="downloaded payload",
    )
    persist_graph.upsert_node(vuln)
    persist_graph.upsert_node(persist)
    persist_graph.upsert_edge(Edge.make(persist.id, vuln.id, EdgeKind.VALIDATES))
    persist_graph.upsert_edge(Edge.make(persist.id, vuln.id, EdgeKind.MAPS_TO))

    persist_result = build_rule_draft(persist_graph, persist.id, workspace=tmp_path)
    assert persist_result["status"] == "cannot_draft"

    readable = tmp_path / "readable"
    readable_findings = readable / "findings"
    readable_findings.mkdir(parents=True)
    (readable_findings / "high_01_powershell.md").write_text(
        "---\nid: FIND-01\nverification_status: false_positive\n---\n# Finding\n",
        encoding="utf-8",
    )
    assert (
        build_rule_draft(persist_graph, persist.id, workspace=readable)["status"] == "cannot_draft"
    )

    ambiguous = tmp_path / "ambiguous"
    ambiguous_findings = ambiguous / "findings"
    ambiguous_findings.mkdir(parents=True)
    (ambiguous_findings / "FIND-001.md").write_text(
        "---\nid: FIND-001\nverification_status: verified\n---\n# Other\n",
        encoding="utf-8",
    )
    (ambiguous_findings / "FIND-002.md").write_text(
        "---\nid: FIND-002\nverification_status: false_positive\n---\n# Finding\n",
        encoding="utf-8",
    )
    assert (
        build_rule_draft(persist_graph, persist.id, workspace=ambiguous)["status"] == "cannot_draft"
    )


def test_canonical_verdict_file_makes_finding_eligible(tmp_path) -> None:
    findings = tmp_path / "findings"
    findings.mkdir(parents=True)
    (findings / "FIND-RULE-9.md").write_text(
        "---\nid: FIND-RULE-9\nverification_status: verified\n---\n# Finding\n",
        encoding="utf-8",
    )
    graph, finding = _graph_with_finding(
        "Canonically verified finding",
        key="FIND-RULE-9",
        severity="high",
        technique="T1059.001",
        indicators={"CommandLine|contains": "Invoke-WebRequest"},
    )

    result = build_rule_draft(graph, finding.id, workspace=tmp_path)

    assert result["status"] == "drafted"


def test_sha256_maps_to_sigma_hashes_field() -> None:
    graph, finding = _graph_with_finding(
        "Payload hash",
        key="FIND-RULE-HASH",
        severity="high",
        technique="T1059.001",
        validated=True,
        output_hash="output-hash-1",
        sha256="a" * 64,
    )

    result = build_rule_draft(graph, finding.id)

    assert result["status"] == "drafted"
    assert result["rule"]["detection"]["selection"]["Hashes|contains"] == "a" * 64
    assert "Hash|contains" not in result["rule"]["detection"]["selection"]


def test_indicator_mapping_rejects_target_asset_fields() -> None:
    graph, finding = _indicators_finding(
        indicators={"url": "https://login.example.com/admin", "ip": "192.0.2.10"}
    )

    result = build_rule_draft(graph, finding.id)

    assert result["error"] == "cannot_draft"
    assert any(
        "not an allowlisted attacker-side observable" in reason for reason in result["reasons"]
    )


def test_target_asset_fields_alone_do_not_draft() -> None:
    graph, finding = _graph_with_finding(
        "Finding with only target identifiers",
        key="FIND-RULE-ASSET",
        severity="high",
        technique="T1059.001",
        validated=True,
        output_hash="output-hash-1",
        url="https://login.example.com/admin",
        ip="192.0.2.10",
        user="admin",
        domain="login.example.com",
    )

    result = build_rule_draft(graph, finding.id)

    assert result["error"] == "cannot_draft"
    assert any("no evidence indicators" in reason for reason in result["reasons"])


def test_indicator_allowlist_rejects_target_spellings() -> None:
    # Denylist misses: these spellings are target identifiers in scanner
    # findings and must not reach a rule via the indicator mapping.
    for field in ("DestinationIp", "TargetUserName", "DestinationHostname", "c-uri"):
        graph, finding = _indicators_finding(indicators={field: "192.0.2.10"})
        result = build_rule_draft(graph, finding.id)
        assert result["error"] == "cannot_draft", field
        assert any(field in reason for reason in result["reasons"]), field


def test_fields_are_checked_against_logsource_category() -> None:
    # T1486 defaults to file_event; CommandLine would never fire there.
    graph, finding = _indicators_finding(
        technique="T1486",
        indicators={"CommandLine|contains": "Invoke-WebRequest"},
    )
    result = build_rule_draft(graph, finding.id)
    assert result["error"] == "cannot_draft"
    assert any("CommandLine" in reason for reason in result["reasons"])

    # The same field is valid under the process_creation default (T1059.001).
    graph2, finding2 = _indicators_finding(indicators={"CommandLine|contains": "Invoke-WebRequest"})
    assert build_rule_draft(graph2, finding2.id)["status"] == "drafted"


def test_title_does_not_copy_finding_label() -> None:
    graph, finding = _graph_with_finding(
        "PowerShell cradle at https://login.example.com/admin from 192.0.2.10",
        key="FIND-RULE-TITLE",
        severity="high",
        technique="T1059.001",
        indicators={"CommandLine|contains": "Invoke-WebRequest"},
        validated=True,
        output_hash="output-hash-1",
    )

    result = build_rule_draft(graph, finding.id)

    assert result["status"] == "drafted"
    assert "login.example.com" not in result["rule"]["title"]
    assert "192.0.2.10" not in result["rule"]["title"]
    assert result["rule"]["title"] == f"Detection draft for finding {finding.id}"


def test_unrelated_finding_does_not_inherit_single_verified_file(tmp_path) -> None:
    findings = tmp_path / "findings"
    findings.mkdir(parents=True)
    (findings / "FIND-001.md").write_text(
        "---\nid: FIND-001\nverification_status: verified\n---\n# Other\n",
        encoding="utf-8",
    )
    graph, finding = _indicators_finding(
        key="finding::dead99", validated=False, output_hash="dead99"
    )

    result = build_rule_draft(graph, finding.id, workspace=tmp_path)

    assert result["status"] == "cannot_draft"


def test_draft_detection_rule_is_registered_in_defense_tools() -> None:
    names = {getattr(item, "name", "") for item in DEFENSE_TOOLS}
    assert "draft_detection_rule" in names
