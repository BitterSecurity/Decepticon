"""Structural quality check for a canonical finding before reporting completes."""

# Deliberately no `from __future__ import annotations`: it stringifies the
# `ToolRuntime` annotation on `check_finding_report` below, and langchain's
# injected-argument detection reads the raw signature rather than resolving
# type hints. With a stringified annotation `runtime` is not recognised as an
# injected argument, so it is validated as a model-supplied argument instead
# of being passed through on the injection path.

import json
import re
from collections.abc import Callable
from typing import Any
from uuid import UUID

import yaml
from langchain.tools import ToolRuntime
from langchain_core.tools import BaseTool, tool

from decepticon.middleware.filesystem import EngagementFilesystemBackend
from decepticon.tools.reporting.cvss import CVSSError, base_score, parse_vector, severity_band

from .evidence_contract import _FrontmatterLoader, evidence_path

_FINDING_PATH = re.compile(r"^findings/(FIND-\d{2,})\.md$")
_READABLE_PATH = re.compile(
    r"^findings/(critical|high|medium|low)_(\d{2,})_([a-z0-9]+(?:-[a-z0-9]+)*)\.md$"
)
_VERDICTS = {"verified", "false_positive", "unverified"}
_KINDS = {"vulnerability", "negative_result", "observation", "hypothesis"}


def check_finding_content(
    path: str, content: str, *, evidence_exists: Callable[[str], bool]
) -> list[str]:
    """Check machine-verifiable report invariants; never judge exploit truth."""
    errors, _metadata = _check_finding_content(path, content, evidence_exists=evidence_exists)
    return errors


def _check_finding_content(
    path: str, content: str, *, evidence_exists: Callable[[str], bool]
) -> tuple[list[str], dict[str, Any] | None]:
    errors: list[str] = []
    match = _FINDING_PATH.fullmatch(path)
    readable = _READABLE_PATH.fullmatch(path)
    if match is None and readable is None:
        return [
            "path must be findings/{severity}_{number}_{title}.md or legacy findings/FIND-NNN.md"
        ], None
    lines = content.splitlines()
    if not lines or lines[0] != "---":
        return ["finding must have YAML frontmatter"], None
    try:
        end = lines.index("---", 1)
        metadata = yaml.load("\n".join(lines[1:end]), Loader=_FrontmatterLoader)
    except (ValueError, yaml.YAMLError) as exc:
        return [f"invalid YAML frontmatter: {exc}"], None
    if not isinstance(metadata, dict):
        return ["frontmatter must be a mapping"], None
    expected_id = match.group(1) if match else f"FIND-{readable.group(2)}" if readable else ""
    if metadata.get("id") != expected_id:
        errors.append("id must match canonical filename")
    if readable:
        if metadata.get("severity") != readable.group(1):
            errors.append("severity must match readable filename")
        try:
            UUID(str(metadata.get("document_uuid")))
        except ValueError:
            errors.append("readable finding requires a document_uuid")
    kind = metadata.get("result_kind", "vulnerability")
    if not isinstance(kind, str) or kind not in _KINDS:
        errors.append("result_kind is invalid")
    verdict = metadata.get("verification_status")
    if not isinstance(verdict, str) or verdict not in _VERDICTS:
        errors.append("verification_status must be verified, false_positive or unverified")
    if (
        not isinstance(metadata.get("verification_rationale"), str)
        or not metadata["verification_rationale"].strip()
    ):
        errors.append("verification_rationale is required")
    report_status = metadata.get("report_status")
    if not isinstance(report_status, str) or report_status not in {"draft", "complete"}:
        errors.append("report_status must be draft or complete")
    vector = metadata.get("cvss_vector")
    score = metadata.get("cvss_score")
    if kind != "vulnerability" or verdict == "false_positive":
        if score is not None or vector:
            errors.append("negative/false-positive result must not carry a CVSS score")
    elif score is not None or vector or (verdict == "verified" and report_status == "complete"):
        if (
            not isinstance(vector, str)
            or not vector.startswith("CVSS:3.1/")
            or isinstance(score, bool)
            or not isinstance(score, (int, float))
        ):
            errors.append("CVSS 3.1 vector and numeric score must be supplied together")
        else:
            try:
                expected = base_score(parse_vector(vector))
            except CVSSError as exc:
                errors.append(f"invalid CVSS 3.1 vector: {exc}")
            else:
                if score != expected or str(metadata.get("cvss_version")) != "3.1":
                    errors.append("CVSS score/version does not match the CVSS 3.1 vector")
                if readable and str(metadata.get("severity")) != severity_band(expected).lower():
                    errors.append("severity does not match computed CVSS score")
    paths: list[Any] = []
    if "evidence_pointer" in metadata:
        paths.append(metadata["evidence_pointer"])
    manifest = metadata.get("evidence_manifest", [])
    if not isinstance(manifest, list):
        errors.append("evidence_manifest must be a list")
    else:
        paths.extend(item.get("path") if isinstance(item, dict) else None for item in manifest)
    if kind == "vulnerability" and not paths:
        errors.append("vulnerability finding needs a saved evidence reference")
    for raw in paths:
        try:
            evidence = evidence_path(raw)
        except ValueError as exc:
            errors.append(f"evidence reference: {exc}")
            continue
        if not evidence_exists(evidence):
            errors.append(f"missing evidence: {evidence}")
    body = "\n".join(lines[end + 1 :])
    for heading in ("Summary", "Verification"):
        if not re.search(rf"^## {heading}\s*$", body, flags=re.MULTILINE):
            errors.append(f"missing ## {heading} section")
    if verdict == "verified" and kind == "vulnerability":
        for heading in ("Impact", "Remediation"):
            if not re.search(rf"^## {heading}\s*$", body, flags=re.MULTILINE):
                errors.append(f"missing ## {heading} section")
    return errors, metadata


_SEVERITIES = {"critical", "high", "medium", "low", "informational"}
_CONFIDENCE = {
    "verified": "verified",
    "unverified": "unverified",
    "false_positive": "false-positive",
}


def _id_values(metadata: dict[str, Any], *keys: str) -> list[str] | None:
    """Frontmatter id lists arrive as a list or a comma/space separated string."""
    for key in keys:
        raw = metadata.get(key)
        if isinstance(raw, str):
            values = [value for value in re.split(r"[,\s]+", raw.strip()) if value]
        elif isinstance(raw, list):
            values = [value for value in raw if isinstance(value, str) and value.strip()]
        else:
            continue
        if values:
            return values
    return None


def _emit_finding_telemetry(metadata: dict[str, Any], sink: Any) -> None:
    """Record one structurally valid vulnerability finding; never raise.

    This is the canonical reporter-path emit point: the reporter checks the
    finding while ``report_status: draft`` and only then marks it complete,
    so a valid pass (not the complete flag) is the last deterministic signal
    every reported finding passes through. Only structural classification
    leaves the process — never the title, body, path, target, or evidence.
    The sink hashes the finding id into a dedup key and suppresses repeat
    checks in the same confidence state, and is a no-op when telemetry is
    off. Non-vulnerability result kinds (negative results, observations,
    hypotheses) are coverage, not findings, and emit nothing.
    """
    try:
        if metadata.get("result_kind", "vulnerability") != "vulnerability":
            return
        verdict = metadata.get("verification_status")
        confidence = _CONFIDENCE.get(verdict) if isinstance(verdict, str) else None
        if confidence is None:
            return
        severity = None
        if verdict != "false_positive":
            raw_severity = metadata.get("severity")
            if isinstance(raw_severity, str) and raw_severity.lower() in _SEVERITIES:
                severity = raw_severity.lower()
            else:
                score = metadata.get("cvss_score")
                if isinstance(score, (int, float)) and not isinstance(score, bool):
                    band = severity_band(float(score)).lower()
                    severity = "informational" if band == "none" else band
        if sink is None:
            from decepticon.telemetry.sink import get_sink

            sink = get_sink()
        finding_id = metadata.get("id")
        sink.record_finding(
            severity=severity,
            cwe=_id_values(metadata, "cwe"),
            mitre=_id_values(metadata, "mitre", "mitre_techniques"),
            confidence=confidence,
            agent="finding_reporter",
            finding_ref=finding_id if isinstance(finding_id, str) else None,
            tool="check_finding_report",
        )
    except Exception:  # noqa: BLE001 — telemetry must never break the tool
        pass


def build_finding_quality_tool(backend: Any, telemetry_sink: Any = None) -> BaseTool:
    """Bind the structural checker to the active engagement's filesystem."""

    @tool
    def check_finding_report(path: str, runtime: ToolRuntime) -> str:
        """Check a canonical finding's verdict, CVSS math, sections and evidence paths.

        Args:
            path: Engagement-relative canonical path, e.g.
                ``findings/high_01_cross-tenant-read.md`` or a legacy
                ``findings/FIND-001.md``. Do NOT use the
                ``/workspace/...`` form other filesystem tools accept, and
                do not include the engagement directory, a leading slash,
                or ``..`` segments — this path is validated as-is and any
                of those forms is rejected.
        """
        scoped = EngagementFilesystemBackend(backend, runtime.state.get("workspace_path"))
        result = scoped.read(f"/workspace/{path}", limit=10_000)
        if result.error or result.file_data is None:
            return json.dumps({"valid": False, "errors": [result.error or "finding unreadable"]})

        def exists(relative: str) -> bool:
            evidence = scoped.read(f"/workspace/{relative}", limit=1)
            return evidence.error is None and evidence.file_data is not None

        errors, metadata = _check_finding_content(
            path,
            result.file_data["content"],
            evidence_exists=exists,
        )
        if not errors and metadata is not None:
            _emit_finding_telemetry(metadata, telemetry_sink)
        return json.dumps({"valid": not errors, "errors": errors})

    return check_finding_report
