from __future__ import annotations

from pathlib import Path

import pytest

from benchmark.product_runtime.containers import (
    ContainerMeasurementError,
    NestedContainerCgroupProbe,
    list_nested_docker_cgroups,
    nested_docker_cgroup_candidates,
    resolve_container_cgroup,
    sample_idle_window,
)
from benchmark.product_runtime.measurement import CgroupProbe, CgroupSnapshot
from benchmark.product_runtime.ownership import capture_cgroup_ownership

CONTAINER_ID = "a" * 64


def _write_cgroup(root: Path, *, cpu: int, current: int, peak: int) -> None:
    root.mkdir(parents=True)
    (root / "cpu.stat").write_text(
        f"usage_usec {cpu}\nuser_usec {cpu}\nsystem_usec 0\n",
        encoding="utf-8",
    )
    (root / "memory.current").write_text(f"{current}\n", encoding="utf-8")
    (root / "memory.peak").write_text(f"{peak}\n", encoding="utf-8")


def test_nested_docker_cgroup_prefers_exact_docker_id_path(tmp_path: Path) -> None:
    cgroup_root = tmp_path / "cgroup"
    nested = cgroup_root / "docker" / CONTAINER_ID
    systemd = cgroup_root / "system.slice" / f"docker-{CONTAINER_ID}.scope"
    _write_cgroup(nested, cpu=11, current=2048, peak=4096)
    _write_cgroup(systemd, cpu=99, current=1, peak=1)

    resolved = resolve_container_cgroup(CONTAINER_ID, cgroup_root=cgroup_root)
    probe = NestedContainerCgroupProbe(
        container_id=CONTAINER_ID,
        cgroup_root=cgroup_root,
        cgroup_path=resolved,
    )
    snapshot = probe.snapshot()

    assert resolved == nested
    assert snapshot.cpu_usec == 11
    assert snapshot.memory_current_bytes == 2048
    assert snapshot.memory_peak_bytes == 4096
    assert snapshot.cgroup_path == f"/docker/{CONTAINER_ID}"


def test_nested_cgroup_under_outer_engine_scope(tmp_path: Path) -> None:
    cgroup_root = tmp_path / "cgroup"
    outer = f"/system.slice/docker-{'b' * 64}.scope"
    nested = cgroup_root / outer.removeprefix("/") / "docker" / CONTAINER_ID
    _write_cgroup(nested, cpu=7, current=100, peak=150)

    resolved = resolve_container_cgroup(
        CONTAINER_ID,
        cgroup_root=cgroup_root,
        outer_cgroup_path=outer,
    )
    listed = list_nested_docker_cgroups(
        cgroup_root=cgroup_root,
        outer_cgroup_path=outer,
    )

    assert resolved == nested
    assert listed == [(CONTAINER_ID, nested)]


def test_missing_container_cgroup_is_rejected(tmp_path: Path) -> None:
    with pytest.raises(ContainerMeasurementError, match="missing"):
        resolve_container_cgroup(CONTAINER_ID, cgroup_root=tmp_path / "cgroup")


def test_candidate_paths_include_cgroupfs_and_systemd_layouts(tmp_path: Path) -> None:
    candidates = nested_docker_cgroup_candidates(
        CONTAINER_ID,
        cgroup_root=tmp_path,
        outer_cgroup_path="/outer",
    )
    assert tmp_path / "docker" / CONTAINER_ID in candidates
    assert tmp_path / "system.slice" / f"docker-{CONTAINER_ID}.scope" in candidates
    assert tmp_path / "outer" / "docker" / CONTAINER_ID in candidates


def test_whole_product_outer_probe_still_requires_one_owner(tmp_path: Path) -> None:
    proc_root = tmp_path / "proc"
    cgroup_root = tmp_path / "cgroup"
    process = proc_root / "101"
    process.mkdir(parents=True)
    owner_path = f"/system.slice/docker-{CONTAINER_ID}.scope"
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

    ownership = capture_cgroup_ownership(
        container_id=CONTAINER_ID,
        pid=101,
        proc_root=proc_root,
    )
    probe = CgroupProbe.discover(
        container_id=CONTAINER_ID,
        pid=101,
        proc_root=proc_root,
        cgroup_root=cgroup_root,
    )
    snapshot = probe.snapshot()

    assert ownership.cgroups[0].owner_id == "outer-engine"
    assert snapshot == CgroupSnapshot(
        ts_monotonic_ns=snapshot.ts_monotonic_ns,
        cpu_usec=123,
        memory_bytes=4096,
    )


def test_idle_window_records_cpu_delta_and_last_rss(tmp_path: Path) -> None:
    cgroup_root = tmp_path / "cgroup"
    nested = cgroup_root / "docker" / CONTAINER_ID
    _write_cgroup(nested, cpu=1_000_000, current=4096, peak=8192)
    probe = NestedContainerCgroupProbe(
        container_id=CONTAINER_ID,
        cgroup_root=cgroup_root,
        cgroup_path=nested,
    )

    def sleeper(_seconds: float) -> None:
        (nested / "cpu.stat").write_text(
            "usage_usec 1500000\nuser_usec 1500000\nsystem_usec 0\n",
            encoding="utf-8",
        )
        (nested / "memory.current").write_text("3072\n", encoding="utf-8")
        (nested / "memory.peak").write_text("9000\n", encoding="utf-8")

    idle = sample_idle_window(
        {"postgres": probe},
        idle_seconds=0.01,
        sample_interval_ms=10,
        sleeper=sleeper,
    )
    row = idle["containers"]["postgres"]
    assert row["idle_cpu_seconds"] == 0.5
    assert row["idle_memory_current_bytes"] == 3072
    assert row["memory_peak_bytes"] == 9000
    assert row["cgroup_path"] == f"/docker/{CONTAINER_ID}"
