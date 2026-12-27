"""Draft Sigma detection rules from verified FINDING nodes.

Generation is deterministic and template-filled: every selection clause comes
from evidence fields recorded on the finding (directly or on a linked
``VULNERABILITY`` node — other linked node kinds are ignored). Eligibility
uses the shared verdict derivation (canonical verifier verdict, or PoC
``validated`` with ``output_hash`` lineage); a bare agent-written
``verification_status`` prop never suffices. Missing
indicators or an unknown logsource likewise return a structured
``cannot_draft`` error with reasons — the draft never invents indicators or
extra evidence.
"""

from __future__ import annotations

import json
import re
import uuid
from collections.abc import Iterator
from typing import Any

import yaml
from langchain_core.tools import tool

from decepticon.tools.defense._verification import defense_eligible, derive_verification
from decepticon.tools.research._state import _json, _load
from decepticon_core.types.kg import EdgeKind, KnowledgeGraph, Node, NodeKind, Severity

_MITRE_PATTERN = re.compile(r"T\d{4}(?:\.\d{3})?")

# Only defaults that are valid Sigma taxonomy (product/category pairs other
# Sigma tooling accepts). Techniques without a default here require the
# caller to specify a logsource explicitly.
_LOGS_SOURCES_BY_TECHNIQUE: dict[str, dict[str, str]] = {
    "T1059": {"product": "windows", "category": "process_creation"},
    "T1059.001": {"product": "windows", "category": "process_creation"},
    "T1486": {"product": "windows", "category": "file_event"},
}

# Attacker-side observables only, allowlisted per logsource category. A
# denylist misses spellings such as DestinationIp / TargetUserName /
# DestinationHostname / c-uri, which are usually scanner-recorded target
# identifiers: copying them into a selection matches the target rather
# than the attack and leaks target identifiers into the SIEM. Fields are
# also checked against the chosen logsource, so e.g. a file_event rule
# cannot select on CommandLine (it would never fire).
_CATEGORY_FIELDS: dict[str, frozenset[str]] = {
    "process_creation": frozenset(
        {"Image", "OriginalFileName", "CommandLine", "ParentImage", "ParentCommandLine", "Hashes"}
    ),
    "file_event": frozenset({"TargetFilename", "SourceImage", "TargetObject", "Hashes"}),
}
_ALL_CATEGORY_FIELDS = frozenset().union(*_CATEGORY_FIELDS.values())

_FLAT_INDICATOR_FIELDS: dict[str, tuple[str, str]] = {
    "command_line": ("CommandLine", "contains"),
    "process_name": ("Image", "endswith"),
    "image": ("Image", "endswith"),
    "file_name": ("TargetFilename", "endswith"),
    "filename": ("TargetFilename", "endswith"),
    "sha256": ("Hashes", "contains"),
}

_INDICATOR_CONTAINER_KEYS = ("indicators", "iocs", "evidence_indicators")
_SUPPORTED_MODIFIERS = frozenset({"", "equals", "contains", "startswith", "endswith"})

_LEVEL_BY_SEVERITY: dict[Severity, str] = {
    Severity.CRITICAL: "critical",
    Severity.HIGH: "high",
    Severity.MEDIUM: "medium",
    Severity.LOW: "low",
    Severity.INFO: "informational",
}


def _prop_sources(graph: KnowledgeGraph, finding: Node) -> Iterator[dict[str, Any]]:
    yield finding.props
    for edge, neighbor in graph.neighbors(finding.id, direction="out"):
        if edge.kind in (EdgeKind.VALIDATES, EdgeKind.MAPS_TO) and (
            neighbor.kind == NodeKind.VULNERABILITY
        ):
            yield neighbor.props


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


def _techniques(sources: list[dict[str, Any]]) -> list[str]:
    found: list[str] = []
    for props in sources:
        for key in ("technique_id", "technique", "mitre", "mitre_techniques", "mitre_attack"):
            raw = props.get(key)
            if isinstance(raw, str):
                values = [raw]
            elif isinstance(raw, (list, tuple)):
                values = [str(item) for item in raw]
            else:
                continue
            for value in values:
                for match in _MITRE_PATTERN.findall(value.upper()):
                    if match not in found:
                        found.append(match)
    return found


def _severity(sources: list[dict[str, Any]]) -> Severity | None:
    for props in sources:
        raw = props.get("severity")
        if isinstance(raw, str) and raw.strip():
            try:
                return Severity(raw.strip().lower())
            except ValueError:
                continue
    return None


def _normalize_indicator_value(value: Any) -> str | int | float | list[str | int | float] | None:
    if isinstance(value, bool):
        return None
    if isinstance(value, (int, float)):
        return value
    if isinstance(value, str):
        text = value.strip()
        return text or None
    if isinstance(value, (list, tuple)):
        items: list[str | int | float] = []
        for item in value:
            normalized = _normalize_indicator_value(item)
            if normalized is None or isinstance(normalized, list):
                return None
            items.append(normalized)
        return items or None
    return None


def _as_mapping(raw: Any) -> dict[str, Any] | None:
    """Decode a mapping prop that may have been JSON-serialised by the KG layer.

    ``KGStore._flatten_props`` JSON-serialises nested dicts, so indicators /
    logsource read back from Neo4j arrive as JSON strings; decode those
    instead of rejecting them as non-mappings.
    """
    if isinstance(raw, dict):
        return raw
    if isinstance(raw, str) and raw.strip().startswith("{"):
        try:
            decoded = json.loads(raw)
        except json.JSONDecodeError:
            return None
        return decoded if isinstance(decoded, dict) else None
    return None


def _collect_indicators(
    sources: list[dict[str, Any]], allowed_fields: frozenset[str], category_label: str
) -> tuple[dict[str, Any], list[str]]:
    selection: dict[str, Any] = {}
    reasons: list[str] = []

    for props in sources:
        for container_key in _INDICATOR_CONTAINER_KEYS:
            raw = _as_mapping(props.get(container_key))
            if props.get(container_key) is None:
                continue
            if raw is None:
                reasons.append(f"{container_key} must be a mapping of Sigma field to value")
                continue
            for field, value in raw.items():
                if not isinstance(field, str) or not field.strip():
                    reasons.append("indicator field name must be a non-empty string")
                    continue
                field_name = field.strip()
                base_field, _, modifier = field_name.partition("|")
                if modifier not in _SUPPORTED_MODIFIERS:
                    reasons.append(f"unsupported Sigma modifier in indicator field: {field_name}")
                    continue
                if base_field.strip() not in allowed_fields:
                    reasons.append(
                        "indicator field is not an allowlisted attacker-side observable "
                        f"for logsource category {category_label}: {field_name}"
                    )
                    continue
                normalized = _normalize_indicator_value(value)
                if normalized is None:
                    reasons.append(f"invalid indicator value for field: {field_name}")
                    continue
                selection.setdefault(field_name, normalized)

        for flat_key, (field, modifier) in _FLAT_INDICATOR_FIELDS.items():
            raw = props.get(flat_key)
            if raw is None:
                continue
            if field not in allowed_fields:
                reasons.append(
                    f"indicator field is not valid for logsource category {category_label}: "
                    f"{flat_key} ({field})"
                )
                continue
            key = f"{field}|{modifier}" if modifier else field
            normalized = _normalize_indicator_value(raw)
            if normalized is None:
                reasons.append(f"invalid indicator value for field: {flat_key}")
                continue
            selection.setdefault(key, normalized)

    if not selection and not reasons:
        reasons.append("no evidence indicators on finding")
    return selection, reasons


def _logsource(
    sources: list[dict[str, Any]],
    techniques: list[str],
    service: str,
) -> tuple[dict[str, str] | None, list[str]]:
    base: dict[str, str] | None = None
    for props in sources:
        raw = _as_mapping(props.get("logsource"))
        if isinstance(raw, dict) and raw:
            candidate: dict[str, str] = {}
            for key, value in raw.items():
                if isinstance(key, str) and isinstance(value, str) and value.strip():
                    candidate[key.strip()] = value.strip()
            if candidate:
                base = candidate
                break
    if base is None:
        for technique in techniques:
            mapped = _LOGS_SOURCES_BY_TECHNIQUE.get(technique)
            if mapped:
                base = dict(mapped)
                break
    service_clean = service.strip()
    if base is None and service_clean:
        base = {"service": service_clean}
    elif base is not None and service_clean:
        base = {**base, "service": service_clean}
    if base is None:
        return None, [
            "no logsource: set a finding logsource, pass logsource_service, "
            "or provide a technique with a default logsource"
        ]
    return base, []


def build_rule_draft(
    graph: KnowledgeGraph,
    finding_id: str,
    logsource_service: str = "",
    workspace: Any = None,
) -> dict[str, Any]:
    """Build a Sigma YAML draft from one FINDING node.

    Returns ``{"status": "drafted", "sigma": "...", "rule": {...}, ...}`` on
    success, or ``{"error": "cannot_draft", "reasons": [...]}`` when required
    evidence is missing.
    """
    finding = _find_finding(graph, finding_id)
    if finding is None:
        return {
            "error": "finding not found",
            "status": "cannot_draft",
            "finding_id": finding_id,
            "reasons": [f"finding not found: {finding_id}"],
        }

    # Eligibility comes from the shared verdict derivation: canonical
    # verifier verdict, or PoC validated=True with output_hash lineage.
    # A bare agent-written verification_status graph prop never suffices.
    verification = derive_verification(graph, finding, workspace=workspace)
    if not defense_eligible(verification):
        return {
            "error": "cannot_draft",
            "status": "cannot_draft",
            "finding_id": finding.id,
            "reasons": [
                "finding is not verified: canonical verdict or PoC "
                "validated+output_hash lineage required "
                "(verification_status prop alone is not accepted)"
            ],
        }

    sources = list(_prop_sources(graph, finding))
    # Fixed template title: finding labels often contain the target URL or
    # host, which must not leak into the rule (same reason as description).
    title = f"Detection draft for finding {finding.id}"

    techniques = _techniques(sources)
    logsource, logsource_reasons = _logsource(sources, techniques, logsource_service)
    category = logsource.get("category") if logsource else None
    allowed_fields = _CATEGORY_FIELDS.get(category or "", _ALL_CATEGORY_FIELDS)
    selection, reasons = _collect_indicators(sources, allowed_fields, category or "unspecified")
    reasons.extend(logsource_reasons)
    if reasons:
        return {
            "error": "cannot_draft",
            "status": "cannot_draft",
            "finding_id": finding.id,
            "reasons": reasons,
        }
    if logsource is None:
        return {
            "error": "cannot_draft",
            "status": "cannot_draft",
            "finding_id": finding.id,
            "reasons": logsource_reasons or ["no logsource"],
        }

    rule: dict[str, Any] = {
        "title": title,
        "id": str(
            uuid.uuid5(uuid.NAMESPACE_URL, f"https://decepticon.local/finding/{finding.id}/sigma")
        ),
        "status": "experimental",
    }
    # Fixed template only: finding/vulnerability prose can carry
    # credentials or target details that must not leak into a SIEM.
    rule["description"] = f"Experimental detection draft for finding {finding.id}."
    rule["logsource"] = logsource
    rule["detection"] = {"selection": selection, "condition": "selection"}
    if techniques:
        rule["tags"] = [f"attack.{technique.lower()}" for technique in techniques]
    severity = _severity(sources)
    if severity is not None:
        rule["level"] = _LEVEL_BY_SEVERITY[severity]

    lineage: dict[str, Any] = {
        "finding_id": finding.id,
        "verification_status": "verified",
        "verification_source": verification["source"],
        "evidence_source": "finding or linked VULNERABILITY nodes only",
    }
    if techniques:
        lineage["techniques"] = techniques
    header = f"# lineage: {json.dumps(lineage, sort_keys=True)}"
    sigma_text = f"{header}\n{yaml.safe_dump(rule, sort_keys=False, allow_unicode=True)}"

    # Reuse the existing Sigma coercion helper to ensure the YAML round-trips.
    from decepticon.tools.defense.tools import _coerce_sigma  # noqa: PLC0415

    try:
        parsed = _coerce_sigma(sigma_text)
    except Exception as exc:  # noqa: BLE001
        return {
            "error": "cannot_draft",
            "status": "cannot_draft",
            "finding_id": finding.id,
            "reasons": [f"drafted YAML failed to parse: {exc}"],
        }
    if parsed != rule:
        return {
            "error": "cannot_draft",
            "status": "cannot_draft",
            "finding_id": finding.id,
            "reasons": ["drafted YAML did not round-trip to the same rule"],
        }

    return {
        "status": "drafted",
        "finding_id": finding.id,
        "sigma": sigma_text,
        "rule": rule,
    }


@tool
def draft_detection_rule(finding_id: str, logsource_service: str = "") -> str:
    """Draft a Sigma detection rule from a verified FINDING node.

    Returns Sigma YAML text with a ``# lineage: {"finding_id": ...}`` header
    comment on success. Selection clauses come only from evidence indicators
    stored on the finding (or a linked vulnerability): the ``indicators`` /
    ``iocs`` / ``evidence_indicators`` mapping uses Sigma field names and
    modifiers directly, or attacker-side flat fields ``command_line``,
    ``process_name``, ``image``, ``file_name``, ``filename`` and ``sha256``
    may be used. Indicator fields are allowlisted per logsource category
    (``process_creation`` / ``file_event``); any other field — including
    target-asset spellings such as ``url``, ``DestinationIp`` or
    ``TargetUserName`` — is rejected.

    Missing indicators, a finding without a canonical verified verdict or
    PoC validated+output_hash lineage, or an unknown logsource
    returns a structured ``cannot_draft`` JSON error with ``reasons``; no
    indicators are fabricated.

    Args:
        finding_id: ID of the FINDING node (or its explicit finding key).
        logsource_service: Optional Sigma logsource service to add or override.

    Returns:
        Sigma YAML text, or a structured error JSON object.
    """
    try:
        graph, _ = _load()
        result = build_rule_draft(graph, finding_id, logsource_service=logsource_service)
    except Exception as exc:  # noqa: BLE001 — tool must return structured errors
        return _json(
            {
                "error": "cannot_draft",
                "status": "cannot_draft",
                "finding_id": finding_id,
                "reasons": [f"rule draft failed: {exc}"],
            }
        )
    if result.get("error"):
        return _json(result)
    return result["sigma"]


__all__ = ["build_rule_draft", "draft_detection_rule"]
