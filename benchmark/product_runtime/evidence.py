from __future__ import annotations

import hashlib
import json
import os
import re
import statistics
from pathlib import Path, PurePosixPath
from typing import Any, Literal, Mapping

from pydantic import BaseModel, ConfigDict, Field, field_validator, model_validator

from benchmark.product_runtime.metrics import PHASE_METRICS, MetricValue, PhaseName
from benchmark.product_runtime.ownership import OwnershipInventory


class EvidenceError(ValueError):
    pass


class EvidenceModel(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True, populate_by_name=True)


FailureCode = Literal[
    "PRECONDITION",
    "HOST_NOISE",
    "TERMINATED",
    "PRODUCT_STARTUP",
    "PRODUCT_BEHAVIOR",
    "REPLAY_MISMATCH",
    "OWNERSHIP_INCOMPLETE",
    "MEASUREMENT_INCOMPLETE",
    "DATA_INTEGRITY",
    "CLEANUP_INCOMPLETE",
    "RUNNER_BUG",
]


class FailureRecord(EvidenceModel):
    code: FailureCode
    phase: str
    retryable: bool
    message: str
    evidence_ref: str
    cleanup_state: Literal["complete", "preserved", "incomplete"]

    @model_validator(mode="after")
    def only_host_noise_is_retryable(self) -> FailureRecord:
        if self.retryable != (self.code == "HOST_NOISE"):
            raise ValueError("only HOST_NOISE may be retryable")
        return self


class CorrectnessEvidence(EvidenceModel):
    history: bool
    tool_call: bool
    artifact: bool
    interrupt: bool
    reattach: bool
    resume: bool
    mcp: bool
    resumer: bool
    shutdown: bool
    ownership: bool
    data_integrity: bool


class PhaseMetricRecord(EvidenceModel):
    phase: PhaseName
    metrics: dict[str, MetricValue]

    @model_validator(mode="after")
    def exact_phase_metrics(self) -> PhaseMetricRecord:
        expected = PHASE_METRICS[self.phase]
        if set(self.metrics) != expected:
            raise ValueError(f"phase has wrong metrics: {self.phase}")
        return self


class AttemptRecord(EvidenceModel):
    attempt_id: str
    implementation: str
    warmup: bool
    trial_index: int | None = Field(default=None, ge=1, le=5)
    eligible: bool
    replacement_of: str | None = None
    failure: FailureRecord | None = None
    ownership: OwnershipInventory | None = None
    phases: list[PhaseMetricRecord]
    correctness: CorrectnessEvidence | None = None

    @model_validator(mode="after")
    def consistent_eligibility(self) -> AttemptRecord:
        if self.warmup and self.trial_index is not None:
            raise ValueError("warmup has no trial_index")
        if not self.warmup and self.trial_index is None:
            raise ValueError("measured attempt requires trial_index")
        if self.eligible:
            if self.failure is not None:
                raise ValueError("eligible attempt cannot have failure")
            if self.ownership is None:
                raise ValueError("eligible attempt requires ownership inventory")
            if self.correctness is None or not all(self.correctness.model_dump().values()):
                raise ValueError("eligible attempt requires all correctness checks")
            if [record.phase for record in self.phases] != list(PHASE_METRICS):
                raise ValueError("eligible attempt requires every phase in scenario order")
            if any(
                metric.status != "valid"
                for record in self.phases
                for metric in record.metrics.values()
            ):
                raise ValueError("eligible attempt requires valid metrics")
        elif self.failure is None:
            raise ValueError("ineligible attempt requires failure")
        return self


class FileBackupSubcheck(EvidenceModel):
    status: Literal["pass", "fail", "not_run"]
    satisfies_whole_product: Literal[False]


ArtifactKind = Literal["ownership", "samples", "events", "log", "environment"]


class ArtifactRecord(EvidenceModel):
    path: str
    kind: ArtifactKind
    sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    size_bytes: int = Field(ge=0)

    @field_validator("path")
    @classmethod
    def safe_relative_path(cls, value: str) -> str:
        path = PurePosixPath(value)
        if (
            not value
            or path.is_absolute()
            or path == PurePosixPath(".")
            or ".." in path.parts
            or "\\" in value
        ):
            raise ValueError("artifact path must be a safe relative POSIX path")
        return value


class ResolvedImage(EvidenceModel):
    reference: str
    digest: str = Field(pattern=r"^sha256:[0-9a-f]{64}$")


class EnvironmentProvenance(EvidenceModel):
    os_name: str
    kernel_release: str
    architecture: str
    docker_server: str
    docker_compose: str
    cgroup_version: Literal["v2"]
    launcher_path: str
    launcher_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    engine_mode: Literal["dedicated_per_attempt"]
    engine_data_root: str
    docker_endpoint: str
    resolved_images: list[ResolvedImage]

    @field_validator("launcher_path", "engine_data_root")
    @classmethod
    def absolute_path(cls, value: str) -> str:
        if not Path(value).is_absolute():
            raise ValueError("provenance paths must be absolute")
        return value

    @model_validator(mode="after")
    def complete_engine_identity(self) -> EnvironmentProvenance:
        if not self.docker_endpoint.startswith("unix:///"):
            raise ValueError("dedicated engine endpoint must be an absolute unix socket")
        references = [image.reference for image in self.resolved_images]
        if not references or len(references) != len(set(references)):
            raise ValueError("resolved image references must be nonempty and unique")
        return self


class RunManifest(EvidenceModel):
    schema_id: Literal["decepticon.product-runtime-evidence/v1"] = Field(
        default="decepticon.product-runtime-evidence/v1", alias="schema"
    )
    run_id: str = Field(pattern=r"^[A-Za-z0-9][A-Za-z0-9_-]{0,127}$")
    mode: Literal["baseline"] = "baseline"
    claim_scope: Literal["python_langgraph_baseline_only"] = "python_langgraph_baseline_only"
    grounding_commit: str = Field(pattern=r"^[0-9a-f]{40}$")
    source_commit: str = Field(pattern=r"^[0-9a-f]{40}$")
    source_dirty: Literal[False]
    source_delta_paths: list[str]
    implementation_id: str
    scenario_id: str
    implementation_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    scenario_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    environment: EnvironmentProvenance
    artifacts: list[ArtifactRecord]
    attempts: list[AttemptRecord]
    file_backup: FileBackupSubcheck
    whole_product_complete: Literal[False]

    @model_validator(mode="after")
    def complete_provenance(self) -> RunManifest:
        paths = [artifact.path for artifact in self.artifacts]
        if len(paths) != len(set(paths)):
            raise ValueError("artifact paths must be unique")
        required_kinds = {"ownership", "samples", "events", "log", "environment"}
        kinds = {artifact.kind for artifact in self.artifacts}
        if not required_kinds.issubset(kinds):
            raise ValueError(
                f"artifact inventory is missing required kinds: {sorted(required_kinds - kinds)}"
            )
        return self


def _quartiles(values: list[int | float]) -> tuple[float, float]:
    ordered = sorted(values)
    midpoint = len(ordered) // 2
    lower = ordered[:midpoint]
    upper = ordered[-midpoint:]
    return float(statistics.median(lower)), float(statistics.median(upper))


def summarize_baseline(manifest: RunManifest) -> dict[str, Any]:
    ids = [attempt.attempt_id for attempt in manifest.attempts]
    if len(ids) != len(set(ids)):
        raise EvidenceError("attempt ids must be unique")
    by_id = {attempt.attempt_id: attempt for attempt in manifest.attempts}
    product_failures = [
        attempt
        for attempt in manifest.attempts
        if attempt.failure is not None and attempt.failure.code != "HOST_NOISE"
    ]
    if product_failures:
        raise EvidenceError(
            "baseline contains a product failure: "
            + ", ".join(attempt.attempt_id for attempt in product_failures)
        )
    for record in manifest.attempts:
        if record.replacement_of is None:
            continue
        replaced = by_id.get(record.replacement_of)
        if (
            replaced is None
            or replaced.failure is None
            or replaced.failure.code != "HOST_NOISE"
            or not replaced.failure.retryable
        ):
            raise EvidenceError("replacement lineage must target a retryable HOST_NOISE attempt")

    warmups = [attempt for attempt in manifest.attempts if attempt.warmup and attempt.eligible]
    measured = [attempt for attempt in manifest.attempts if not attempt.warmup and attempt.eligible]
    if len(warmups) != 1:
        raise EvidenceError("baseline requires one eligible warmup")
    if len(measured) != 5:
        raise EvidenceError("baseline requires five eligible measured trials")
    if [attempt.trial_index for attempt in measured] != list(range(1, 6)):
        raise EvidenceError("eligible trials must be ordered 1..5")

    phase_metrics = [
        {
            f"{record.phase}.{name}": metric
            for record in attempt.phases
            for name, metric in record.metrics.items()
        }
        for attempt in measured
    ]
    metric_names = set(phase_metrics[0])
    if any(set(attempt_metrics) != metric_names for attempt_metrics in phase_metrics):
        raise EvidenceError("eligible trials must contain the same phase metrics")
    metrics: dict[str, dict[str, object]] = {}
    for name in sorted(metric_names):
        units = {attempt_metrics[name].unit for attempt_metrics in phase_metrics}
        if len(units) != 1:
            raise EvidenceError(f"eligible metric units differ: {name}")
        values = [attempt_metrics[name].value for attempt_metrics in phase_metrics]
        if any(value is None for value in values):
            raise EvidenceError(f"eligible metric is missing: {name}")
        numeric = [value for value in values if value is not None]
        q1, q3 = _quartiles(numeric)
        metrics[name] = {
            "unit": phase_metrics[0][name].unit,
            "values": numeric,
            "minimum": min(numeric),
            "median": statistics.median(numeric),
            "maximum": max(numeric),
            "iqr": q3 - q1,
        }
    failed = [attempt.attempt_id for attempt in manifest.attempts if not attempt.eligible]
    return {
        "schema": "decepticon.product-runtime-summary/v1",
        "run_id": manifest.run_id,
        "claim_scope": manifest.claim_scope,
        "grounding_commit": manifest.grounding_commit,
        "source_commit": manifest.source_commit,
        "source_dirty": manifest.source_dirty,
        "source_delta_paths": manifest.source_delta_paths,
        "environment": manifest.environment.model_dump(mode="json"),
        "ownership": {
            attempt.attempt_id: attempt.ownership.model_dump(mode="json")
            for attempt in manifest.attempts
            if attempt.ownership is not None
        },
        "artifacts": [artifact.model_dump(mode="json") for artifact in manifest.artifacts],
        "warmup_count": len(warmups),
        "eligible_trial_ids": [attempt.attempt_id for attempt in measured],
        "failed_attempt_ids": failed,
        "metrics": metrics,
        "whole_product_complete": False,
        "file_backup_satisfies_whole_product": False,
    }


def _canonical_json(value: object) -> bytes:
    return (json.dumps(value, indent=2, sort_keys=True) + "\n").encode()


def _write_durable(path: Path, data: bytes) -> None:
    with path.open("xb") as handle:
        handle.write(data)
        handle.flush()
        os.fsync(handle.fileno())


def _digest(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def _validate_artifact_payloads(
    manifest: RunManifest, artifact_payloads: Mapping[str, bytes]
) -> None:
    records = {artifact.path: artifact for artifact in manifest.artifacts}
    if set(records) != set(artifact_payloads):
        raise EvidenceError("artifact payload inventory does not match manifest")
    for path, payload in artifact_payloads.items():
        record = records[path]
        if (
            len(payload) != record.size_bytes
            or hashlib.sha256(payload).hexdigest() != record.sha256
        ):
            raise EvidenceError(f"artifact payload does not match manifest: {path}")


def finalize_run(
    output_root: Path,
    manifest: RunManifest,
    *,
    artifact_payloads: Mapping[str, bytes],
) -> Path:
    final = output_root / manifest.run_id
    partial = output_root / f"{manifest.run_id}.partial"
    if final.exists() or partial.exists():
        raise EvidenceError(f"run already exists: {manifest.run_id}")
    _validate_artifact_payloads(manifest, artifact_payloads)
    partial.mkdir(mode=0o700)
    summary = summarize_baseline(manifest)
    _write_durable(
        partial / "manifest.json",
        _canonical_json(manifest.model_dump(mode="json", by_alias=True)),
    )
    _write_durable(partial / "summary.json", _canonical_json(summary))
    for artifact in manifest.artifacts:
        target = partial / artifact.path
        target.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        _write_durable(target, artifact_payloads[artifact.path])
        os.chmod(target, 0o600)
    signed_paths = ["manifest.json", "summary.json", *sorted(artifact_payloads)]
    hashes = "".join(f"{_digest(partial / name)}  {name}\n" for name in signed_paths)
    _write_durable(partial / "sha256sums.txt", hashes.encode())
    os.rename(partial, final)
    return final


def verify_run(run_dir: Path) -> RunManifest:
    root = run_dir.resolve(strict=True)
    if run_dir.is_symlink():
        raise EvidenceError("run directory must not be a symlink")
    actual_files: set[str] = set()
    for entry in root.rglob("*"):
        if entry.is_symlink():
            raise EvidenceError(f"evidence contains symlink: {entry.relative_to(root)}")
        if entry.is_file():
            actual_files.add(entry.relative_to(root).as_posix())
    hashes = run_dir / "sha256sums.txt"
    if not hashes.is_file():
        raise EvidenceError("digest manifest is missing")
    digest_inventory: dict[str, str] = {}
    for line in hashes.read_text(encoding="utf-8").splitlines():
        try:
            expected, name = line.split("  ", 1)
        except ValueError as exc:
            raise EvidenceError("invalid digest manifest") from exc
        digest_path = PurePosixPath(name)
        if digest_path.is_absolute() or ".." in digest_path.parts or "\\" in name:
            raise EvidenceError("digest path escapes run directory")
        if not re.fullmatch(r"[0-9a-f]{64}", expected) or name in digest_inventory:
            raise EvidenceError("invalid digest manifest")
        digest_inventory[name] = expected
    if not digest_inventory:
        raise EvidenceError("digest inventory is empty")
    expected_files = set(digest_inventory) | {"sha256sums.txt"}
    missing_files = expected_files - actual_files
    extra_files = actual_files - expected_files
    if missing_files:
        raise EvidenceError(f"evidence artifact is missing: {sorted(missing_files)}")
    if extra_files:
        raise EvidenceError(f"evidence contains extra artifact: {sorted(extra_files)}")
    for name, expected in digest_inventory.items():
        target = (run_dir / name).resolve(strict=True)
        if not target.is_relative_to(root):
            raise EvidenceError("digest path escapes run directory")
        if _digest(target) != expected:
            raise EvidenceError(f"digest mismatch: {name}")
    manifest = RunManifest.model_validate_json((run_dir / "manifest.json").read_text())
    required_inventory = {
        "manifest.json",
        "summary.json",
        *(artifact.path for artifact in manifest.artifacts),
    }
    if set(digest_inventory) != required_inventory:
        raise EvidenceError("digest inventory does not match the closed artifact inventory")
    records = {artifact.path: artifact for artifact in manifest.artifacts}
    for path, record in records.items():
        target = run_dir / path
        if digest_inventory[path] != record.sha256 or target.stat().st_size != record.size_bytes:
            raise EvidenceError(f"artifact provenance mismatch: {path}")
    expected_summary = _canonical_json(summarize_baseline(manifest))
    if (run_dir / "summary.json").read_bytes() != expected_summary:
        raise EvidenceError("summary does not match raw manifest")
    return manifest
