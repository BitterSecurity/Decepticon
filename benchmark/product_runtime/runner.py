from __future__ import annotations

import hashlib
import os
from dataclasses import dataclass
from pathlib import Path
from typing import Iterable, Mapping, Protocol

from benchmark.product_runtime.contracts import (
    ImplementationContract,
    ScenarioContract,
    load_implementation,
    load_scenario,
)
from benchmark.product_runtime.evidence import (
    ArtifactKind,
    ArtifactRecord,
    AttemptRecord,
    EnvironmentProvenance,
    FileBackupSubcheck,
    RunManifest,
    finalize_run,
)


class UnsafeTaskRootError(ValueError):
    pass


class BaselineDriverError(RuntimeError):
    pass


@dataclass(frozen=True)
class TrialRequest:
    attempt_id: str
    warmup: bool
    trial_index: int | None
    task_root: Path
    implementation: ImplementationContract
    scenario: ScenarioContract


@dataclass(frozen=True)
class DriverPreflight:
    grounding_commit: str
    actual_commit: str
    source_dirty: bool
    source_delta_paths: tuple[str, ...]


@dataclass(frozen=True)
class DriverEvidence:
    environment: EnvironmentProvenance
    artifact_payloads: Mapping[str, bytes]
    artifact_kinds: Mapping[str, ArtifactKind]


class BaselineDriver(Protocol):
    def preflight(self) -> DriverPreflight: ...

    def capture(self, request: TrialRequest) -> AttemptRecord: ...

    def evidence(self) -> DriverEvidence: ...


def _has_symlink_component(path: Path) -> bool:
    current = path
    while True:
        if current.exists() and current.is_symlink():
            return True
        if current.parent == current:
            return False
        current = current.parent


def prepare_task_root(path: Path, *, forbidden_roots: Iterable[Path]) -> Path:
    if not path.is_absolute():
        raise UnsafeTaskRootError("task root must be absolute")
    if _has_symlink_component(path):
        raise UnsafeTaskRootError("task root must not traverse a symlink")
    if path.exists():
        raise UnsafeTaskRootError("task root must be new")
    resolved = path.resolve(strict=False)
    for forbidden in forbidden_roots:
        boundary = forbidden.resolve(strict=False)
        if resolved == boundary or resolved.is_relative_to(boundary):
            raise UnsafeTaskRootError(f"task root is inside forbidden boundary: {boundary}")
    if not resolved.parent.is_dir():
        raise UnsafeTaskRootError("task root parent must already exist")
    resolved.mkdir(mode=0o700)
    os.chmod(resolved, 0o700)
    return resolved


def _sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def _validate_capture(request: TrialRequest, record: AttemptRecord) -> None:
    expected = (
        request.attempt_id,
        request.warmup,
        request.trial_index,
        request.implementation.id,
    )
    actual = (
        record.attempt_id,
        record.warmup,
        record.trial_index,
        record.implementation,
    )
    if actual != expected:
        raise BaselineDriverError(
            f"driver returned mismatched attempt identity: expected {expected}, got {actual}"
        )


def run_baseline(
    *,
    implementation_path: Path,
    scenario_path: Path,
    output_root: Path,
    run_id: str,
    forbidden_roots: Iterable[Path],
    driver: BaselineDriver,
) -> Path:
    implementation = load_implementation(implementation_path)
    scenario = load_scenario(scenario_path)

    # Capability checks precede filesystem mutation. A live driver must prove that
    # its PTY/replay, ownership inventory, and metric sources are available here.
    preflight = driver.preflight()
    if preflight.source_dirty:
        raise BaselineDriverError("qualifying baseline capture requires a clean source tree")
    if preflight.grounding_commit != implementation.source_commit:
        raise BaselineDriverError("driver grounding commit differs from implementation contract")
    boundaries = tuple(forbidden_roots)
    root = prepare_task_root(output_root, forbidden_roots=boundaries)

    specs = [("warmup-1", True, None)] + [
        (f"trial-{index}", False, index) for index in range(1, scenario.trials.baseline + 1)
    ]
    attempts: list[AttemptRecord] = []
    for attempt_id, warmup, trial_index in specs:
        current_id = attempt_id
        replacement_of: str | None = None
        for capture_index in range(scenario.trials.host_noise_replacements + 1):
            task_root = prepare_task_root(root / current_id, forbidden_roots=boundaries)
            request = TrialRequest(
                attempt_id=current_id,
                warmup=warmup,
                trial_index=trial_index,
                task_root=task_root,
                implementation=implementation,
                scenario=scenario,
            )
            record = driver.capture(request)
            _validate_capture(request, record)
            if record.replacement_of != replacement_of:
                raise BaselineDriverError("driver returned invalid replacement lineage")
            attempts.append(record)
            if (
                record.failure is None
                or record.failure.code != "HOST_NOISE"
                or capture_index == scenario.trials.host_noise_replacements
            ):
                break
            replacement_of = current_id
            current_id = f"{attempt_id}-replacement-{capture_index + 1}"

    evidence = driver.evidence()
    required_images = {
        item.id for item in implementation.install_set if item.kind == "image" and item.required
    }
    resolved_images = {image.reference for image in evidence.environment.resolved_images}
    if resolved_images != required_images:
        raise BaselineDriverError("resolved image closure differs from implementation contract")
    if set(evidence.artifact_payloads) != set(evidence.artifact_kinds):
        raise BaselineDriverError("driver artifact payload and kind inventories differ")
    artifacts = [
        ArtifactRecord(
            path=path,
            kind=evidence.artifact_kinds[path],
            sha256=hashlib.sha256(payload).hexdigest(),
            size_bytes=len(payload),
        )
        for path, payload in sorted(evidence.artifact_payloads.items())
    ]
    manifest = RunManifest(
        run_id=run_id,
        grounding_commit=preflight.grounding_commit,
        source_commit=preflight.actual_commit,
        source_dirty=False,
        source_delta_paths=list(preflight.source_delta_paths),
        implementation_id=implementation.id,
        scenario_id=scenario.id,
        implementation_sha256=_sha256(implementation_path),
        scenario_sha256=_sha256(scenario_path),
        environment=evidence.environment,
        artifacts=artifacts,
        attempts=attempts,
        file_backup=FileBackupSubcheck(status="not_run", satisfies_whole_product=False),
        whole_product_complete=False,
    )
    return finalize_run(root, manifest, artifact_payloads=evidence.artifact_payloads)
