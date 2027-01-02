from __future__ import annotations

import base64
import hashlib
import json
import os
import shlex
import signal
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.request
from pathlib import Path

import jsonschema
import pytest
from pydantic import ValidationError

import benchmark.product_runtime.driver as product_runtime_driver
from benchmark.product_runtime.api import NestedPublicApi, ProductApiError
from benchmark.product_runtime.cli import (
    DoctorError,
    SourceRevision,
    doctor,
    graceful_sigterm,
    validate_source_revision,
)
from benchmark.product_runtime.cli import main as cli_main
from benchmark.product_runtime.contracts import (
    ImplementationContract,
    InstallItem,
    ScenarioContract,
    load_implementation,
    load_scenario,
    validate_source_anchors,
)
from benchmark.product_runtime.driver import (
    RED_SPECIALIST_PROMPT,
    RED_WORKLOAD_PROMPT,
    ProductTrialDriver,
    PtySession,
    ReplayStep,
    StrictReplayServer,
    _launcher_pty_command,
    canonical_request_sha256,
    register_projection,
    resolve_contract_images,
    select_langgraph_container,
    stage0_replay_steps,
)
from benchmark.product_runtime.engine import (
    DIND_IMAGE,
    DIND_IMAGE_DIGEST,
    FailedAfterAdmission,
    NestedDockerEngine,
    NestedEngineError,
    NestedEngineIdentity,
    ProjectionFile,
    WorkspaceProjectionReceipt,
)
from benchmark.product_runtime.evidence import (
    ArtifactKind,
    ArtifactRecord,
    AttemptRecord,
    CorrectnessEvidence,
    EnvironmentProvenance,
    EvidenceError,
    FailureRecord,
    FileBackupSubcheck,
    PhaseMetricRecord,
    ResolvedImage,
    RunManifest,
    finalize_run,
    summarize_baseline,
    verify_run,
)
from benchmark.product_runtime.lifecycle import (
    EngineResource,
    StackIdentity,
    StackLifecycle,
    StackLifecycleError,
)
from benchmark.product_runtime.measurement import (
    CgroupProbe,
    CgroupSnapshot,
    DockerMemoryPeakProbe,
    MeasurementError,
    PhaseMeasurementSession,
)
from benchmark.product_runtime.metrics import (
    PHASE_METRICS,
    ComparisonError,
    MetricValue,
    NoiseBound,
    PairObservation,
    PhaseName,
    ResourceSample,
    allocated_bytes,
    counter_delta,
    elapsed_delta,
    evaluate_comparison,
    peak_rss,
)
from benchmark.product_runtime.ownership import (
    CgroupOwner,
    OwnerIdentity,
    OwnershipError,
    OwnershipInventory,
    validate_live_identity,
    validate_ownership,
)
from benchmark.product_runtime.runner import (
    BaselineDriverError,
    DriverEvidence,
    DriverPreflight,
    TerminationRequested,
    TrialRequest,
    UnsafeTaskRootError,
    prepare_task_root,
    run_baseline,
)
from benchmark.product_runtime.schema import schema_documents
from decepticon.middleware.policy_compiler import compile_openshell_policy
from decepticon_core.types.roe import MachineEnforcement

ROOT = Path(__file__).resolve().parents[5]
IMPLEMENTATION = ROOT / "benchmark/product_runtime/implementations/python-langgraph.v1.json"
SCENARIO = ROOT / "benchmark/product_runtime/scenarios/stage0-v1.json"
EXPECTED_SERVICES = (
    "postgres",
    "litellm",
    "neo4j",
    "sandbox",
    "langgraph",
    "cli",
    "openshell-gateway-init",
    "openshell-public-web-image",
    "openshell-gateway",
    "skillogy",
    "time-window-resumer",
)
EXPECTED_IMAGES = (
    "postgres:17-alpine",
    "decepticon-litellm",
    "neo4j:5.26.28-community",
    "decepticon-sandbox",
    "decepticon-langgraph",
    "decepticon-cli",
    "quay.io/ai-openshell/gateway",
    "decepticon-public-web:local",
    "decepticon-skillogy",
)

ARTIFACT_PAYLOADS = {
    "artifacts/ownership.json": b"[]\n",
    "artifacts/samples.jsonl": b'{"rss_bytes": 100}\n',
    "artifacts/events.jsonl": b'{"event": "complete"}\n',
    "artifacts/logs/driver.log": b"complete\n",
    "artifacts/environment.json": b'{"cgroup": "v2"}\n',
}


def artifact_records() -> list[ArtifactRecord]:
    kinds: dict[str, ArtifactKind] = {
        "artifacts/ownership.json": "ownership",
        "artifacts/samples.jsonl": "samples",
        "artifacts/events.jsonl": "events",
        "artifacts/logs/driver.log": "log",
        "artifacts/environment.json": "environment",
    }
    return [
        ArtifactRecord(
            path=path,
            kind=kinds[path],
            sha256=hashlib.sha256(payload).hexdigest(),
            size_bytes=len(payload),
        )
        for path, payload in ARTIFACT_PAYLOADS.items()
    ]


def environment_provenance() -> EnvironmentProvenance:
    return EnvironmentProvenance(
        os_name="Linux",
        kernel_release="test",
        architecture="x86_64",
        docker_server="test",
        docker_compose="test",
        cgroup_version="v2",
        launcher_path="/tmp/decepticon",
        launcher_sha256="c" * 64,
        engine_mode="dedicated_per_attempt",
        engine_data_root="/tmp/stage0-engines",
        docker_endpoint="unix:///tmp/stage0-engines/docker.sock",
        resolved_images=[
            ResolvedImage(reference=reference, digest=f"sha256:{index:064x}")
            for index, reference in enumerate(EXPECTED_IMAGES, start=1)
        ],
    )


def ownership_provenance() -> OwnershipInventory:
    return OwnershipInventory(
        cgroups=[
            CgroupOwner(
                owner_id="langgraph-cgroup",
                role="product",
                included=True,
                cgroup_path="/stage0/langgraph",
            )
        ],
        processes=[
            OwnerIdentity(
                owner_id="langgraph",
                role="product",
                included=True,
                cgroup_id="langgraph-cgroup",
                pid=101,
                pid_start_ticks=500,
            )
        ],
    )


def test_shipped_contracts_cover_current_default_owners() -> None:
    implementation = load_implementation(IMPLEMENTATION)
    scenario = load_scenario(SCENARIO)

    assert implementation.source_commit == "97d9caf508166ade41fe53314c0047daeec2c522"
    assert {path.id: path.role for path in implementation.paths} == {
        "cli-start": "agent_execution",
        "cli-attach": "control_adapter",
        "service-serve": "control_adapter",
        "mcp-stdio": "control_adapter",
        "langgraph-api": "state_owner",
        "time-window-resumer": "support_service",
        "desktop-work-shell": "preview_work_shell",
        "quantum-preview": "preview_work_shell",
    }
    assert implementation.required_services == list(EXPECTED_SERVICES)
    assert {item.id for item in implementation.install_set if item.kind == "service"} == set(
        EXPECTED_SERVICES
    )
    assert scenario.timings.stabilize_seconds == 30
    assert scenario.timings.idle_seconds == 60
    assert scenario.trials.warmups == 1
    assert scenario.trials.baseline == 5
    assert scenario.trials.host_noise_replacements == 0
    assert scenario.trials.pairs == 10
    assert scenario.expected.final_text not in RED_WORKLOAD_PROMPT


def test_contract_images_resolve_to_unique_rendered_compose_references() -> None:
    contract = {
        "postgres:17-alpine": "postgres:17-alpine",
        "decepticon-litellm": "ghcr.io/bittersecurity/decepticon-litellm:dev",
        "quay.io/ai-openshell/gateway": "quay.io/ai-openshell/gateway:0.1.12",
        "decepticon-langgraph": "ghcr.io/bittersecurity/decepticon-langgraph:dev",
    }
    rendered = [
        "ghcr.io/bittersecurity/decepticon-langgraph:dev",
        "postgres:17-alpine",
        "quay.io/ai-openshell/gateway:0.1.12",
        "ghcr.io/bittersecurity/decepticon-litellm:dev",
    ]

    assert resolve_contract_images(contract, rendered) == {
        "postgres:17-alpine": "postgres:17-alpine",
        "decepticon-litellm": "ghcr.io/bittersecurity/decepticon-litellm:dev",
        "quay.io/ai-openshell/gateway": "quay.io/ai-openshell/gateway:0.1.12",
        "decepticon-langgraph": "ghcr.io/bittersecurity/decepticon-langgraph:dev",
    }
    with pytest.raises(BaselineDriverError, match="rendered image closure differs"):
        resolve_contract_images(
            {"decepticon-langgraph": "ghcr.io/bittersecurity/decepticon-langgraph:dev"},
            [
                "first.example/decepticon-langgraph:dev",
                "second.example/decepticon-langgraph:dev",
            ],
        )
    with pytest.raises(BaselineDriverError, match="rendered image closure differs"):
        resolve_contract_images(
            {"quay.io/ai-openshell/gateway": "quay.io/ai-openshell/gateway:0.1.12"},
            ["evil.example/gateway:latest"],
        )
    with pytest.raises(BaselineDriverError, match="rendered image closure differs"):
        resolve_contract_images(
            {"postgres:17-alpine": "postgres:17-alpine"},
            ["evil.example/postgres:17-alpine"],
        )
    with pytest.raises(BaselineDriverError, match="rendered image closure differs"):
        resolve_contract_images(
            {"quay.io/ai-openshell/gateway": "quay.io/ai-openshell/gateway:0.1.12"},
            [
                "quay.io/ai-openshell/gateway:0.1.12",
                "evil.example/sidecar:latest",
            ],
        )


def test_install_image_requires_exact_runtime_reference() -> None:
    with pytest.raises(ValidationError, match="image install item requires"):
        InstallItem(kind="image", id="decepticon-cli")
    with pytest.raises(ValidationError, match="only image install items"):
        InstallItem(
            kind="service",
            id="cli",
            runtime_reference="ghcr.io/bittersecurity/decepticon-cli:dev",
        )


def test_stage0_replay_uses_the_orchestrator_delegation_boundary() -> None:
    steps = stage0_replay_steps(load_scenario(SCENARIO))
    calls = [
        choice["message"].get("tool_calls", [{}])[0].get("function", {}).get("name")
        for step in steps
        for choice in [step.response["choices"][0]]
    ]

    assert calls == [
        "load_opplan",
        "task",
        "bash",
        None,
        "update_objective",
        "update_objective",
        "create_artifact",
        "commit_artifact",
        "create_artifact",
        "commit_artifact",
        "review_search",
        "finalize_search",
        None,
        "ask_user_question",
        None,
    ]
    delegation = json.loads(
        steps[1].response["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"]
    )
    assert delegation == {
        "description": RED_SPECIALIST_PROMPT,
        "plan_revision": 1,
        "subagent_type": "recon",
        "task_id": "stage0-discover",
    }


def test_stage0_replay_satisfies_the_default_discover_workflow_artifact() -> None:
    steps = stage0_replay_steps(load_scenario(SCENARIO))
    bash_call = json.loads(
        steps[2].response["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"]
    )
    completion_call = json.loads(
        steps[5].response["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"]
    )

    assert bash_call["command"] == (
        "mkdir -p recon && printf 'stage0-v1\\n' | tee "
        "stage0-artifact.txt recon/SUMMARY.md >/dev/null"
    )
    assert completion_call["evidence_refs"] == [
        "/workspace/stage0-artifact.txt",
        "/workspace/recon/SUMMARY.md",
    ]


def test_contracts_reject_unknown_fields() -> None:
    implementation = json.loads(IMPLEMENTATION.read_text())
    implementation["optimistic"] = True
    with pytest.raises(ValidationError, match="optimistic"):
        ImplementationContract.model_validate(implementation)

    scenario = json.loads(SCENARIO.read_text())
    scenario["timings"]["quietly_skip_idle"] = True
    with pytest.raises(ValidationError, match="quietly_skip_idle"):
        ScenarioContract.model_validate(scenario)


def test_contracts_reject_incomplete_product_boundary_or_workload() -> None:
    implementation = json.loads(IMPLEMENTATION.read_text())
    implementation["paths"] = [
        path for path in implementation["paths"] if path["id"] != "time-window-resumer"
    ]
    with pytest.raises(ValidationError, match="supported product paths"):
        ImplementationContract.model_validate(implementation)

    scenario = json.loads(SCENARIO.read_text())
    scenario["phases"].remove("interrupt_resume")
    with pytest.raises(ValidationError, match="ordered phase list"):
        ScenarioContract.model_validate(scenario)


def test_every_implementation_requires_the_supported_product_boundary() -> None:
    implementation = json.loads(IMPLEMENTATION.read_text())
    implementation.update(
        {
            "id": "rust-quantum",
            "execution_owner": {
                "kind": "rust-quantum",
                "expected_executable": "decepticon-quantum-server",
            },
            "paths": [],
            "required_services": [],
            "install_set": [],
        }
    )

    with pytest.raises(ValidationError, match="supported product paths"):
        ImplementationContract.model_validate(implementation)


def test_source_anchors_resolve_on_grounding_revision() -> None:
    implementation = load_implementation(IMPLEMENTATION)

    validated = validate_source_anchors(implementation, ROOT)

    assert validated == len(implementation.source_anchors)


def test_prepare_task_root_accepts_only_new_isolated_absolute_directory(tmp_path: Path) -> None:
    output = tmp_path / "new-run"

    prepared = prepare_task_root(output, forbidden_roots=[ROOT, Path.home()])

    assert prepared == output.resolve()
    assert prepared.is_dir()
    assert prepared.stat().st_mode & 0o777 == 0o700

    with pytest.raises(UnsafeTaskRootError):
        prepare_task_root(output, forbidden_roots=[ROOT, Path.home()])
    with pytest.raises(UnsafeTaskRootError):
        prepare_task_root(Path("relative"), forbidden_roots=[ROOT, Path.home()])


def test_prepare_task_root_rejects_forbidden_descendant_and_symlink(tmp_path: Path) -> None:
    forbidden = tmp_path / "engagement"
    forbidden.mkdir()
    link = tmp_path / "link"
    link.symlink_to(forbidden, target_is_directory=True)

    with pytest.raises(UnsafeTaskRootError):
        prepare_task_root(forbidden / "measurement", forbidden_roots=[forbidden])
    with pytest.raises(UnsafeTaskRootError):
        prepare_task_root(link / "measurement", forbidden_roots=[ROOT, Path.home()])


def test_ownership_uses_exact_identity_and_excludes_decoys() -> None:
    ownership = OwnershipInventory(
        cgroups=[
            CgroupOwner(
                owner_id="langgraph-cgroup",
                role="product",
                included=True,
                cgroup_path="/decepticon/trial/langgraph",
                container_id="a" * 64,
            ),
            CgroupOwner(
                owner_id="decoy-cgroup",
                role="controlled_external",
                included=False,
                cgroup_path="/unrelated/decepticon",
            ),
        ],
        processes=[
            OwnerIdentity(
                owner_id="langgraph-main",
                role="product",
                included=True,
                cgroup_id="langgraph-cgroup",
                pid=101,
                pid_start_ticks=500,
            ),
            OwnerIdentity(
                owner_id="langgraph-worker",
                role="product",
                included=True,
                cgroup_id="langgraph-cgroup",
                pid=103,
                pid_start_ticks=502,
            ),
            OwnerIdentity(
                owner_id="decoy-process",
                role="controlled_external",
                included=False,
                cgroup_id="decoy-cgroup",
                pid=102,
                pid_start_ticks=501,
            ),
        ],
    )

    validated = validate_ownership(ownership)

    assert [owner.owner_id for owner in validated.processes if owner.included] == [
        "langgraph-main",
        "langgraph-worker",
    ]


def test_ownership_rejects_duplicate_and_overlapping_included_cgroups() -> None:
    duplicate = CgroupOwner(
        owner_id="same",
        role="product",
        included=True,
        cgroup_path="/decepticon/a",
    )
    with pytest.raises(ValidationError, match="owner_id"):
        OwnershipInventory(cgroups=[duplicate, duplicate], processes=[])

    child = duplicate.model_copy(update={"owner_id": "child", "cgroup_path": "/decepticon/a/child"})
    with pytest.raises(ValidationError, match="overlap"):
        OwnershipInventory(cgroups=[duplicate, child], processes=[])

    other = child.model_copy(update={"owner_id": "other", "cgroup_path": "/decepticon/b"})
    reused = [
        OwnerIdentity(
            owner_id="first",
            role="product",
            included=True,
            cgroup_id="same",
            pid=101,
            pid_start_ticks=500,
        ),
        OwnerIdentity(
            owner_id="second",
            role="product",
            included=True,
            cgroup_id="other",
            pid=101,
            pid_start_ticks=500,
        ),
    ]
    with pytest.raises(ValidationError, match="process identity"):
        OwnershipInventory(cgroups=[duplicate, other], processes=reused)


def test_live_identity_rejects_pid_reuse_and_cgroup_drift(tmp_path: Path) -> None:
    proc = tmp_path / "proc"
    process = proc / "101"
    process.mkdir(parents=True)
    stat_fields = ["S", *(["0"] * 18), "500"]
    (process / "stat").write_text(f"101 (decepticon worker) {' '.join(stat_fields)}\n")
    (process / "cgroup").write_text("0::/decepticon/trial/langgraph\n")
    cgroup = CgroupOwner(
        owner_id="langgraph-cgroup",
        role="product",
        included=True,
        cgroup_path="/decepticon/trial/langgraph",
    )
    owner = OwnerIdentity(
        owner_id="langgraph",
        role="product",
        included=True,
        cgroup_id="langgraph-cgroup",
        pid=101,
        pid_start_ticks=500,
    )

    validate_live_identity(owner, cgroup, proc_root=proc)

    stat_fields[-1] = "501"
    (process / "stat").write_text(f"101 (decepticon worker) {' '.join(stat_fields)}\n")
    with pytest.raises(OwnershipError, match="PID identity"):
        validate_live_identity(owner, cgroup, proc_root=proc)


def test_counter_delta_is_explicitly_invalid_on_missing_or_reset_counter() -> None:
    assert counter_delta(100, 145, unit="usec").model_dump() == {
        "status": "valid",
        "unit": "usec",
        "value": 45,
        "reason_code": None,
    }
    missing = counter_delta(None, 145, unit="usec")
    reset = counter_delta(145, 100, unit="usec")

    assert missing.status == "invalid"
    assert missing.value is None
    assert missing.reason_code == "missing_counter"
    assert reset.status == "invalid"
    assert reset.value is None
    assert reset.reason_code == "counter_reset"


def test_elapsed_delta_is_explicitly_invalid_on_missing_or_reversed_boundary() -> None:
    assert elapsed_delta(10, 25).model_dump() == {
        "status": "valid",
        "unit": "ns",
        "value": 15,
        "reason_code": None,
    }
    assert elapsed_delta(None, 25).reason_code == "missing_boundary"
    assert elapsed_delta(25, 10).reason_code == "non_monotonic_boundary"


def test_peak_rss_rejects_sample_gap_and_missing_owner() -> None:
    samples = [
        ResourceSample(ts_monotonic_ns=0, rss_bytes={"langgraph": 100, "cli": 20}),
        ResourceSample(ts_monotonic_ns=100_000_000, rss_bytes={"langgraph": 120, "cli": 25}),
    ]
    peak = peak_rss(samples, expected_owners={"langgraph", "cli"}, maximum_gap_ns=200_000_000)
    assert peak.status == "valid"
    assert peak.value == 145

    gap = peak_rss(samples, expected_owners={"langgraph", "cli"}, maximum_gap_ns=50_000_000)
    missing = peak_rss(
        [ResourceSample(ts_monotonic_ns=0, rss_bytes={"langgraph": 100})],
        expected_owners={"langgraph", "cli"},
        maximum_gap_ns=200_000_000,
    )
    assert gap.reason_code == "sample_gap"
    assert missing.reason_code == "missing_owner"


def test_allocated_bytes_deduplicates_hard_links(tmp_path: Path) -> None:
    source = tmp_path / "payload"
    source.write_bytes(b"x" * 4096)
    linked = tmp_path / "linked"
    linked.hardlink_to(source)

    measured = allocated_bytes([tmp_path])

    assert measured.status == "valid"
    assert measured.value == source.stat().st_blocks * 512


def test_cgroup_probe_binds_exact_outer_container_identity(tmp_path: Path) -> None:
    proc_root = tmp_path / "proc"
    cgroup_root = tmp_path / "cgroup"
    process = proc_root / "101"
    process.mkdir(parents=True)
    container_id = "a" * 64
    owner_path = f"/system.slice/docker-{container_id}.scope"
    process_path = f"{owner_path}/init"
    stat_fields = ["S", *(["0"] * 18), "500"]
    (process / "stat").write_text(f"101 (dockerd child) {' '.join(stat_fields)}\n")
    (process / "cgroup").write_text(f"0::{process_path}\n")
    owner_control = cgroup_root / owner_path.removeprefix("/")
    process_control = cgroup_root / process_path.removeprefix("/")
    process_control.mkdir(parents=True)
    (owner_control / "cpu.stat").write_text("usage_usec 123\nuser_usec 100\nsystem_usec 23\n")
    (owner_control / "memory.current").write_text("4096\n")
    (process_control / "cpu.stat").write_text("usage_usec 7\n")
    (process_control / "memory.current").write_text("64\n")

    probe = CgroupProbe.discover(
        container_id=container_id,
        pid=101,
        proc_root=proc_root,
        cgroup_root=cgroup_root,
    )

    assert probe.ownership.cgroups[0].container_id == container_id
    assert probe.ownership.cgroups[0].cgroup_path == owner_path
    assert probe.ownership.processes[0].pid_start_ticks == 500
    snapshot = probe.snapshot()
    assert snapshot == CgroupSnapshot(
        ts_monotonic_ns=snapshot.ts_monotonic_ns,
        cpu_usec=123,
        memory_bytes=4096,
    )

    (process / "cgroup").write_text("0::/system.slice/docker-decoy.scope\n")
    with pytest.raises(MeasurementError, match="identity changed"):
        probe.snapshot()


def test_phase_measurement_session_emits_complete_valid_ordered_metrics() -> None:
    class Probe:
        def __init__(self) -> None:
            self.index = 0
            self.ownership = ownership_provenance()

        def snapshot(self) -> CgroupSnapshot:
            self.index += 1
            return CgroupSnapshot(
                ts_monotonic_ns=self.index * 10_000_000,
                cpu_usec=self.index * 7,
                memory_bytes=1000 + self.index,
            )

    disk_values = iter([100, 200, 210, 220, 230, 240, 250, 260])
    session = PhaseMeasurementSession(
        probe=Probe(),
        disk_bytes=lambda: next(disk_values),
        sample_interval_ms=100,
        maximum_sample_gap_ms=200,
    )
    session.capture_installed_bytes()
    for phase in PHASE_METRICS:
        with session.phase(phase):
            pass

    records = session.finish()

    assert [record.phase for record in records] == list(PHASE_METRICS)
    assert all(metric.status == "valid" for record in records for metric in record.metrics.values())
    assert records[0].metrics["installed_bytes"].value == 100
    assert records[0].metrics["runtime_disk_bytes"].value == 200
    assert records[1].metrics["idle_cpu_usec"].value == 7
    assert records[1].metrics["idle_rss_bytes"].value == 1004


def test_phase_measurement_session_rejects_out_of_order_or_missing_phase() -> None:
    class Probe:
        ownership = ownership_provenance()

        def snapshot(self) -> CgroupSnapshot:
            return CgroupSnapshot(ts_monotonic_ns=1, cpu_usec=1, memory_bytes=1)

    session = PhaseMeasurementSession(
        probe=Probe(),
        disk_bytes=lambda: 1,
        sample_interval_ms=100,
        maximum_sample_gap_ms=200,
    )

    with pytest.raises(MeasurementError, match="expected startup"):
        with session.phase("idle"):
            pass
    with pytest.raises(MeasurementError, match="missing phases"):
        session.finish()


def test_phase_measurement_cross_sampling_covers_one_stalled_reader() -> None:
    class Probe:
        ownership = ownership_provenance()

        def __init__(self) -> None:
            self.blocked = False
            self.lock = threading.Lock()

        def snapshot(self) -> CgroupSnapshot:
            with self.lock:
                should_block = not self.blocked and threading.current_thread().name.endswith(
                    "sampler-1"
                )
                if should_block:
                    self.blocked = True
            if should_block:
                time.sleep(0.3)
            now = time.monotonic_ns()
            return CgroupSnapshot(
                ts_monotonic_ns=now,
                cpu_usec=now // 1000,
                memory_bytes=1024,
            )

    session = PhaseMeasurementSession(
        probe=Probe(),
        disk_bytes=lambda: 1,
        sample_interval_ms=100,
        maximum_sample_gap_ms=200,
    )
    session.capture_installed_bytes()
    with session.phase("startup"):
        time.sleep(0.35)

    timestamps = [sample.sample.ts_monotonic_ns for sample in session.samples]
    gaps = [current - previous for previous, current in zip(timestamps, timestamps[1:])]
    assert max(gaps) <= 200_000_000


def test_phase_measurement_uses_kernel_peak_across_sampling_gap() -> None:
    class Probe:
        ownership = ownership_provenance()

        def __init__(self) -> None:
            self.index = 0

        def snapshot(self) -> CgroupSnapshot:
            self.index += 1
            return CgroupSnapshot(
                ts_monotonic_ns=self.index * 300_000_000,
                cpu_usec=self.index,
                memory_bytes=1024,
            )

    class PeakWindow:
        def finish(self) -> int:
            return 8192

        def close(self) -> None:
            pass

    class PeakProbe:
        def begin(self) -> PeakWindow:
            return PeakWindow()

    session = PhaseMeasurementSession(
        probe=Probe(),
        peak_probe=PeakProbe(),
        disk_bytes=lambda: 1,
        sample_interval_ms=100,
        maximum_sample_gap_ms=200,
    )
    session.capture_installed_bytes()
    for phase in PHASE_METRICS:
        with session.phase(phase):
            pass

    records = session.finish()

    assert records[0].metrics["peak_rss_bytes"].model_dump() == {
        "status": "valid",
        "unit": "bytes",
        "value": 8192,
        "reason_code": None,
    }


def test_memory_peak_helper_bounds_closed_stdout(tmp_path: Path) -> None:
    docker = tmp_path / "docker"
    docker.write_text(
        '#!/bin/sh\nif [ "$1" = run ]; then\n  exec 1>&-\n  sleep 1\n  exit 1\nfi\nexit 0\n'
    )
    docker.chmod(0o500)
    probe = DockerMemoryPeakProbe(
        docker=str(docker),
        owner_container_id="a" * 64,
        cgroup_path="/system.slice/docker-" + "a" * 64 + ".scope",
        helper_image="docker:29.1-dind@sha256:" + "b" * 64,
        timeout=0.05,
    )

    started = time.monotonic()
    with pytest.raises(MeasurementError, match="closed stdout while still running"):
        probe.begin()

    assert time.monotonic() - started < 0.5


def test_memory_peak_helper_requires_confirmed_cleanup(tmp_path: Path) -> None:
    docker = tmp_path / "docker"
    docker.write_text(
        "#!/bin/sh\n"
        'case "$1" in\n'
        "  run) printf 'ready\\n'; read -r command; printf '123\\n' ;;\n"
        "  rm) exit 42 ;;\n"
        "  ps) printf 'orphan-helper\\n' ;;\n"
        "esac\n"
    )
    docker.chmod(0o500)
    probe = DockerMemoryPeakProbe(
        docker=str(docker),
        owner_container_id="a" * 64,
        cgroup_path="/system.slice/docker-" + "a" * 64 + ".scope",
        helper_image="docker:29.1-dind@sha256:" + "b" * 64,
    )
    window = probe.begin()

    assert window.finish() == 123
    with pytest.raises(MeasurementError, match="cleanup was not confirmed"):
        window.close()


def test_nested_engine_uses_task_local_roots_and_exact_identity(tmp_path: Path) -> None:
    class Docker:
        def __init__(self) -> None:
            self.commands: list[list[str]] = []
            self.container_id = "a" * 64
            self.volume_name = ""

        def run(self, command: list[str]) -> str:
            self.commands.append(command)
            if command[1:3] == ["ps", "-aq"]:
                return self.container_id
            if command[1:3] == ["volume", "create"]:
                self.volume_name = command[-1]
                return self.volume_name
            if command[1:3] == ["volume", "ls"]:
                return self.volume_name
            if command[1:3] == ["volume", "inspect"]:
                return self.volume_name + " stage0-test"
            if command[1:3] == ["volume", "rm"]:
                return self.volume_name
            if command[1] == "run":
                if "--detach" not in command:
                    if command[command.index("--entrypoint") + 1] == "base64":
                        return "c3RhZ2UwLXYxCg=="
                    if "find /measure/engine-data" in command[-1]:
                        return "1 2 8\n1 2 8\n1 3 4\n"
                    return ""
                return self.container_id
            if command[1] == "inspect":
                if ".State.Pid" in command[-2]:
                    return f"{self.container_id} true 101 stage0-test"
                return f"{self.container_id} true stage0-test 172.17.0.1"
            if command[1] == "exec":
                return ""
            if command[1:4] == ["--host", f"unix://{tmp_path}/socket/docker.sock", "info"]:
                return "29.1.3"
            if command[1:5] == [
                "--host",
                f"unix://{tmp_path}/socket/docker.sock",
                "image",
                "inspect",
            ]:
                return "sha256:" + "c" * 64
            if command[1:3] == ["rm", "--force"]:
                return self.container_id
            raise AssertionError(f"unexpected command: {command}")

    docker = Docker()
    engine = NestedDockerEngine(docker=docker)
    identity = engine.start(tmp_path, run_id="stage0-test")

    assert identity.container_id == "a" * 64
    assert identity.endpoint == f"unix://{tmp_path}/socket/docker.sock"
    assert identity.host_gateway == "172.17.0.1"
    assert identity.data_root == tmp_path / "engine-data"
    assert identity.openshell_root == tmp_path / "openshell"
    assert identity.task_volume.startswith("decepticon-stage0-root-")
    assert identity.launcher_path == tmp_path / "stage0-launcher"
    run = next(command for command in docker.commands if "--detach" in command)
    assert f"{DIND_IMAGE}@{DIND_IMAGE_DIGEST}" in run
    assert "--cgroupns=host" not in run
    assert "type=bind,src=/sys/fs/cgroup,dst=/host-cgroup" not in run
    assert "type=bind,src=" + str(tmp_path / "engine-data") + ",dst=/var/lib/docker" in run
    assert "type=bind,src=" + str(tmp_path / "openshell") + ",dst=/var/lib/openshell" in run
    assert "type=volume,src=" + identity.task_volume + ",dst=" + str(tmp_path) in run
    assert "--host=unix:///var/run/docker.sock" in run

    (tmp_path / "decepticon-home").mkdir()
    launcher = tmp_path / "launcher"
    launcher.write_text("static launcher")
    launcher.chmod(0o500)
    engine.sync_task_root(identity, tmp_path, launcher)
    sync = next(
        command
        for command in docker.commands
        if "/destination/decepticon-home" in " ".join(command)
    )
    sync_script = sync[-1]
    assert "find /destination/decepticon-home/$name -type d -exec chmod 0555" in sync_script
    assert "find /destination/decepticon-home/$name -type f -exec chmod 0444" in sync_script
    nested_command = engine.launcher_command(
        identity,
        ["--version"],
        {"DECEPTICON_HOME": str(tmp_path / "decepticon-home")},
        interactive=True,
    )
    assert nested_command[:4] == ["docker", "exec", "--interactive", "--tty"]
    assert nested_command[-2:] == [str(identity.launcher_path), "--version"]
    stdio_command = engine.launcher_command(
        identity,
        ["mcp", "serve"],
        {"DECEPTICON_HOME": str(tmp_path / "decepticon-home")},
        interactive=False,
        stdin=True,
    )
    assert stdio_command[:3] == ["docker", "exec", "--interactive"]
    assert "--tty" not in stdio_command
    assert stdio_command[-3:] == [str(identity.launcher_path), "mcp", "serve"]
    assert engine.read_task_text(identity, Path("artifact.txt")) == "stage0-v1\n"
    assert engine.host_pid(identity) == 101
    assert engine.allocated_bytes(identity) == 6144
    assert engine.image_digests(identity, ["decepticon-cli"]) == {
        "decepticon-cli": "sha256:" + "c" * 64
    }

    engine.stop(identity)
    assert ["docker", "rm", "--force", "a" * 64] in docker.commands
    assert docker.commands[-1] == [
        "docker",
        "volume",
        "rm",
        identity.task_volume,
    ]


def test_nested_engine_start_failure_removes_exact_task_volume(tmp_path: Path) -> None:
    class Docker:
        def __init__(self) -> None:
            self.commands: list[list[str]] = []
            self.volume_name = ""

        def run(self, command: list[str]) -> str:
            self.commands.append(command)
            if command[1:3] == ["volume", "create"]:
                self.volume_name = command[-1]
                return self.volume_name
            if command[1] == "run":
                raise NestedEngineError("docker run failed")
            if command[1:3] == ["volume", "ls"]:
                return self.volume_name
            if command[1:3] == ["volume", "inspect"]:
                return self.volume_name + " stage0-test"
            if command[1:3] == ["volume", "rm"]:
                return self.volume_name
            raise AssertionError(f"unexpected command: {command}")

    docker = Docker()
    engine = NestedDockerEngine(docker=docker)

    with pytest.raises(NestedEngineError, match="docker run failed"):
        engine.start(tmp_path, run_id="stage0-test")

    assert docker.commands[-1] == ["docker", "volume", "rm", docker.volume_name]


def test_nested_engine_stop_cleans_exact_stopped_container_and_volume(
    tmp_path: Path,
) -> None:
    container_id = "a" * 64
    volume_name = "decepticon-stage0-root-" + "b" * 12

    class Docker:
        def __init__(self) -> None:
            self.commands: list[list[str]] = []
            self.container_exists = True
            self.volume_exists = True

        def run(self, command: list[str]) -> str:
            self.commands.append(command)
            if command[1:3] == ["ps", "-aq"]:
                return container_id if self.container_exists else ""
            if command[1] == "inspect":
                return f"{container_id} false stage0-test"
            if command[1:3] == ["rm", "--force"]:
                self.container_exists = False
                return container_id
            if command[1:3] == ["volume", "inspect"]:
                return f"{volume_name} stage0-test"
            if command[1:3] == ["volume", "ls"]:
                return volume_name if self.volume_exists else ""
            if command[1:3] == ["volume", "rm"]:
                self.volume_exists = False
                return volume_name
            raise AssertionError(f"unexpected command: {command}")

    identity = NestedEngineIdentity(
        run_id="stage0-test",
        container_id=container_id,
        container_name="decepticon-stage0-engine-" + "c" * 12,
        endpoint=f"unix://{tmp_path}/socket/docker.sock",
        host_gateway="172.17.0.1",
        data_root=tmp_path / "engine-data",
        openshell_root=tmp_path / "openshell",
        task_volume=volume_name,
        launcher_path=tmp_path / "stage0-launcher",
        docker_version="29.1.5",
        image=DIND_IMAGE,
        image_digest=DIND_IMAGE_DIGEST,
    )
    docker = Docker()

    engine = NestedDockerEngine(docker=docker)
    engine.stop(identity)
    engine.stop(identity)

    assert ["docker", "rm", "--force", container_id] in docker.commands
    assert docker.commands.count(["docker", "rm", "--force", container_id]) == 1
    assert docker.commands.count(["docker", "volume", "rm", volume_name]) == 1


def test_nested_public_api_uses_engine_host_namespace_and_validates_interrupt() -> None:
    class Docker:
        def __init__(self) -> None:
            self.commands: list[list[str]] = []

        def run(self, command: list[str]) -> str:
            self.commands.append(command)
            if command[-1].endswith("/threads/search"):
                return json.dumps(
                    [
                        {
                            "thread_id": "thread-plan",
                            "status": "interrupted",
                            "metadata": {
                                "engagement_name": "engagement",
                                "assistantId": "soundwave",
                            },
                        }
                    ]
                )
            if command[-1].endswith("/threads/thread-plan/state?subgraphs=false"):
                return json.dumps(
                    {
                        "status": "interrupted",
                        "checkpoint": {"checkpoint_id": "checkpoint-1"},
                        "tasks": [
                            {
                                "interrupts": [
                                    {
                                        "value": {
                                            "type": "ask_user_question",
                                            "id": "call-stage0-plan-question",
                                        }
                                    }
                                ]
                            }
                        ],
                    }
                )
            raise AssertionError(f"unexpected command: {command}")

    docker = Docker()
    api = NestedPublicApi(docker=docker, engine_container_id="a" * 64, port=23456)
    thread = api.find_thread(engagement="engagement", assistant="soundwave")
    state = api.require_interrupt(
        thread_id=thread["thread_id"],
        tool_call_id="call-stage0-plan-question",
    )

    assert state["checkpoint"]["checkpoint_id"] == "checkpoint-1"
    assert docker.commands[0][0:4] == ["docker", "exec", "a" * 64, "wget"]
    assert docker.commands[0][-1].startswith("http://127.0.0.1:23456/")
    with pytest.raises(ProductApiError, match="tool call"):
        api.require_interrupt(thread_id="thread-plan", tool_call_id="wrong")


def test_nested_public_api_waits_for_interrupt_checkpoint_after_custom_event() -> None:
    class Docker:
        def __init__(self) -> None:
            self.state_reads = 0

        def run(self, command: list[str]) -> str:
            assert command[-1].endswith("/threads/thread-plan/state?subgraphs=false")
            self.state_reads += 1
            if self.state_reads == 1:
                return json.dumps({"checkpoint": {}, "tasks": []})
            return json.dumps(
                {
                    "checkpoint": {"checkpoint_id": "checkpoint-2"},
                    "tasks": [
                        {
                            "interrupts": [
                                {
                                    "value": {
                                        "type": "ask_user_question",
                                        "id": "call-stage0-plan-question",
                                    }
                                }
                            ]
                        }
                    ],
                }
            )

    docker = Docker()
    state = NestedPublicApi(
        docker=docker,
        engine_container_id="a" * 64,
        port=23456,
    ).require_interrupt(
        thread_id="thread-plan",
        tool_call_id="call-stage0-plan-question",
    )

    assert state["checkpoint"]["checkpoint_id"] == "checkpoint-2"
    assert docker.state_reads == 2


def valid_metric(value: int, unit: str = "bytes") -> MetricValue:
    return MetricValue(status="valid", unit=unit, value=value, reason_code=None)


def phase_metric_records(offset: int = 0) -> list[PhaseMetricRecord]:
    return [
        PhaseMetricRecord(
            phase="startup",
            metrics={
                "cpu_usec": valid_metric(50 + offset, "usec"),
                "peak_rss_bytes": valid_metric(500 + offset),
                "runtime_disk_bytes": valid_metric(1000 + offset),
                "installed_bytes": valid_metric(2500 + offset),
                "elapsed_ns": valid_metric(1500 + offset, "ns"),
            },
        ),
        PhaseMetricRecord(
            phase="idle",
            metrics={
                "idle_cpu_usec": valid_metric(10 + offset, "usec"),
                "idle_rss_bytes": valid_metric(500 + offset),
                "runtime_disk_bytes": valid_metric(1000 + offset),
                "elapsed_ns": valid_metric(1000 + offset, "ns"),
            },
        ),
        *[
            PhaseMetricRecord(
                phase=phase,
                metrics={
                    "cpu_usec": valid_metric(100 + offset, "usec"),
                    "peak_rss_bytes": valid_metric(1000 + offset),
                    "runtime_disk_bytes": valid_metric(2000 + offset),
                    "elapsed_ns": valid_metric(3000 + offset, "ns"),
                },
            )
            for phase in (
                "existing_data_read",
                "representative_task",
                "interrupt_resume",
                "mcp_resumer_smoke",
                "shutdown",
            )
        ],
    ]


def attempt(
    attempt_id: str,
    *,
    warmup: bool,
    trial_index: int | None,
    eligible: bool = True,
    failure: FailureRecord | None = None,
    replacement_of: str | None = None,
    offset: int = 0,
) -> AttemptRecord:
    return AttemptRecord(
        attempt_id=attempt_id,
        implementation="python-langgraph",
        warmup=warmup,
        trial_index=trial_index,
        eligible=eligible,
        replacement_of=replacement_of,
        failure=failure,
        ownership=ownership_provenance() if eligible else None,
        phases=phase_metric_records(offset),
        correctness=CorrectnessEvidence(
            history=True,
            tool_call=True,
            artifact=True,
            interrupt=True,
            reattach=True,
            resume=True,
            mcp=True,
            resumer=True,
            shutdown=True,
            ownership=True,
            data_integrity=True,
        ),
    )


def baseline_manifest(attempts: list[AttemptRecord]) -> RunManifest:
    return RunManifest(
        run_id="stage0-test",
        grounding_commit="a99a6d9c667db493ae3c2cf4aebb638e6a3bbe2b",
        source_commit="a99a6d9c667db493ae3c2cf4aebb638e6a3bbe2b",
        source_dirty=False,
        source_delta_paths=[],
        implementation_id="python-langgraph",
        scenario_id="stage0-v1",
        implementation_sha256="a" * 64,
        scenario_sha256="b" * 64,
        environment=environment_provenance(),
        artifacts=artifact_records(),
        attempts=attempts,
        file_backup=FileBackupSubcheck(status="pass", satisfies_whole_product=False),
        whole_product_complete=False,
    )


def test_baseline_summary_requires_one_warmup_and_five_eligible_trials() -> None:
    attempts = [attempt("warmup-1", warmup=True, trial_index=None)] + [
        attempt(f"trial-{index}", warmup=False, trial_index=index, offset=index)
        for index in range(1, 6)
    ]

    summary = summarize_baseline(baseline_manifest(attempts))

    assert summary["claim_scope"] == "python_langgraph_baseline_only"
    assert summary["warmup_count"] == 1
    assert summary["eligible_trial_ids"] == [f"trial-{index}" for index in range(1, 6)]
    task_cpu = summary["metrics"]["representative_task.cpu_usec"]
    assert task_cpu["values"] == [101, 102, 103, 104, 105]
    assert task_cpu["median"] == 103
    assert summary["whole_product_complete"] is False
    assert summary["file_backup_satisfies_whole_product"] is False

    with pytest.raises(EvidenceError, match="five eligible"):
        summarize_baseline(baseline_manifest(attempts[:-1]))

    missing_phase = attempts[-1].model_copy(update={"phases": attempts[-1].phases[:-1]})
    with pytest.raises(ValidationError, match="every phase"):
        AttemptRecord.model_validate(missing_phase.model_dump())


def test_eligible_attempt_rejects_placeholder_correctness() -> None:
    payload = attempt(
        "trial-1",
        warmup=False,
        trial_index=1,
    ).model_dump(mode="json")
    payload["correctness"] = {"placeholder": True}

    with pytest.raises(ValidationError, match="correctness"):
        AttemptRecord.model_validate(payload)


def test_product_failure_cannot_be_hidden_by_five_later_successes() -> None:
    product_failure = AttemptRecord(
        attempt_id="trial-1-product-failure",
        implementation="python-langgraph",
        warmup=False,
        trial_index=1,
        eligible=False,
        failure=FailureRecord(
            code="PRODUCT_BEHAVIOR",
            phase="representative_task",
            retryable=False,
            message="tool result did not match",
            evidence_ref="artifacts/events.jsonl",
            cleanup_state="complete",
        ),
        phases=[],
        correctness=None,
    )
    attempts = [attempt("warmup-1", warmup=True, trial_index=None), product_failure]
    attempts.extend(
        attempt(f"trial-{index}", warmup=False, trial_index=index, offset=index)
        for index in range(1, 6)
    )

    with pytest.raises(EvidenceError, match="product failure"):
        summarize_baseline(baseline_manifest(attempts))


def test_only_host_noise_can_be_replaced_and_lineage_is_preserved() -> None:
    host_noise = FailureRecord(
        code="HOST_NOISE",
        phase="idle",
        retryable=True,
        message="unrelated CPU burst",
        evidence_ref="events.jsonl#12",
        cleanup_state="preserved",
    )
    failed = attempt(
        "trial-noisy",
        warmup=False,
        trial_index=1,
        eligible=False,
        failure=host_noise,
    )
    replacements = [
        attempt("trial-1", warmup=False, trial_index=1, replacement_of="trial-noisy"),
        *[attempt(f"trial-{index}", warmup=False, trial_index=index) for index in range(2, 6)],
    ]
    manifest = baseline_manifest(
        [attempt("warmup-1", warmup=True, trial_index=None), failed, *replacements]
    )
    assert summarize_baseline(manifest)["failed_attempt_ids"] == ["trial-noisy"]

    product_failure = host_noise.model_copy(update={"code": "PRODUCT_BEHAVIOR", "retryable": False})
    invalid = failed.model_copy(update={"failure": product_failure})
    with pytest.raises(EvidenceError, match="product failure"):
        summarize_baseline(
            baseline_manifest(
                [attempt("warmup-1", warmup=True, trial_index=None), invalid, *replacements]
            )
        )


def test_evidence_is_write_once_and_digest_verification_detects_tamper(tmp_path: Path) -> None:
    manifest = baseline_manifest(
        [attempt("warmup-1", warmup=True, trial_index=None)]
        + [attempt(f"trial-{index}", warmup=False, trial_index=index) for index in range(1, 6)]
    )

    run_dir = finalize_run(tmp_path, manifest, artifact_payloads=ARTIFACT_PAYLOADS)

    verified = verify_run(run_dir)
    assert verified.run_id == manifest.run_id
    with pytest.raises(EvidenceError, match="already exists"):
        finalize_run(tmp_path, manifest, artifact_payloads=ARTIFACT_PAYLOADS)

    hashes = (run_dir / "sha256sums.txt").read_text()
    (run_dir / "sha256sums.txt").write_text("")
    with pytest.raises(EvidenceError, match="inventory"):
        verify_run(run_dir)
    (run_dir / "sha256sums.txt").write_text(hashes)

    (run_dir / "manifest.json").write_text("{}\n")
    with pytest.raises(EvidenceError, match="digest"):
        verify_run(run_dir)


def test_verify_rejects_missing_extra_symlink_and_tampered_raw_artifacts(
    tmp_path: Path,
) -> None:
    attempts = [attempt("warmup-1", warmup=True, trial_index=None)] + [
        attempt(f"trial-{index}", warmup=False, trial_index=index) for index in range(1, 6)
    ]

    def capture(run_id: str) -> Path:
        manifest = baseline_manifest(attempts).model_copy(update={"run_id": run_id})
        parent = tmp_path / run_id
        parent.mkdir()
        return finalize_run(parent, manifest, artifact_payloads=ARTIFACT_PAYLOADS)

    missing = capture("missing")
    (missing / "artifacts/events.jsonl").unlink()
    with pytest.raises(EvidenceError, match="missing"):
        verify_run(missing)

    extra = capture("extra")
    (extra / "artifacts/extra.log").write_text("not inventoried\n")
    with pytest.raises(EvidenceError, match="extra"):
        verify_run(extra)

    linked = capture("linked")
    (linked / "artifacts/link.log").symlink_to("logs/driver.log")
    with pytest.raises(EvidenceError, match="symlink"):
        verify_run(linked)

    tampered = capture("tampered")
    (tampered / "artifacts/samples.jsonl").write_text("changed\n")
    with pytest.raises(EvidenceError, match="digest"):
        verify_run(tampered)

    with pytest.raises(ValidationError):
        ArtifactRecord(
            path="../escape.log",
            kind="log",
            sha256="d" * 64,
            size_bytes=0,
        )


def test_comparison_requires_ten_alternating_pairs_and_frozen_thresholds() -> None:
    def side(*, installed: int, task_cpu: int, task_rss: int) -> dict[PhaseName, dict[str, int]]:
        return {
            "startup": {
                "cpu_usec": 50,
                "peak_rss_bytes": 500,
                "runtime_disk_bytes": 1000,
                "installed_bytes": installed,
                "elapsed_ns": 1500,
            },
            "idle": {
                "idle_cpu_usec": 10,
                "idle_rss_bytes": 100,
                "runtime_disk_bytes": 1000,
                "elapsed_ns": 1000,
            },
            "existing_data_read": {
                "cpu_usec": 20,
                "peak_rss_bytes": 200,
                "runtime_disk_bytes": 1000,
                "elapsed_ns": 1000,
            },
            "representative_task": {
                "cpu_usec": task_cpu,
                "peak_rss_bytes": task_rss,
                "runtime_disk_bytes": 2000,
                "elapsed_ns": 3000,
            },
            "interrupt_resume": {
                "cpu_usec": 20,
                "peak_rss_bytes": 200,
                "runtime_disk_bytes": 2000,
                "elapsed_ns": 1000,
            },
            "mcp_resumer_smoke": {
                "cpu_usec": 20,
                "peak_rss_bytes": 200,
                "runtime_disk_bytes": 2000,
                "elapsed_ns": 1000,
            },
            "shutdown": {
                "cpu_usec": 20,
                "peak_rss_bytes": 200,
                "runtime_disk_bytes": 2000,
                "elapsed_ns": 1000,
            },
        }

    pairs = [
        PairObservation(
            pair_index=index,
            order="A,B" if index % 2 else "B,A",
            baseline=side(installed=2000, task_cpu=100, task_rss=1000),
            candidate=side(installed=1800, task_cpu=90, task_rss=900),
            idle_noise_bounds={
                "idle_cpu_usec": NoiseBound(absolute=1, percent=5.0),
                "idle_rss_bytes": NoiseBound(absolute=5, percent=5.0),
            },
        )
        for index in range(1, 11)
    ]

    verdict = evaluate_comparison(pairs)

    assert verdict["status"] == "pass"
    assert verdict["metrics"]["representative_task.cpu_usec"]["improved_pairs"] == 10
    assert verdict["metrics"]["representative_task.cpu_usec"]["median_percent"] == -10.0

    with pytest.raises(ComparisonError):
        evaluate_comparison(pairs[:-1])
    wrong_order = pairs.copy()
    wrong_order[1] = wrong_order[1].model_copy(update={"order": "A,B"})
    with pytest.raises(ComparisonError):
        evaluate_comparison(wrong_order)

    unstable_disk = [
        pair.model_copy(
            update={
                "candidate": {
                    **pair.candidate,
                    "startup": {
                        **pair.candidate["startup"],
                        "installed_bytes": 1800 if pair.pair_index <= 6 else 2200,
                    },
                }
            }
        )
        for pair in pairs
    ]
    assert evaluate_comparison(unstable_disk)["status"] == "inconclusive"

    idle_regression = [
        pair.model_copy(
            update={
                "candidate": {
                    **pair.candidate,
                    "idle": {**pair.candidate["idle"], "idle_rss_bytes": 106},
                }
            }
        )
        for pair in pairs
    ]
    assert evaluate_comparison(idle_regression)["status"] == "fail"

    shutdown_regression = [
        pair.model_copy(
            update={
                "candidate": {
                    **pair.candidate,
                    "shutdown": {**pair.candidate["shutdown"], "elapsed_ns": 1060},
                }
            }
        )
        for pair in pairs
    ]
    assert evaluate_comparison(shutdown_regression)["status"] == "fail"

    zero_idle = [
        pair.model_copy(
            update={
                "baseline": {
                    **pair.baseline,
                    "idle": {**pair.baseline["idle"], "idle_cpu_usec": 0},
                },
                "candidate": {
                    **pair.candidate,
                    "idle": {**pair.candidate["idle"], "idle_cpu_usec": 1},
                },
            }
        )
        for pair in pairs
    ]
    zero_verdict = evaluate_comparison(zero_idle)
    assert zero_verdict["status"] == "pass"
    assert zero_verdict["metrics"]["idle.idle_cpu_usec"]["noise_bound_source"] == (
        "measured_absolute"
    )


def test_committed_json_schemas_match_closed_runtime_models() -> None:
    schema_root = ROOT / "benchmark/product_runtime/schemas"
    for name, document in schema_documents().items():
        assert json.loads((schema_root / name).read_text()) == document
        assert document["additionalProperties"] is False


def test_implementation_schema_enforces_exact_image_reference_shape() -> None:
    schema = schema_documents()["implementation.v1.schema.json"]["$defs"]["InstallItem"]

    with pytest.raises(jsonschema.ValidationError):
        jsonschema.validate(
            {"kind": "image", "id": "decepticon-cli", "required": True},
            schema,
        )
    with pytest.raises(jsonschema.ValidationError):
        jsonschema.validate(
            {
                "kind": "service",
                "id": "cli",
                "required": True,
                "runtime_reference": "evil.example/cli:latest",
            },
            schema,
        )


def test_cli_verify_and_summarize_use_verified_write_once_evidence(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    manifest = baseline_manifest(
        [attempt("warmup-1", warmup=True, trial_index=None)]
        + [attempt(f"trial-{index}", warmup=False, trial_index=index) for index in range(1, 6)]
    )
    run_dir = finalize_run(tmp_path, manifest, artifact_payloads=ARTIFACT_PAYLOADS)
    receipt = tmp_path / "receipt.json"

    assert cli_main(["verify", "--run", str(run_dir)]) == 0
    verify_output = json.loads(capsys.readouterr().out)
    assert verify_output == {"run_id": "stage0-test", "status": "verified"}

    assert cli_main(["summarize", "--run", str(run_dir), "--output", str(receipt)]) == 0
    assert json.loads(receipt.read_text())["eligible_trial_ids"] == [
        "trial-1",
        "trial-2",
        "trial-3",
        "trial-4",
        "trial-5",
    ]
    with pytest.raises(FileExistsError):
        cli_main(["summarize", "--run", str(run_dir), "--output", str(receipt)])


def test_cli_diagnostic_retains_failure_and_returns_nonzero(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    class Driver:
        def __init__(self, **kwargs: object) -> None:
            del kwargs

        def preflight(self) -> DriverPreflight:
            grounding = load_implementation(IMPLEMENTATION).source_commit
            return DriverPreflight(
                grounding_commit=grounding,
                actual_commit=grounding,
                source_dirty=True,
                source_delta_paths=("benchmark/product_runtime/driver.py",),
            )

        def capture(self, request: TrialRequest) -> AttemptRecord:
            return AttemptRecord(
                attempt_id=request.attempt_id,
                implementation=request.implementation.id,
                warmup=request.warmup,
                trial_index=request.trial_index,
                eligible=False,
                phases=[],
                failure=FailureRecord(
                    code="PRODUCT_BEHAVIOR",
                    phase="representative_task",
                    retryable=False,
                    message="product result changed",
                    evidence_ref="diagnostic/lifecycle.json",
                    cleanup_state="complete",
                ),
            )

    monkeypatch.setattr(product_runtime_driver, "ProductTrialDriver", Driver)
    output = tmp_path / "diagnostic"

    exit_code = cli_main(
        [
            "baseline",
            "--implementation",
            str(IMPLEMENTATION),
            "--scenario",
            str(SCENARIO),
            "--source-root",
            str(ROOT),
            "--launcher",
            "/bin/true",
            "--allow-dirty",
            "--output",
            str(output),
        ]
    )

    report = json.loads(capsys.readouterr().out)
    assert exit_code == 1
    assert report["status"] == "diagnostic_failed"
    retained = AttemptRecord.model_validate_json((output / "diagnostic/attempt.json").read_text())
    assert retained.failure is not None
    assert retained.failure.code == "PRODUCT_BEHAVIOR"


def test_cli_sigterm_becomes_one_graceful_cleanup_request() -> None:
    previous = signal.getsignal(signal.SIGTERM)
    cleanup_ran = False

    with pytest.raises(TerminationRequested, match="SIGTERM"):
        with graceful_sigterm():
            try:
                signal.raise_signal(signal.SIGTERM)
            finally:
                cleanup_ran = True

    assert cleanup_ran is True
    assert signal.getsignal(signal.SIGTERM) is previous


def test_sigterm_failure_is_not_misreported_as_product_startup() -> None:
    failure = TerminationRequested("termination requested by SIGTERM")

    assert not isinstance(failure, RuntimeError)
    assert ProductTrialDriver._failure_code(failure) == "TERMINATED"
    evidence_schema = schema_documents()["evidence.v1.schema.json"]
    failure_codes = evidence_schema["$defs"]["FailureRecord"]["properties"]["code"]["enum"]
    assert "TERMINATED" in failure_codes


def test_doctor_rejects_a_source_revision_other_than_the_grounding_commit(
    tmp_path: Path,
) -> None:
    altered = json.loads(IMPLEMENTATION.read_text())
    altered["source_commit"] = "0" * 40
    implementation = tmp_path / "implementation.json"
    implementation.write_text(json.dumps(altered))
    launcher = tmp_path / "decepticon"
    launcher.write_text("#!/bin/sh\nexit 0\n")
    launcher.chmod(0o700)

    with pytest.raises(DoctorError, match="source commit"):
        doctor(
            implementation,
            SCENARIO,
            ROOT,
            launcher=launcher,
            allow_dirty=True,
        )


def test_source_revision_accepts_instrumentation_head_but_rejects_product_delta(
    tmp_path: Path,
) -> None:
    repository = tmp_path / "repository"
    repository.mkdir()
    subprocess.run(["git", "init", "-q"], cwd=repository, check=True)
    subprocess.run(
        ["git", "config", "user.email", "stage0@example.invalid"],
        cwd=repository,
        check=True,
    )
    subprocess.run(["git", "config", "user.name", "Stage Zero"], cwd=repository, check=True)
    (repository / "README.md").write_text("base\n")
    subprocess.run(["git", "add", "README.md"], cwd=repository, check=True)
    subprocess.run(["git", "commit", "-qm", "base"], cwd=repository, check=True)
    grounding = subprocess.run(
        ["git", "rev-parse", "HEAD"],
        cwd=repository,
        check=True,
        text=True,
        stdout=subprocess.PIPE,
    ).stdout.strip()

    instrumentation = repository / "benchmark/product_runtime/driver.py"
    instrumentation.parent.mkdir(parents=True)
    instrumentation.write_text("# harness\n")
    subprocess.run(["git", "add", "."], cwd=repository, check=True)
    subprocess.run(["git", "commit", "-qm", "harness"], cwd=repository, check=True)

    revision = validate_source_revision(repository, grounding)
    assert revision.grounding_commit == grounding
    assert revision.actual_commit != grounding
    assert revision.changed_paths == ("benchmark/product_runtime/driver.py",)

    (repository / "production.py").write_text("# product change\n")
    subprocess.run(["git", "add", "."], cwd=repository, check=True)
    subprocess.run(["git", "commit", "-qm", "product"], cwd=repository, check=True)
    with pytest.raises(DoctorError, match="non-instrumentation"):
        validate_source_revision(repository, grounding)


def test_baseline_orchestrator_drives_six_isolated_attempts_and_finalizes(
    tmp_path: Path,
) -> None:
    class Driver:
        def __init__(self) -> None:
            self.requests: list[TrialRequest] = []

        def preflight(self) -> DriverPreflight:
            grounding = load_implementation(IMPLEMENTATION).source_commit
            return DriverPreflight(
                grounding_commit=grounding,
                actual_commit=grounding,
                source_dirty=False,
                source_delta_paths=(),
            )

        def capture(self, request: TrialRequest) -> AttemptRecord:
            self.requests.append(request)
            assert request.task_root.is_dir()
            assert request.task_root.stat().st_mode & 0o777 == 0o700
            return attempt(
                request.attempt_id,
                warmup=request.warmup,
                trial_index=request.trial_index,
                offset=len(self.requests),
            )

        def evidence(self) -> DriverEvidence:
            return DriverEvidence(
                environment=environment_provenance(),
                artifact_payloads=ARTIFACT_PAYLOADS,
                artifact_kinds={record.path: record.kind for record in artifact_records()},
            )

    driver = Driver()
    output = tmp_path / "capture"

    run_dir = run_baseline(
        implementation_path=IMPLEMENTATION,
        scenario_path=SCENARIO,
        output_root=output,
        run_id="stage0-orchestrated",
        forbidden_roots=[ROOT, Path.home()],
        driver=driver,
    )

    assert verify_run(run_dir).run_id == "stage0-orchestrated"
    assert [request.attempt_id for request in driver.requests] == [
        "warmup-1",
        "trial-1",
        "trial-2",
        "trial-3",
        "trial-4",
        "trial-5",
    ]
    assert len({request.task_root for request in driver.requests}) == 6


def test_baseline_orchestrator_retains_host_noise_and_aborts_without_replacement(
    tmp_path: Path,
) -> None:
    class Driver:
        def __init__(self) -> None:
            self.requests: list[TrialRequest] = []

        def preflight(self) -> DriverPreflight:
            grounding = load_implementation(IMPLEMENTATION).source_commit
            return DriverPreflight(
                grounding_commit=grounding,
                actual_commit=grounding,
                source_dirty=False,
                source_delta_paths=(),
            )

        def capture(self, request: TrialRequest) -> AttemptRecord:
            self.requests.append(request)
            if request.attempt_id == "trial-1":
                return attempt(
                    request.attempt_id,
                    warmup=False,
                    trial_index=1,
                    eligible=False,
                    failure=FailureRecord(
                        code="HOST_NOISE",
                        phase="idle",
                        retryable=True,
                        message="unrelated host load exceeded the frozen bound",
                        evidence_ref="artifacts/events.jsonl#host-noise",
                        cleanup_state="preserved",
                    ),
                )
            return attempt(
                request.attempt_id,
                warmup=request.warmup,
                trial_index=request.trial_index,
            )

        def evidence(self) -> DriverEvidence:
            return DriverEvidence(
                environment=environment_provenance(),
                artifact_payloads=ARTIFACT_PAYLOADS,
                artifact_kinds={record.path: record.kind for record in artifact_records()},
            )

    driver = Driver()
    output = tmp_path / "capture"
    with pytest.raises(BaselineDriverError, match="trial-1 failed with HOST_NOISE"):
        run_baseline(
            implementation_path=IMPLEMENTATION,
            scenario_path=SCENARIO,
            output_root=output,
            run_id="stage0-host-noise",
            forbidden_roots=[ROOT, Path.home()],
            driver=driver,
        )

    assert [request.attempt_id for request in driver.requests] == [
        "warmup-1",
        "trial-1",
    ]
    retained = AttemptRecord.model_validate_json(
        (output / "trial-1/diagnostic/attempt.json").read_text()
    )
    assert retained.failure is not None
    assert retained.failure.code == "HOST_NOISE"
    assert retained.replacement_of is None


def test_baseline_orchestrator_fails_closed_before_creating_output(
    tmp_path: Path,
) -> None:
    class Driver:
        def preflight(self) -> DriverPreflight:
            raise BaselineDriverError("ownership source unavailable")

        def capture(self, request: TrialRequest) -> AttemptRecord:
            raise AssertionError(f"capture must not run: {request.attempt_id}")

        def evidence(self) -> DriverEvidence:
            raise AssertionError("evidence must not run")

    output = tmp_path / "capture"
    with pytest.raises(BaselineDriverError, match="ownership source"):
        run_baseline(
            implementation_path=IMPLEMENTATION,
            scenario_path=SCENARIO,
            output_root=output,
            run_id="stage0-unavailable",
            forbidden_roots=[ROOT, Path.home()],
            driver=Driver(),
        )
    assert not output.exists()


def test_strict_replay_rejects_unlisted_request_without_advancing_or_fallback(
    tmp_path: Path,
) -> None:
    expected = {"model": "stage0", "messages": [{"role": "user", "content": "fixed"}]}
    response = {
        "id": "stage0-1",
        "object": "chat.completion",
        "choices": [
            {
                "index": 0,
                "finish_reason": "stop",
                "message": {"role": "assistant", "content": "STAGE0-COMPLETE"},
            }
        ],
    }
    diagnostic = tmp_path / "replay-requests.jsonl"
    server = StrictReplayServer(
        [ReplayStep(request_sha256=canonical_request_sha256(expected), response=response)],
        diagnostic=diagnostic,
    )
    server.start()
    try:
        wrong = urllib.request.Request(
            server.base_url + "/chat/completions",
            data=json.dumps({**expected, "model": "other"}).encode(),
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        with pytest.raises(urllib.error.HTTPError) as rejected:
            urllib.request.urlopen(wrong, timeout=5)
        assert rejected.value.code == 409
        assert server.consumed_steps == 0
        mismatch = json.loads(rejected.value.read())["error"]
        assert mismatch["observed"] == {
            "content_kinds": ["str"],
            "tool_names": [],
            "user_text": "fixed",
        }
        records = [json.loads(line) for line in diagnostic.read_text().splitlines()]
        assert records == [
            {
                "content_kinds": ["str"],
                "matched": False,
                "request_sha256": mismatch["observed_sha256"],
                "step": 0,
                "tool_names": [],
                "user_text": "fixed",
            }
        ]

        exact = urllib.request.Request(
            server.base_url + "/chat/completions",
            data=json.dumps(expected).encode(),
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        with urllib.request.urlopen(exact, timeout=5) as accepted:
            assert json.load(accepted) == response
        assert server.consumed_steps == 1
        server.assert_consumed()
    finally:
        server.close()


def test_strict_replay_projects_before_first_response_and_caches_failure() -> None:
    payload = {"messages": [{"role": "user", "content": "fixed"}]}
    response = {"id": "first", "choices": [{"message": {"content": "ready"}}]}
    calls: list[str] = []

    def project() -> None:
        calls.append("project")
        raise RuntimeError("projection failed")

    server = StrictReplayServer(
        [ReplayStep(user_text="fixed", response=response)],
        before_first_response=project,
    )
    server.start()
    try:
        request = urllib.request.Request(
            server.base_url + "/chat/completions",
            data=json.dumps(payload).encode(),
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        with pytest.raises(urllib.error.HTTPError) as failed:
            urllib.request.urlopen(request, timeout=5)
        assert failed.value.code == 503
        assert server.consumed_steps == 0
        with pytest.raises(urllib.error.HTTPError) as repeated:
            urllib.request.urlopen(request, timeout=5)
        assert repeated.value.code == 503
        assert server.consumed_steps == 0
        assert calls == ["project"]
    finally:
        server.close()


def test_projection_selects_one_exact_project_langgraph_container() -> None:
    identity = StackIdentity(
        run_id="stage0-" + "a" * 16,
        stack_name="stage0-" + "a" * 8,
        project="decepticon-stage0-" + "a" * 8,
        engagement="stage0-target-" + "a" * 8,
        home=Path("/tmp/test-home"),
        compose_files=(Path("/tmp/test-home/docker-compose.yml"),),
        env_file=Path("/tmp/test-home/.env"),
        expected_services=EXPECTED_SERVICES,
    )
    correct = EngineResource(
        kind="container",
        immutable_id="a" * 64,
        labels={
            "com.docker.compose.project": identity.project,
            "com.docker.compose.service": "langgraph",
        },
    )
    foreign = EngineResource(
        kind="container",
        immutable_id="b" * 64,
        labels={
            "com.docker.compose.project": "other",
            "com.docker.compose.service": "langgraph",
        },
    )
    assert select_langgraph_container(identity, [foreign, correct]) == "a" * 64
    with pytest.raises(BaselineDriverError, match="exactly one"):
        select_langgraph_container(identity, [correct, correct])
    with pytest.raises(BaselineDriverError, match="exactly one"):
        select_langgraph_container(identity, [foreign])


def test_projection_receipt_rejects_wrong_path_or_hash() -> None:
    receipt = {
        "status": "projected",
        "langgraph_container_id": "a" * 64,
        "sandbox_id": "b" * 64,
        "binding_digest": "c" * 52,
        "runtime_generation": "generation-one",
        "effective_policy_hash": "d" * 64,
        "approval_hash": "e" * 64,
        "files": [
            {
                "path": "/workspace/plan/mission.md",
                "source_sha256": "f" * 64,
                "readback_sha256": "f" * 64,
            },
            {
                "path": "/workspace/plan/opplan.json",
                "source_sha256": "0" * 64,
                "readback_sha256": "0" * 64,
            },
        ],
    }
    assert WorkspaceProjectionReceipt.model_validate(receipt).sandbox_id == "b" * 64
    wrong = json.loads(json.dumps(receipt))
    wrong["files"][0]["path"] = "/workspace/plan/roe.json"
    with pytest.raises(ValidationError):
        WorkspaceProjectionReceipt.model_validate(wrong)
    wrong = json.loads(json.dumps(receipt))
    wrong["files"][0]["readback_sha256"] = "1" * 64
    with pytest.raises(ValidationError):
        WorkspaceProjectionReceipt.model_validate(wrong)


def test_failed_projection_registers_sandbox_before_raising() -> None:
    identity = StackIdentity(
        run_id="stage0-" + "a" * 16,
        stack_name="stage0-" + "a" * 8,
        project="decepticon-stage0-" + "a" * 8,
        engagement="stage0-target-" + "a" * 8,
        home=Path("/tmp/test-home"),
        compose_files=(Path("/tmp/test-home/docker-compose.yml"),),
        env_file=Path("/tmp/test-home/.env"),
        expected_services=EXPECTED_SERVICES,
    )
    engine = FakeStackEngine()
    engine.resources = [
        EngineResource(
            kind="sandbox", immutable_id="b" * 64, labels={"decepticon-binding": "c" * 52}
        )
    ]
    lifecycle = StackLifecycle(identity, engine)
    lifecycle.arm()
    outcome = FailedAfterAdmission(
        status="failed_after_admission",
        reason_code="admitted_transfer_failed",
        langgraph_container_id="a" * 64,
        sandbox_id="b" * 64,
        binding_digest="c" * 52,
        runtime_generation="generation-one",
        effective_policy_hash="d" * 64,
        approval_hash="e" * 64,
    )
    with pytest.raises(BaselineDriverError, match="admitted workspace projection failed"):
        register_projection(lifecycle, outcome, "a" * 64, {})
    lifecycle.cleanup()
    assert engine.removed == [("sandbox", "b" * 64)]


def test_nested_projection_uses_exact_container_and_admitted_backend(tmp_path: Path) -> None:
    class Docker:
        def run(self, command: list[str]) -> str:
            assert command[:5] == ["docker", "--host", "unix:///tmp/stage0.sock", "exec", "a" * 64]
            script = command[7]
            assert "resolve_local_binding" in script
            assert "upload_files" in script and "download_files" in script
            return json.dumps(
                {
                    "status": "projected",
                    "langgraph_container_id": "a" * 64,
                    "sandbox_id": "b" * 64,
                    "binding_digest": "c" * 52,
                    "runtime_generation": "generation-one",
                    "effective_policy_hash": "d" * 64,
                    "approval_hash": "e" * 64,
                    "files": [
                        {
                            "path": "/workspace/plan/mission.md",
                            "source_sha256": hashlib.sha256(b"mission").hexdigest(),
                            "readback_sha256": hashlib.sha256(b"mission").hexdigest(),
                        },
                        {
                            "path": "/workspace/plan/opplan.json",
                            "source_sha256": hashlib.sha256(b"{}").hexdigest(),
                            "readback_sha256": hashlib.sha256(b"{}").hexdigest(),
                        },
                    ],
                }
            )

    identity = NestedEngineIdentity(
        run_id="stage0-test",
        container_id="e" * 64,
        container_name="decepticon-stage0-engine-" + "e" * 12,
        endpoint="unix:///tmp/stage0.sock",
        host_gateway="172.17.0.1",
        data_root=tmp_path / "data",
        openshell_root=tmp_path / "openshell",
        task_volume="decepticon-stage0-root-" + "e" * 12,
        launcher_path=tmp_path / "launcher",
        docker_version="29.1.5",
        image=DIND_IMAGE,
        image_digest=DIND_IMAGE_DIGEST,
    )
    receipt = NestedDockerEngine(docker=Docker()).project_workspace_inputs(
        identity,
        "a" * 64,
        {"/workspace/plan/mission.md": b"mission", "/workspace/plan/opplan.json": b"{}"},
    )
    assert receipt.langgraph_container_id == "a" * 64


def test_nested_workspace_read_reuses_the_projected_admission(tmp_path: Path) -> None:
    content = b"stage0-v1\n"

    class Docker:
        def run(self, command: list[str]) -> str:
            assert command[:5] == [
                "docker",
                "--host",
                "unix:///tmp/stage0.sock",
                "exec",
                "a" * 64,
            ]
            assert "resolve_local_binding" in command[7]
            assert "download_files" in command[7]
            return json.dumps(
                {
                    "sandbox_id": "b" * 64,
                    "binding_digest": "c" * 52,
                    "runtime_generation": "generation-one",
                    "effective_policy_hash": "d" * 64,
                    "approval_hash": "e" * 64,
                    "path": "/workspace/stage0-artifact.txt",
                    "content_base64": base64.b64encode(content).decode(),
                    "sha256": hashlib.sha256(content).hexdigest(),
                }
            )

    identity = NestedEngineIdentity(
        run_id="stage0-test",
        container_id="e" * 64,
        container_name="decepticon-stage0-engine-" + "e" * 12,
        endpoint="unix:///tmp/stage0.sock",
        host_gateway="172.17.0.1",
        data_root=tmp_path / "data",
        openshell_root=tmp_path / "openshell",
        task_volume="decepticon-stage0-root-" + "e" * 12,
        launcher_path=tmp_path / "launcher",
        docker_version="29.1.5",
        image=DIND_IMAGE,
        image_digest=DIND_IMAGE_DIGEST,
    )
    projection = WorkspaceProjectionReceipt(
        status="projected",
        langgraph_container_id="a" * 64,
        sandbox_id="b" * 64,
        binding_digest="c" * 52,
        runtime_generation="generation-one",
        effective_policy_hash="d" * 64,
        approval_hash="e" * 64,
        files=[
            ProjectionFile(
                path="/workspace/plan/mission.md",
                source_sha256=hashlib.sha256(b"mission").hexdigest(),
                readback_sha256=hashlib.sha256(b"mission").hexdigest(),
            ),
            ProjectionFile(
                path="/workspace/plan/opplan.json",
                source_sha256=hashlib.sha256(b"{}").hexdigest(),
                readback_sha256=hashlib.sha256(b"{}").hexdigest(),
            ),
        ],
    )

    assert (
        NestedDockerEngine(docker=Docker()).read_workspace_text(
            identity,
            projection,
            "/workspace/stage0-artifact.txt",
        )
        == "stage0-v1\n"
    )


def test_strict_replay_emits_openai_sse_for_streaming_tool_calls() -> None:
    expected = {
        "model": "stage0",
        "messages": [{"role": "user", "content": "fixed"}],
        "stream": True,
    }
    response = {
        "id": "stage0-tool",
        "object": "chat.completion",
        "choices": [
            {
                "index": 0,
                "finish_reason": "tool_calls",
                "message": {
                    "role": "assistant",
                    "content": None,
                    "tool_calls": [
                        {
                            "id": "call-stage0",
                            "type": "function",
                            "function": {
                                "name": "bash",
                                "arguments": '{"command":"printf stage0-v1\\n > artifact.txt"}',
                            },
                        }
                    ],
                },
            }
        ],
    }
    server = StrictReplayServer(
        [
            ReplayStep(
                request_sha256=canonical_request_sha256(expected),
                response=response,
            )
        ]
    )
    server.start()
    try:
        request = urllib.request.Request(
            server.base_url + "/chat/completions",
            data=json.dumps(expected).encode(),
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        with urllib.request.urlopen(request, timeout=5) as accepted:
            body = accepted.read().decode()
            assert accepted.headers["Content-Type"] == "text/event-stream"
        assert '"name":"bash"' in body
        assert "data: [DONE]" in body
        server.assert_consumed()
    finally:
        server.close()


def test_strict_replay_matches_only_declared_stable_request_fields() -> None:
    response = {
        "id": "stable",
        "object": "chat.completion",
        "choices": [
            {
                "index": 0,
                "finish_reason": "stop",
                "message": {"role": "assistant", "content": "done"},
            }
        ],
    }
    server = StrictReplayServer(
        [
            ReplayStep(
                user_text="fixed workload",
                required_tools=("bash",),
                response=response,
            )
        ]
    )
    server.start()
    try:
        request_payload = {
            "model": "stage0",
            "messages": [
                {"role": "system", "content": "dynamic timestamp 123"},
                {"role": "user", "content": "fixed workload"},
            ],
            "tools": [{"type": "function", "function": {"name": "bash", "parameters": {}}}],
        }
        request = urllib.request.Request(
            server.base_url + "/chat/completions",
            data=json.dumps(request_payload).encode(),
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        with urllib.request.urlopen(request, timeout=5) as accepted:
            assert json.load(accepted) == response
        server.assert_consumed()
    finally:
        server.close()


def test_strict_replay_resolves_runtime_artifact_uuid_and_fails_closed() -> None:
    step = stage0_replay_steps(load_scenario(SCENARIO))[7]
    server = StrictReplayServer([step])
    server.start()
    try:

        def request(document_uuid: str) -> urllib.request.Request:
            payload = {
                "model": "stage0",
                "messages": [
                    {"role": "user", "content": RED_WORKLOAD_PROMPT},
                    {
                        "role": "tool",
                        "content": json.dumps(
                            {
                                "materialized": True,
                                "documents": [
                                    {
                                        "document_uuid": document_uuid,
                                        "path": "plan/hypotheses/HYP_01_stage0.md",
                                    }
                                ],
                            }
                        ),
                    },
                ],
                "tools": [{"type": "function", "function": {"name": "commit_artifact"}}],
            }
            return urllib.request.Request(
                server.base_url + "/chat/completions",
                data=json.dumps(payload).encode(),
                headers={"Content-Type": "application/json"},
                method="POST",
            )

        with pytest.raises(urllib.error.HTTPError) as rejected:
            urllib.request.urlopen(request("not-a-uuid"), timeout=5)
        assert rejected.value.code == 409
        assert json.loads(rejected.value.read())["error"]["message"] == (
            "replay_template_unresolved"
        )
        assert server.consumed_steps == 0

        document_uuid = "12345678-1234-5678-9234-567812345678"
        with urllib.request.urlopen(request(document_uuid), timeout=5) as accepted:
            response = json.load(accepted)
        arguments = json.loads(
            response["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"]
        )
        assert arguments["request"]["document_uuid"] == document_uuid
        server.assert_consumed()
    finally:
        server.close()


def test_persistent_pty_session_reads_sends_and_closes_without_killing(tmp_path: Path) -> None:
    transcript = tmp_path / "pty.log"
    session = PtySession(
        [
            "/bin/sh",
            "-c",
            "printf READY; read first; printf ' GOT:%s' \"$first\"; read second; printf ' BYE:%s' \"$second\"",
        ],
        env=dict(os.environ),
        diagnostic=transcript,
    )
    try:
        assert "READY" in session.read_until("READY", timeout=2)
        session.send("hello\n")
        assert "GOT:hello" in session.read_until("GOT:hello", timeout=2)
        session.send("quit\n")
        output = session.wait(timeout=2)
    finally:
        session.close()

    assert "BYE:quit" in output
    assert "GOT:hello" in transcript.read_text()


def test_persistent_pty_session_sets_desktop_terminal_geometry() -> None:
    session = PtySession(
        ["/bin/sh", "-c", "stty size; printf READY; read answer"],
        env=dict(os.environ),
    )
    try:
        output = session.read_until("READY", timeout=2)
        session.send("done\n")
        session.wait(timeout=2)
    finally:
        session.close()

    assert "40 140" in output


def test_persistent_pty_submit_sends_terminal_return() -> None:
    session = PtySession(
        [
            sys.executable,
            "-c",
            "import os, select, tty; tty.setraw(0); print('READY', flush=True); "
            "first = os.read(0, 2); "
            "print(f'ECHO:{first.decode()} EARLY:{int(bool(select.select([0], [], [], 0)[0]))}', "
            "flush=True); print(f'RETURN:{os.read(0, 1).hex()}', flush=True)",
        ],
        env=dict(os.environ),
    )
    try:
        session.read_until("READY", timeout=2)
        session.submit("go")
        output = session.wait(timeout=2)
    finally:
        session.close()

    assert "ECHO:go EARLY:0" in output
    assert "RETURN:0d" in output


def test_persistent_pty_submit_waits_for_application_render_not_terminal_echo() -> None:
    session = PtySession(
        [
            sys.executable,
            "-c",
            "import os, select, termios, time; "
            "attrs = termios.tcgetattr(0); attrs[0] &= ~termios.ICRNL; "
            "attrs[3] &= ~termios.ICANON; "
            "attrs[6][termios.VMIN] = 1; attrs[6][termios.VTIME] = 0; "
            "termios.tcsetattr(0, termios.TCSANOW, attrs); "
            "print('READY', flush=True); time.sleep(0.2); first = os.read(0, 2); "
            "print(f'RENDERED:{first.decode()} '"
            "f'EARLY:{int(bool(select.select([0], [], [], 0)[0]))}', flush=True); "
            "print(f'RETURN:{os.read(0, 1).hex()}', flush=True)",
        ],
        env=dict(os.environ),
    )
    try:
        session.read_until("READY", timeout=2)
        session.submit("go")
        output = session.wait(timeout=2)
    finally:
        session.close()

    assert "RENDERED:go EARLY:0" in output
    assert "RETURN:0d" in output


def test_persistent_pty_send_then_read_ignores_buffered_marker() -> None:
    session = PtySession(
        [
            sys.executable,
            "-c",
            "import os, tty; tty.setraw(0); "
            "print('QUESTION Enter send', flush=True); "
            "assert os.read(0, 1) == b'\\x1b'; "
            "print('FRESH Enter send', flush=True)",
        ],
        env=dict(os.environ),
    )
    try:
        session.read_until("QUESTION", timeout=2)
        output = session.send_then_read_until(b"\x1b", "Enter send", timeout=2)
        session.wait(timeout=2)
    finally:
        session.close()

    assert "FRESH Enter send" in output


def test_persistent_pty_can_submit_quit_without_rendered_echo(tmp_path: Path) -> None:
    transcript = tmp_path / "quit.log"
    program = (
        "import os, tty; tty.setraw(0); print('READY', flush=True); data=b''\n"
        "while not data.endswith(b'\\r'): data += os.read(0, 1)\n"
        "raise SystemExit(0 if data == b'/quit\\r' else 9)\n"
    )
    session = PtySession(
        [sys.executable, "-c", program],
        env=dict(os.environ),
        diagnostic=transcript,
    )
    try:
        session.read_until("READY", timeout=2)
        painted = session.submit("/quit", paint_timeout=0.05, require_paint=False)
        session.wait(timeout=2)
    finally:
        session.close()

    assert painted is False
    assert session.returncode == 0


def test_quit_cli_rejects_nonzero_process_exit() -> None:
    program = (
        "import os, tty; tty.setraw(0); print('QUESTION', flush=True)\n"
        "assert os.read(0, 1) == b'\\x1b'\n"
        "print('FRESH Enter send', flush=True)\n"
        "data=b''\n"
        "while not data.endswith(b'\\r'): data += os.read(0, 1)\n"
        "raise SystemExit(9 if data == b'/quit\\r' else 8)\n"
    )
    session = PtySession([sys.executable, "-c", program], env=dict(os.environ))
    try:
        session.read_until("QUESTION", timeout=2)
        with pytest.raises(BaselineDriverError, match="status 9"):
            ProductTrialDriver._quit_cli(session)
    finally:
        session.close()


def test_mcp_stdio_probe_negotiates_and_lists_tools() -> None:
    server = (
        "import json, sys; "
        "first=json.loads(sys.stdin.readline()); "
        "print(json.dumps({'jsonrpc':'2.0','id':first['id'],'result':"
        "{'protocolVersion':'2025-06-18','capabilities':{},"
        "'serverInfo':{'name':'decepticon','version':'test'}}}), flush=True); "
        "json.loads(sys.stdin.readline()); second=json.loads(sys.stdin.readline()); "
        "print(json.dumps({'jsonrpc':'2.0','id':second['id'],'result':"
        "{'tools':[{'name':'decepticon_list_engagements'},"
        "{'name':'decepticon_engagement_status'}]}}), flush=True)"
    )

    receipt = product_runtime_driver.probe_mcp_stdio(
        [sys.executable, "-c", server],
        env=dict(os.environ),
        timeout=2,
    )

    assert receipt.protocol_version == "2025-06-18"
    assert receipt.server_name == "decepticon"
    assert receipt.tool_names == (
        "decepticon_engagement_status",
        "decepticon_list_engagements",
    )


def test_resumer_probe_requires_exact_healthy_project_service(tmp_path: Path) -> None:
    container_id = "b" * 64

    class System:
        def run(self, command, *, cwd, env=None):
            assert cwd == tmp_path
            assert command[:4] == ["docker", "--host", "unix:///engine/docker.sock", "inspect"]
            if command[-2] == "{{json .State}}":
                return json.dumps({"Status": "running", "Health": {"Status": "healthy"}})
            assert command[-2] == "{{json .Config.Cmd}}"
            return json.dumps(
                [
                    "python",
                    "-m",
                    "decepticon.cli",
                    "time-window-resume",
                    "--watch",
                    "--url",
                    "http://langgraph:2024",
                ]
            )

    identity = StackIdentity(
        run_id="stage0-0123456789abcdef",
        stack_name="stage0-01234567",
        project="decepticon-stage0-01234567",
        engagement="stage0-target-01234567",
        home=tmp_path,
        compose_files=(tmp_path / "docker-compose.yml",),
        env_file=tmp_path / ".env",
        expected_services=EXPECTED_SERVICES,
    )
    resources = [
        EngineResource(
            kind="container",
            immutable_id=container_id,
            labels={
                "com.docker.compose.project": identity.project,
                "com.docker.compose.service": "time-window-resumer",
            },
        )
    ]

    receipt = product_runtime_driver.probe_resumer_service(
        System(),
        docker="docker",
        endpoint="unix:///engine/docker.sock",
        identity=identity,
        resources=resources,
    )

    assert receipt.container_id == container_id
    assert receipt.health == "healthy"
    assert receipt.command[3:5] == ("time-window-resume", "--watch")


def test_stage0_engagement_roe_compiles_into_openshell_policy(tmp_path: Path) -> None:
    launcher = tmp_path / "launcher"
    launcher.touch(mode=0o700)
    home = tmp_path / "home"
    identity = StackIdentity(
        run_id="stage0-0123456789abcdef",
        stack_name="stage0-01234567",
        project="decepticon-stage0-01234567",
        engagement="stage0-target-01234567",
        home=home,
        compose_files=(home / "docker-compose.yml",),
        env_file=home / ".env",
        expected_services=("cli",),
    )
    driver = ProductTrialDriver(source_root=ROOT, launcher=launcher)

    driver._prepare_engagement(identity)

    roe = json.loads((home / "workspace" / identity.engagement / "plan/roe.json").read_text())
    compiled = compile_openshell_policy(MachineEnforcement.from_dict(roe["machine_enforcement"]))
    assert compiled.errors == ()
    plan = home / "workspace" / identity.engagement / "plan"
    opplan = json.loads((plan / "opplan.json").read_text())
    assert [row["id"] for row in opplan["objectives"]] == [
        "stage0-scope",
        "stage0-discover",
    ]
    assert opplan["objectives"][0]["status"] == "completed"
    assert opplan["objectives"][1]["blocked_by"] == ["stage0-scope"]
    assert (plan / "mission.md").read_text().startswith("# Stage 0 mission\n")


def test_product_driver_stops_outer_engine_when_stack_identity_is_rejected(
    tmp_path: Path,
) -> None:
    class NestedEngine(NestedDockerEngine):
        stopped = False

        def start(self, task_root: Path, *, run_id: str) -> NestedEngineIdentity:
            return NestedEngineIdentity(
                run_id=run_id,
                container_id="d" * 64,
                container_name="decepticon-stage0-engine-" + "d" * 12,
                endpoint=f"unix://{task_root}/socket/docker.sock",
                host_gateway="172.17.0.1",
                data_root=task_root / "engine-data",
                openshell_root=task_root / "openshell",
                task_volume="decepticon-stage0-root-" + "d" * 12,
                launcher_path=task_root / "stage0-launcher",
                docker_version="29.1.5",
                image=DIND_IMAGE,
                image_digest=DIND_IMAGE_DIGEST,
            )

        def stop(self, identity: NestedEngineIdentity) -> None:
            assert identity.container_id == "d" * 64
            self.stopped = True

    nested_engine = NestedEngine()
    driver = ProductTrialDriver(
        source_root=ROOT,
        launcher=Path("/bin/true"),
        nested_engine=nested_engine,
    )
    grounding = load_implementation(IMPLEMENTATION).source_commit
    driver._preflight = DriverPreflight(
        grounding_commit=grounding,
        actual_commit=grounding,
        source_dirty=False,
        source_delta_paths=(),
    )
    implementation = load_implementation(IMPLEMENTATION).model_copy(
        update={"required_services": ["duplicate", "duplicate"]}
    )
    task_root = tmp_path / "trial"
    task_root.mkdir(mode=0o700)

    record = driver.capture(
        TrialRequest(
            attempt_id="warmup-1",
            warmup=True,
            trial_index=None,
            task_root=task_root,
            implementation=implementation,
            scenario=load_scenario(SCENARIO),
        )
    )

    assert nested_engine.stopped is True
    assert record.eligible is False
    assert record.failure is not None
    assert record.failure.code == "PRECONDITION"
    assert record.failure.cleanup_state == "complete"
    lifecycle = json.loads((task_root / "diagnostic/lifecycle.json").read_text())
    assert lifecycle["engine_cleanup_complete"] is True


def test_product_driver_retains_lifecycle_when_outer_engine_start_fails(
    tmp_path: Path,
) -> None:
    class NestedEngine(NestedDockerEngine):
        def start(self, task_root: Path, *, run_id: str) -> NestedEngineIdentity:
            del task_root, run_id
            raise NestedEngineError("outer engine admission failed")

    driver = ProductTrialDriver(
        source_root=ROOT,
        launcher=Path("/bin/true"),
        nested_engine=NestedEngine(),
    )
    grounding = load_implementation(IMPLEMENTATION).source_commit
    driver._preflight = DriverPreflight(
        grounding_commit=grounding,
        actual_commit=grounding,
        source_dirty=False,
        source_delta_paths=(),
    )
    task_root = tmp_path / "trial"
    task_root.mkdir(mode=0o700)

    record = driver.capture(
        TrialRequest(
            attempt_id="warmup-1",
            warmup=True,
            trial_index=None,
            task_root=task_root,
            implementation=load_implementation(IMPLEMENTATION),
            scenario=load_scenario(SCENARIO),
        )
    )

    assert record.failure is not None
    assert record.failure.code == "CLEANUP_INCOMPLETE"
    evidence = task_root / record.failure.evidence_ref
    assert evidence.is_file()
    lifecycle = json.loads(evidence.read_text())
    assert lifecycle["engine_cleanup_complete"] is False


def test_product_driver_records_engine_cleanup_before_install_preflight(
    tmp_path: Path,
) -> None:
    class NestedEngine(NestedDockerEngine):
        stopped = False

        def start(self, task_root: Path, *, run_id: str) -> NestedEngineIdentity:
            return NestedEngineIdentity(
                run_id=run_id,
                container_id="c" * 64,
                container_name="decepticon-stage0-engine-" + "c" * 12,
                endpoint=f"unix://{task_root}/socket/docker.sock",
                host_gateway="172.17.0.1",
                data_root=task_root / "engine-data",
                openshell_root=task_root / "openshell",
                task_volume="decepticon-stage0-root-" + "c" * 12,
                launcher_path=task_root / "stage0-launcher",
                docker_version="29.1.5",
                image=DIND_IMAGE,
                image_digest=DIND_IMAGE_DIGEST,
            )

        def stop(self, identity: NestedEngineIdentity) -> None:
            assert identity.container_id == "c" * 64
            self.stopped = True

    nested_engine = NestedEngine()

    def fail_measurement(
        identity: NestedEngineIdentity, scenario: ScenarioContract
    ) -> PhaseMeasurementSession:
        del identity, scenario
        raise MeasurementError("measurement setup failed")

    driver = ProductTrialDriver(
        source_root=ROOT,
        launcher=Path("/bin/true"),
        nested_engine=nested_engine,
        measurement_factory=fail_measurement,
    )
    grounding = load_implementation(IMPLEMENTATION).source_commit
    driver._preflight = DriverPreflight(
        grounding_commit=grounding,
        actual_commit=grounding,
        source_dirty=False,
        source_delta_paths=(),
    )
    task_root = tmp_path / "trial"
    task_root.mkdir(mode=0o700)

    record = driver.capture(
        TrialRequest(
            attempt_id="warmup-1",
            warmup=True,
            trial_index=None,
            task_root=task_root,
            implementation=load_implementation(IMPLEMENTATION),
            scenario=load_scenario(SCENARIO),
        )
    )

    assert nested_engine.stopped is True
    assert record.failure is not None
    assert record.failure.code == "MEASUREMENT_INCOMPLETE"
    lifecycle = json.loads((task_root / "diagnostic/lifecycle.json").read_text())
    assert lifecycle["identity"]["run_id"].startswith("stage0-")
    assert lifecycle["engine_cleanup_complete"] is True


def test_product_driver_records_cleanup_when_initial_lifecycle_write_fails(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    class NestedEngine(NestedDockerEngine):
        stopped = False

        def start(self, task_root: Path, *, run_id: str) -> NestedEngineIdentity:
            return NestedEngineIdentity(
                run_id=run_id,
                container_id="b" * 64,
                container_name="decepticon-stage0-engine-" + "b" * 12,
                endpoint=f"unix://{task_root}/socket/docker.sock",
                host_gateway="172.17.0.1",
                data_root=task_root / "engine-data",
                openshell_root=task_root / "openshell",
                task_volume="decepticon-stage0-root-" + "b" * 12,
                launcher_path=task_root / "stage0-launcher",
                docker_version="29.1.5",
                image=DIND_IMAGE,
                image_digest=DIND_IMAGE_DIGEST,
            )

        def stop(self, identity: NestedEngineIdentity) -> None:
            assert identity.container_id == "b" * 64
            self.stopped = True

    original_write_text = Path.write_text
    failed = False

    def fail_first_lifecycle_write(
        path: Path,
        data: str,
        encoding: str | None = None,
        errors: str | None = None,
        newline: str | None = None,
    ) -> int:
        nonlocal failed
        if path.name == "lifecycle.json" and not failed:
            failed = True
            raise OSError("diagnostic disk write failed")
        return original_write_text(
            path,
            data,
            encoding=encoding,
            errors=errors,
            newline=newline,
        )

    monkeypatch.setattr(Path, "write_text", fail_first_lifecycle_write)
    nested_engine = NestedEngine()
    driver = ProductTrialDriver(
        source_root=ROOT,
        launcher=Path("/bin/true"),
        nested_engine=nested_engine,
    )
    grounding = load_implementation(IMPLEMENTATION).source_commit
    driver._preflight = DriverPreflight(
        grounding_commit=grounding,
        actual_commit=grounding,
        source_dirty=False,
        source_delta_paths=(),
    )
    task_root = tmp_path / "trial"
    task_root.mkdir(mode=0o700)

    record = driver.capture(
        TrialRequest(
            attempt_id="warmup-1",
            warmup=True,
            trial_index=None,
            task_root=task_root,
            implementation=load_implementation(IMPLEMENTATION),
            scenario=load_scenario(SCENARIO),
        )
    )

    assert nested_engine.stopped is True
    assert record.failure is not None
    assert record.failure.code == "PRODUCT_STARTUP"
    assert record.failure.cleanup_state == "complete"
    lifecycle = json.loads((task_root / record.failure.evidence_ref).read_text())
    assert lifecycle["cleanup_complete"] is True
    assert lifecycle["engine_cleanup_complete"] is True


@pytest.mark.parametrize("use_image_bundle", [True, False], ids=["bundle", "source-build"])
def test_product_driver_runs_real_safe_preflight_slice_then_retains_failure(
    tmp_path: Path,
    use_image_bundle: bool,
) -> None:
    class NestedEngine:
        def __init__(self) -> None:
            self.stopped = False
            self.synced = False

        def start(self, task_root: Path, *, run_id: str) -> NestedEngineIdentity:
            return NestedEngineIdentity(
                run_id=run_id,
                container_id="e" * 64,
                container_name="decepticon-stage0-engine-" + "e" * 12,
                endpoint=f"unix://{task_root}/socket/docker.sock",
                # Loopback: the fake engine never connects, so binding the
                # replay server must not depend on a host docker bridge.
                host_gateway="127.0.0.1",
                data_root=task_root / "engine-data",
                openshell_root=task_root / "openshell",
                task_volume="decepticon-stage0-root-" + "e" * 12,
                launcher_path=task_root / "stage0-launcher",
                docker_version="29.1.5",
                image=DIND_IMAGE,
                image_digest=DIND_IMAGE_DIGEST,
            )

        def sync_task_root(
            self,
            identity: NestedEngineIdentity,
            task_root: Path,
            launcher: Path,
        ) -> None:
            assert identity.task_volume == "decepticon-stage0-root-" + "e" * 12
            assert task_root.name == "trial"
            self.launcher = launcher
            self.synced = True

        def launcher_command(
            self,
            identity: NestedEngineIdentity,
            arguments: list[str],
            environment: dict[str, str],
            *,
            interactive: bool,
            stdin: bool = False,
        ) -> list[str]:
            del identity, environment, interactive, stdin
            return [str(self.launcher), *arguments]

        def host_pid(self, identity: NestedEngineIdentity) -> int:
            del identity
            return 101

        def allocated_bytes(self, identity: NestedEngineIdentity) -> int:
            del identity
            return 4096

        def image_digests(
            self, identity: NestedEngineIdentity, references: list[str]
        ) -> dict[str, str]:
            del identity
            return {reference: "sha256:" + "a" * 64 for reference in references}

        def read_task_text(self, identity: NestedEngineIdentity, path: Path) -> str:
            del identity, path
            return "stage0-v1\n"

        def read_workspace_text(
            self,
            identity: NestedEngineIdentity,
            projection: WorkspaceProjectionReceipt,
            path: str,
        ) -> str:
            del identity, projection, path
            return "stage0-v1\n"

        def project_workspace_inputs(
            self,
            identity: NestedEngineIdentity,
            langgraph_id: str,
            files: dict[str, bytes],
        ) -> WorkspaceProjectionReceipt:
            del identity, langgraph_id, files
            raise AssertionError("preflight slice must not reach workspace projection")

        def stop(self, identity: NestedEngineIdentity) -> None:
            assert identity.container_id == "e" * 64
            self.stopped = True

    class System:
        def __init__(self) -> None:
            self.build_calls = 0
            self.load_calls = 0

        def source_revision(self, source_root: Path, grounding: str) -> SourceRevision:
            del source_root
            return SourceRevision(
                grounding_commit=grounding,
                actual_commit=grounding,
                changed_paths=(),
            )

        def source_dirty(self, source_root: Path) -> bool:
            return False

        def run(
            self,
            command: list[str],
            *,
            cwd: Path,
            env: dict[str, str] | None = None,
        ) -> str:
            del env
            if command[1:3] == ["version", "--format"]:
                return "27.0"
            if command[1:4] == ["compose", "version", "--short"]:
                return "2.30"
            if command[-2:] == ["config", "--services"]:
                return "\n".join(EXPECTED_SERVICES) + "\n"
            if command[-2:] == ["config", "--images"]:
                return "\n".join(
                    [
                        "postgres:17-alpine",
                        "ghcr.io/bittersecurity/decepticon-litellm:dev",
                        "neo4j:5.26.28-community",
                        "ghcr.io/bittersecurity/decepticon-sandbox:dev",
                        "ghcr.io/bittersecurity/decepticon-langgraph:dev",
                        "ghcr.io/bittersecurity/decepticon-cli:dev",
                        "quay.io/ai-openshell/gateway:0.1.12",
                        "decepticon-public-web:local",
                        "ghcr.io/bittersecurity/decepticon-skillogy:dev",
                    ]
                )
            if command[-1:] == ["build"]:
                self.build_calls += 1
                # The source-build branch needs every local Docker COPY input
                # in the isolated build context, even when a bundle run passes.
                for dockerfile in (cwd / "containers").glob("*.Dockerfile"):
                    for line in dockerfile.read_text(encoding="utf-8").splitlines():
                        parts = line.split(None, 1)
                        if not parts or parts[0].upper() not in {"COPY", "ADD"}:
                            continue
                        tokens = shlex.split(line)
                        if any(token.startswith("--from=") for token in tokens[1:]):
                            continue
                        operands = [token for token in tokens[1:] if not token.startswith("--")]
                        for source in operands[:-1]:
                            assert (cwd / source).exists(), f"{dockerfile.name}: {source}"
                return ""
            if "load" in command and "--input" in command:
                self.load_calls += 1
                return "Loaded image bundle"
            raise AssertionError(f"unexpected command: {command}")

        def which(self, executable: str) -> str | None:
            return "/usr/bin/" + executable

        def cgroup_controllers(self) -> tuple[str, ...]:
            return ("cpu", "memory", "pids")

        def platform(self) -> tuple[str, str, str]:
            return ("Linux", "test-kernel", "x86_64")

    invocations = tmp_path / "launcher-invocations.log"
    launcher = tmp_path / "decepticon"
    launcher.write_text(
        f"#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{invocations}'\nprintf 'launcher-help\\n'\n"
    )
    launcher.chmod(0o700)
    engine = FakeStackEngine()
    nested_engine = NestedEngine()
    image_bundle = tmp_path / "images.tar"
    image_bundle.write_bytes(b"stage0 image bundle")
    system = System()

    class MeasurementProbe:
        ownership = ownership_provenance()

        def __init__(self) -> None:
            self.index = 0

        def snapshot(self) -> CgroupSnapshot:
            self.index += 1
            return CgroupSnapshot(
                ts_monotonic_ns=self.index * 10_000_000,
                cpu_usec=self.index,
                memory_bytes=1024,
            )

    driver = ProductTrialDriver(
        source_root=ROOT,
        launcher=launcher,
        system=system,
        stack_engine=engine,
        nested_engine=nested_engine,
        image_bundle=image_bundle if use_image_bundle else None,
        measurement_factory=lambda identity, scenario: PhaseMeasurementSession(
            probe=MeasurementProbe(),
            disk_bytes=lambda: 4096,
            sample_interval_ms=scenario.timings.sample_interval_ms,
            maximum_sample_gap_ms=scenario.timings.maximum_sample_gap_ms,
        ),
        sleep=lambda seconds: None,
    )
    preflight = driver.preflight()
    assert preflight.source_dirty is False

    task_root = tmp_path / "trial"
    task_root.mkdir(mode=0o700)
    request = TrialRequest(
        attempt_id="warmup-1",
        warmup=True,
        trial_index=None,
        task_root=task_root,
        implementation=load_implementation(IMPLEMENTATION),
        scenario=load_scenario(SCENARIO),
    )
    record = driver.capture(request)

    assert record.eligible is False
    assert record.failure is not None
    lifecycle_path = task_root / "diagnostic/lifecycle.json"
    assert record.failure.code == "PRODUCT_BEHAVIOR", lifecycle_path.read_text()
    assert record.failure.cleanup_state == "complete"

    diagnostic = json.loads((task_root / "diagnostic/preflight.json").read_text())
    assert diagnostic["rendered_services"] == sorted(EXPECTED_SERVICES)
    assert diagnostic["product_started"] is True
    assert "launcher-help" in (task_root / "diagnostic/launcher-help.log").read_text()
    isolated_home = task_root / "decepticon-home"
    assert (isolated_home / "workspace").is_dir()
    assert not (isolated_home / "workspace").is_symlink()
    assert (isolated_home / ".env.example").is_file()
    assert (isolated_home / "config/litellm.yaml").is_file()
    assert (isolated_home / "containers/quantum-agent.Dockerfile").is_file()
    assert (isolated_home / "crates/agent/Cargo.toml").is_file()
    assert (isolated_home / "migrations/python-checkpoint/Cargo.toml").is_file()
    assert (isolated_home / "sandbox/tools/scanner/Cargo.toml").is_file()
    assert (isolated_home / "sandbox/tools/web/Cargo.toml").is_file()
    assert not (isolated_home / "runtime").exists()
    assert not (isolated_home / "containers/langgraph.Dockerfile").exists()
    assert not (isolated_home / "config").is_symlink()
    assert not (isolated_home / "containers").is_symlink()
    assert (isolated_home / "config").stat().st_mode & 0o777 == 0o500
    assert (isolated_home / "config/litellm.yaml").stat().st_mode & 0o777 == 0o400
    assert (isolated_home / ".starred").is_file()
    assert (isolated_home / "containers/postgres-init").stat().st_mode & 0o777 == 0o500
    assert (
        isolated_home / "containers/postgres-init/02-bloodhound-db.sh"
    ).stat().st_mode & 0o777 == 0o400
    env_text = (isolated_home / ".env").read_text()
    assert "stage0-local-replay-key" in env_text
    assert "DO_NOT_TRACK=1" in env_text
    assert f"DECEPTICON_HOME={isolated_home}" in env_text
    assert "DECEPTICON_OPENSHELL_IMAGE=ghcr.io/bittersecurity/decepticon-sandbox:dev" in env_text
    assert "POSTGRES_PASSWORD=decepticon" not in env_text
    invocation_lines = invocations.read_text().splitlines()
    assert any(line.startswith("serve --engagement stage0-target-") for line in invocation_lines)
    assert any(line.startswith("attach stage0-target-") for line in invocation_lines)
    assert engine.down_calls == 1
    assert system.build_calls == (0 if use_image_bundle else 1)
    assert system.load_calls == (1 if use_image_bundle else 0)
    assert nested_engine.synced is True
    assert nested_engine.stopped is True
    lifecycle = json.loads(lifecycle_path.read_text())
    assert lifecycle["cleanup_complete"] is True
    assert lifecycle["engine_cleanup_complete"] is True
    assert "daemon_cleanup_complete" not in lifecycle
    assert "daemon_owned_process" not in lifecycle
    assert lifecycle["shared_start_mode"] == "clients/launcher/cmd/start.go:runStartMode"
    assert "product workload failed" in lifecycle["blocker"]


def stack_identity(tmp_path: Path) -> StackIdentity:
    home = tmp_path / "home"
    home.mkdir()
    compose = home / "docker-compose.yml"
    env_file = home / ".env"
    compose.write_text("services: {}\n")
    env_file.write_text("SENTINEL=stage0\n")
    return StackIdentity(
        run_id="stage0-0123456789abcdef",
        stack_name="stage0-01234567",
        project="decepticon-stage0-01234567",
        engagement="stage0-target-01234567",
        home=home,
        compose_files=(compose,),
        env_file=env_file,
        expected_services=EXPECTED_SERVICES,
    )


class FakeStackEngine:
    def __init__(self) -> None:
        self.resources: list[EngineResource] = []
        self.down_calls = 0
        self.removed: list[tuple[str, str]] = []
        self.down_error: Exception | None = None

    def discover(self, identity: StackIdentity) -> list[EngineResource]:
        del identity
        return list(self.resources)

    def compose_down(self, identity: StackIdentity) -> None:
        del identity
        self.down_calls += 1
        if self.down_error is not None:
            raise self.down_error

    def remove_exact(self, resource: EngineResource) -> None:
        self.removed.append((resource.kind, resource.immutable_id))


def owned_container(identity: StackIdentity, service: str, resource_id: str) -> EngineResource:
    return EngineResource(
        kind="container",
        immutable_id=resource_id,
        labels={
            "com.docker.compose.project": identity.project,
            "com.docker.compose.service": service,
        },
    )


def test_stack_lifecycle_cleans_partial_start_and_preserves_decoys(tmp_path: Path) -> None:
    identity = stack_identity(tmp_path)
    engine = FakeStackEngine()
    lifecycle = StackLifecycle(identity, engine)
    lifecycle.arm()

    def partial_start() -> None:
        engine.resources = [
            owned_container(identity, "postgres", "a" * 64),
            EngineResource(
                kind="container",
                immutable_id="b" * 64,
                labels={
                    "com.docker.compose.project": "decepticon-stage0-decoy",
                    "com.docker.compose.service": "postgres",
                },
            ),
        ]
        raise RuntimeError("startup failed")

    with pytest.raises(RuntimeError, match="startup failed"):
        lifecycle.execute(partial_start)

    assert engine.down_calls == 1
    assert engine.removed == [("container", "a" * 64)]
    lifecycle.cleanup()
    assert engine.down_calls == 1
    assert engine.removed == [("container", "a" * 64)]


def test_stack_lifecycle_claims_sandbox_by_gateway_id_and_full_binding(
    tmp_path: Path,
) -> None:
    identity = stack_identity(tmp_path)
    engine = FakeStackEngine()
    lifecycle = StackLifecycle(identity, engine)
    lifecycle.arm()
    binding = "a" * 52
    sandbox_id = "sandbox-immutable-id"
    engine.resources = [
        EngineResource(
            kind="sandbox",
            immutable_id=sandbox_id,
            labels={"decepticon-binding": binding},
        )
    ]
    lifecycle.register_sandbox(sandbox_id=sandbox_id, binding=binding)

    with pytest.raises(RuntimeError, match="after sandbox"):
        lifecycle.execute(lambda: (_ for _ in ()).throw(RuntimeError("after sandbox")))

    assert engine.removed == [("sandbox", sandbox_id)]


def test_stack_lifecycle_rejects_ambiguous_owned_labels(tmp_path: Path) -> None:
    identity = stack_identity(tmp_path)
    engine = FakeStackEngine()
    lifecycle = StackLifecycle(identity, engine)
    lifecycle.arm()

    def ambiguous_start() -> None:
        engine.resources = [owned_container(identity, "not-a-rendered-service", "c" * 64)]

    with pytest.raises(StackLifecycleError, match="ambiguous"):
        lifecycle.execute(ambiguous_start)
    assert engine.down_calls == 1
    assert engine.removed == []


def test_stack_lifecycle_surfaces_cleanup_command_failure(tmp_path: Path) -> None:
    identity = stack_identity(tmp_path)
    engine = FakeStackEngine()
    engine.down_error = RuntimeError("compose down failed")
    lifecycle = StackLifecycle(identity, engine)
    lifecycle.arm()

    with pytest.raises(StackLifecycleError, match="compose down failed"):
        lifecycle.execute(lambda: None)
    assert engine.down_calls == 1


def test_stack_lifecycle_still_cleans_when_cleanup_measurement_cannot_start(
    tmp_path: Path,
) -> None:
    identity = stack_identity(tmp_path)
    engine = FakeStackEngine()
    lifecycle = StackLifecycle(identity, engine)
    lifecycle.arm()

    class BrokenScope:
        def __enter__(self) -> None:
            raise RuntimeError("measurement owner disappeared")

        def __exit__(self, exc_type, exc, traceback) -> None:
            del exc_type, exc, traceback

    with pytest.raises(StackLifecycleError, match="cleanup measurement"):
        lifecycle.execute(lambda: None, cleanup_scope=BrokenScope)

    assert engine.down_calls == 1
    assert lifecycle.cleaned is True


def test_stack_identity_rejects_broad_or_escaping_targets(tmp_path: Path) -> None:
    identity = stack_identity(tmp_path)
    with pytest.raises(ValidationError):
        StackIdentity.model_validate({**identity.model_dump(), "project": "decepticon"})
    with pytest.raises(ValidationError):
        StackIdentity.model_validate(
            {
                **identity.model_dump(),
                "compose_files": [str(tmp_path / "outside.yml")],
            }
        )


def test_launcher_pty_timeout_preserves_partial_diagnostic(tmp_path: Path) -> None:
    launcher = tmp_path / "launcher"
    launcher.write_text("#!/bin/sh\nprintf 'before-timeout\\n'\nsleep 5\n")
    launcher.chmod(0o700)
    diagnostic = tmp_path / "attach.log"

    with pytest.raises(BaselineDriverError, match="timed out"):
        _launcher_pty_command(
            [str(launcher), "attach"],
            {"PATH": os.environ["PATH"]},
            timeout=0.05,
            diagnostic=diagnostic,
        )

    assert "before-timeout" in diagnostic.read_text()
