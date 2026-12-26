"""Per-finding remediation brief for the Offensive Vaccine loop.

The brief is built deterministically from a ``FINDING`` node (and linked
``VULNERABILITY`` nodes via ``VALIDATES`` / ``MAPS_TO`` edges). Mitigations come
from fixed technique/severity templates — no model-generated filler. Missing
finding fields become explicit ``unknown`` values and are listed in
``unknowns`` so an operator can see what evidence is absent.

The output links the existing retest flow
(``decepticon.tools.reporting.retest.record_finding_retest``) for Step-4
verification; this module does not apply or verify fixes itself.
"""

from __future__ import annotations

import re
from collections.abc import Iterator
from typing import Any

from langchain_core.tools import tool

from decepticon.tools.defense._verification import derive_verification
from decepticon.tools.research._state import _json, _load
from decepticon_core.types.kg import EdgeKind, KnowledgeGraph, Node, NodeKind, Severity

_MITRE_PATTERN = re.compile(r"T\d{4}(?:\.\d{3})?")

_MITIGATION_TEMPLATES: dict[str, list[str]] = {
    "T1190": [
        "Apply the vendor patch or configuration fix for the exposed service.",
        "Restrict network access to the affected endpoint to approved sources.",
        "Add an alert for the exploit request pattern to the detection pipeline.",
    ],
    "T1078": [
        "Enforce MFA and review privileged accounts for unauthorized access.",
        "Rotate credentials exposed during the engagement.",
        "Alert on sign-ins from unexpected sources for the affected accounts.",
    ],
    "T1059": [
        "Restrict script interpreter execution to approved paths and accounts.",
        "Enable command-line logging and review suspicious interpreter arguments.",
    ],
    "T1059.001": [
        "Enable PowerShell script block logging and transmit logs to the SIEM.",
        "Constrain PowerShell execution to signed, approved scripts.",
    ],
    "T1566": [
        "Enforce SPF, DKIM, and DMARC for the sending domain.",
        "Block or quarantine suspicious attachments and links at the mail gateway.",
    ],
    "T1110": [
        "Enforce account lockout and rate limiting on sign-in endpoints.",
        "Require MFA for affected sign-in paths.",
    ],
    "T1087": [
        "Limit directory enumeration rights to accounts that need them.",
        "Alert on bulk account or group discovery queries.",
    ],
    "T1098": [
        "Review and minimize role and permission changes.",
        "Alert on new credential or role grants in the affected service.",
    ],
    "T1486": [
        "Maintain offline backups and test restore procedures.",
        "Segment networks and restrict lateral access to backup stores.",
    ],
}

_SEVERITY_MITIGATIONS: dict[str, list[str]] = {
    "critical": [
        "Apply the vendor patch or configuration fix immediately.",
        "Verify the fix only within the confirmed RoE scope and with operator authorization (see verify_instructions); otherwise verify by configuration or log review, and record a retest.",
    ],
    "high": [
        "Apply the vendor patch or configuration fix in the current maintenance window.",
        "Verify the fix only within the confirmed RoE scope and with operator authorization (see verify_instructions); otherwise verify by configuration or log review, and record a retest.",
    ],
    "medium": [
        "Schedule the fix for the next maintenance window.",
        "Verify the fix only within the confirmed RoE scope and with operator authorization (see verify_instructions); otherwise verify by configuration or log review, and record a retest.",
    ],
    "low": ["Track the finding and apply the fix in the next maintenance window."],
    "info": ["Document the observation and review it during the next hardening cycle."],
}

_GENERIC_MITIGATIONS = [
    "Identify the affected component and apply the vendor-recommended fix.",
    "Verify the fix only within the confirmed RoE scope and with operator authorization (see verify_instructions); otherwise verify by configuration or log review, and record a retest.",
]

_PRIORITY_BY_SEVERITY: dict[Severity, str] = {
    Severity.CRITICAL: "immediate",
    Severity.HIGH: "immediate",
    Severity.MEDIUM: "short-term",
    Severity.LOW: "long-term",
    Severity.INFO: "long-term",
}


def _prop_sources(graph: KnowledgeGraph, finding: Node) -> Iterator[dict[str, Any]]:
    yield finding.props
    for edge, neighbor in graph.neighbors(finding.id, direction="out"):
        if edge.kind in (EdgeKind.VALIDATES, EdgeKind.MAPS_TO) and (
            neighbor.kind == NodeKind.VULNERABILITY
        ):
            yield neighbor.props


def _linked_nodes(graph: KnowledgeGraph, finding: Node) -> list[Node]:
    return [
        neighbor
        for edge, neighbor in graph.neighbors(finding.id, direction="out")
        if edge.kind in (EdgeKind.VALIDATES, EdgeKind.MAPS_TO)
        and neighbor.kind == NodeKind.VULNERABILITY
    ]


def _find_finding(graph: KnowledgeGraph, finding_id: str) -> Node | None:
    node = graph.nodes.get(finding_id)
    if node is not None and node.kind == NodeKind.FINDING:
        return node
    for candidate in graph.by_kind(NodeKind.FINDING):
        if (
            candidate.props.get("finding_id") == finding_id
            or candidate.props.get("key") == finding_id
        ):
            return candidate
    return None


def _techniques(sources: Iterator[dict[str, Any]]) -> list[str]:
    found: list[str] = []
    for props in sources:
        for key in ("technique", "mitre", "mitre_attack"):
            raw = props.get(key)
            values: list[str]
            if isinstance(raw, str):
                values = [raw]
            elif isinstance(raw, (list, tuple)):
                values = [str(item) for item in raw]
            else:
                continue
            for value in values:
                matches = _MITRE_PATTERN.findall(value.upper())
                tokens = matches or ([value.strip().upper()] if value.strip() else [])
                for token in tokens:
                    if token not in found:
                        found.append(token)
    return found


def _severity(sources: list[dict[str, Any]]) -> tuple[str, Severity | None, bool]:
    saw_invalid = False
    for props in sources:
        raw = props.get("severity")
        if raw is None:
            continue
        if isinstance(raw, str) and raw.strip():
            try:
                severity = Severity(raw.strip().lower())
            except ValueError:
                saw_invalid = True
                continue
            return severity.value, severity, False
        saw_invalid = True
    return "unknown", None, saw_invalid


def _what_was_exploited(sources: list[dict[str, Any]], graph: KnowledgeGraph, finding: Node) -> str:
    for props in sources:
        for key in ("what_was_exploited", "summary", "description", "exploited", "finding"):
            value = props.get(key)
            if isinstance(value, str) and value.strip():
                return value.strip()
    for neighbor in _linked_nodes(graph, finding):
        if neighbor.label.strip():
            return neighbor.label.strip()
    return "unknown"


def _evidence_refs(finding: Node) -> list[str]:
    refs: list[str] = []
    for key in ("evidence_refs", "evidence_ids", "evidence"):
        value = finding.props.get(key)
        if isinstance(value, str) and value.strip():
            candidates = [value.strip()]
        elif isinstance(value, (list, tuple)):
            candidates = [str(item).strip() for item in value if str(item).strip()]
        else:
            continue
        for candidate in candidates:
            if candidate not in refs:
                refs.append(candidate)
    return refs


def _dedupe(items: list[str]) -> list[str]:
    out: list[str] = []
    for item in items:
        if item not in out:
            out.append(item)
    return out


def build_remediation_brief(
    graph: KnowledgeGraph, finding_id: str, workspace: Any = None
) -> dict[str, Any]:
    """Build a deterministic remediation brief for one FINDING node."""
    finding = _find_finding(graph, finding_id)
    if finding is None:
        return {"error": f"finding not found: {finding_id}", "finding_id": finding_id}

    unknowns: list[str] = []
    title = (finding.label or "").strip()
    if not title:
        raw_title = finding.props.get("title")
        title = raw_title.strip() if isinstance(raw_title, str) and raw_title.strip() else ""
    if not title:
        title = "unknown"
        unknowns.append("title")

    sources = list(_prop_sources(graph, finding))
    severity_text, severity, invalid_severity = _severity(sources)
    if severity is None:
        unknowns.append("severity")

    exploited = _what_was_exploited(sources, graph, finding)
    if exploited == "unknown":
        unknowns.append("what_was_exploited")

    techniques = _techniques(iter(sources))
    if not techniques:
        unknowns.append("technique")

    evidence_refs = _evidence_refs(finding)
    if not evidence_refs:
        unknowns.append("evidence_refs")

    # Canonical verdict (finding file / artifact registry) wins over the
    # PoC ``validated`` flag; a bare graph prop never counts as verified.
    verification = derive_verification(graph, finding, workspace=workspace)
    verification_status = verification["status"]
    poc_validated = verification["poc_validated"]
    poc_validation = (
        "validated" if poc_validated is True else "failed" if poc_validated is False else "unknown"
    )
    if verification["canonical_status"] is None:
        unknowns.append("verification_status")
    evidence_status = (
        "verified" if verification_status == "verified" and evidence_refs else "unverified"
    )

    mitigations: list[str] = []
    for technique in techniques:
        mitigations.extend(_MITIGATION_TEMPLATES.get(technique, []))
    for technique in techniques:
        if technique not in _MITIGATION_TEMPLATES:
            unknowns.append(f"mitigation_template: no template for {technique}")
    if not mitigations:
        mitigations = list(_SEVERITY_MITIGATIONS.get(severity_text, _GENERIC_MITIGATIONS))

    if severity is None:
        priority = "unknown"
        unknowns.append("priority")
    else:
        priority = _PRIORITY_BY_SEVERITY[severity]

    verify_instructions = (
        "Only re-run the exploit vector if the retest is within the confirmed RoE scope "
        "and you have explicit operator authorization for it; otherwise verify by "
        "configuration or log review instead of re-exploiting. When authorized, re-run "
        "the same exploit vector against the affected target, then record the result with "
        + (
            f"decepticon.tools.reporting.retest.record_finding_retest(finding_id={verification['canonical_id']!r}). "
            if str(verification["canonical_id"]).startswith("FIND-")
            else "the canonical finding id once the finding file or artifact registry links this PoC result. "
        )
        + "Use verdict 'fixed' only with a comparable environment, a working negative control, "
        "and evidence; otherwise record 'reproduced' or 'inconclusive'."
    )

    return {
        "finding_id": finding.id,
        "title": title,
        "severity": severity_text,
        "what_was_exploited": exploited,
        "recommended_mitigations": _dedupe(mitigations),
        "priority": priority,
        "verify_instructions": verify_instructions,
        "evidence_refs": evidence_refs,
        "verification_status": verification_status,
        "poc_validation": poc_validation,
        "evidence_status": evidence_status,
        "unknowns": _dedupe(unknowns),
    }


@tool
def remediation_brief(finding_id: str) -> str:
    """Build a remediation brief for one finding from the knowledge graph.

    Reads the ``FINDING`` node (and linked vulnerability details) and returns
    deterministic fields: ``finding_id``, ``title``, ``severity``,
    ``what_was_exploited``, ``recommended_mitigations``, ``priority``,
    ``verify_instructions``, ``evidence_refs``, ``verification_status``,
    ``poc_validation``, ``evidence_status`` and ``unknowns``. Only linked
    ``VULNERABILITY`` nodes enrich the brief. ``verification_status`` is the
    canonical verifier verdict (finding file / artifact registry) or
    ``"unknown"``; the PoC ``validated`` flag is reported separately as
    ``poc_validation`` and never upgrades the canonical status. Unverified
    findings are marked ``evidence_status="unverified"`` so generic template
    advice is distinguishable from advice backed by verified evidence.

    Missing fields are returned as explicit ``unknown`` values (or empty
    ``evidence_refs``) and named in ``unknowns`` — the brief never invents
    evidence or mitigations. Verification points at the existing retest flow
    (``record_finding_retest``).

    Args:
        finding_id: ID of the FINDING node (or its explicit finding key).

    Returns:
        JSON remediation brief, or a structured error object.
    """
    try:
        graph, _ = _load()
        brief = build_remediation_brief(graph, finding_id)
    except Exception as exc:  # noqa: BLE001 — tool must return structured errors
        return _json({"error": f"remediation brief failed: {exc}", "finding_id": finding_id})
    return _json(brief)


__all__ = ["build_remediation_brief", "remediation_brief"]
