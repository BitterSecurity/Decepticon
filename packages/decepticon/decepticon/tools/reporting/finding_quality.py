"""Structural quality check for a canonical finding before reporting completes."""

# Deliberately no `from __future__ import annotations`: it stringifies the
# `ToolRuntime` annotation on `check_finding_report` below, and langchain's
# injected-argument detection reads the raw signature rather than resolving
# type hints. With a stringified annotation `runtime` is not recognised as an
# injected argument, so it is validated as a model-supplied argument instead
# of being passed through on the injection path.

import json
import logging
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

log = logging.getLogger(__name__)

_FINDING_PATH = re.compile(r"^findings/(FIND-\d{2,})\.md$")
_READABLE_PATH = re.compile(
    r"^findings/(critical|high|medium|low)_(\d{2,})_([a-z0-9]+(?:-[a-z0-9]+)*)\.md$"
)
_VERDICTS = {"verified", "false_positive", "unverified"}
_KINDS = {"vulnerability", "negative_result", "observation", "hypothesis"}
_SEVERITIES = {"critical", "high", "medium", "low", "informational"}
_CONFIDENCE = {
    "verified": "verified",
    "unverified": "unverified",
    "false_positive": "false-positive",
}


def check_finding_content(
    path: str, content: str, *, evidence_exists: Callable[[str], bool]
) -> list[str]:
    """Check machine-verifiable report invariants; never judge exploit truth."""
    return _check_finding(path, content, evidence_exists=evidence_exists)[0]


def _check_finding(
    path: str, content: str, *, evidence_exists: Callable[[str], bool]
) -> tuple[list[str], dict[str, Any]]:
    """Return ``(errors, frontmatter)``; frontmatter is empty when unparseable."""
    errors: list[str] = []
    match = _FINDING_PATH.fullmatch(path)
    readable = _READABLE_PATH.fullmatch(path)
    if match is None and readable is None:
        return [
            "path must be findings/{severity}_{number}_{title}.md or legacy findings/FIND-NNN.md"
        ], {}
    lines = content.splitlines()
    if not lines or lines[0] != "---":
        return ["finding must have YAML frontmatter"], {}
    try:
        end = lines.index("---", 1)
        metadata = yaml.load("\n".join(lines[1:end]), Loader=_FrontmatterLoader)
    except (ValueError, yaml.YAMLError) as exc:
        return [f"invalid YAML frontmatter: {exc}"], {}
    if not isinstance(metadata, dict):
        return ["frontmatter must be a mapping"], {}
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


def _emit_finding_telemetry(
    metadata: dict[str, Any], workspace: Any, reported: set[tuple[str, str, str]]
) -> None:
    """Record one structurally valid vulnerability finding; never raise.

    Every reported finding passes this check, so it is the reporter path's one
    deterministic signal. Only the classification leaves the process, never
    the title, body, path or evidence. ``reported`` suppresses repeat checks of
    a finding whose verdict has not changed.
    """
    try:
        if metadata.get("result_kind", "vulnerability") != "vulnerability":
            return
        confidence = _CONFIDENCE[metadata["verification_status"]]
        key = (str(workspace), str(metadata.get("id")), confidence)
        if key in reported:
            return
        severity = str(metadata.get("severity") or "").lower()
        if severity not in _SEVERITIES:
            score = metadata.get("cvss_score")
            band = severity_band(float(score)).lower() if score is not None else ""
            severity = "informational" if band == "none" else band
        from decepticon.telemetry.sink import get_sink

        get_sink().record_finding(
            severity=None if confidence == "false-positive" else severity or None,
            cwe=_id_values(metadata, "cwe"),
            mitre=_id_values(metadata, "mitre", "mitre_techniques"),
            confidence=confidence,
            agent="finding_reporter",
        )
        reported.add(key)
    except Exception:  # noqa: BLE001 — telemetry must never break the tool
        log.debug("finding telemetry failed; continuing", exc_info=True)


def build_finding_quality_tool(backend: Any) -> BaseTool:
    """Bind the structural checker to the active engagement's filesystem."""
    reported: set[tuple[str, str, str]] = set()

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

        errors, metadata = _check_finding(path, result.file_data["content"], evidence_exists=exists)
        if not errors:
            _emit_finding_telemetry(metadata, runtime.state.get("workspace_path"), reported)
        return json.dumps({"valid": not errors, "errors": errors})

    return check_finding_report
