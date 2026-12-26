"""Unit checks for the reconstructed A0 per-container measurement command."""

from __future__ import annotations

import importlib.util
from pathlib import Path

import pytest

MEASURE_PATH = Path(__file__).resolve().parents[5] / "benchmark" / "a0_efficiency" / "measure.py"


def load_measure():
    spec = importlib.util.spec_from_file_location("a0_efficiency_measure", MEASURE_PATH)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


measure = load_measure()


def test_image_list_uses_the_requested_dev_tag() -> None:
    images = measure.required_images("dev")
    assert "ghcr.io/bittersecurity/decepticon-langgraph:dev" in images
    assert "decepticon-public-web:local" in images
    assert len(images) == 9


def test_cgroup_path_uses_docker_id_directory(tmp_path: Path) -> None:
    container_id = "a" * 64
    cgroup = tmp_path / "docker" / container_id
    cgroup.mkdir(parents=True)
    (cgroup / "memory.current").write_text("1\n", encoding="utf-8")
    (cgroup / "cpu.stat").write_text("usage_usec 2\n", encoding="utf-8")
    resolved = measure.container_cgroup_path(container_id, cgroup_root=tmp_path)
    assert resolved == cgroup
    scope = tmp_path / "system.slice" / f"docker-{container_id}.scope"
    scope.mkdir(parents=True)
    (scope / "memory.current").write_text("1\n", encoding="utf-8")
    (scope / "cpu.stat").write_text("usage_usec 2\n", encoding="utf-8")
    missing_root = tmp_path / "missing"
    missing_root.mkdir()
    (missing_root / "system.slice").mkdir()
    with pytest.raises(measure.MeasureError, match="cgroup path is missing"):
        measure.container_cgroup_path(container_id, cgroup_root=missing_root)


def test_one_shot_services_are_excluded_from_idle_samples() -> None:
    assert "openshell-gateway-init" in measure.ONE_SHOT_SERVICES
    assert "openshell-public-web-image" in measure.ONE_SHOT_SERVICES
    assert set(measure.IDLE_SERVICES).isdisjoint(measure.ONE_SHOT_SERVICES)
    assert len(measure.REQUIRED_SERVICES) == 11


def test_redact_removes_secret_values_and_secret_keys() -> None:
    payload = {
        "POSTGRES_PASSWORD": "super-secret",
        "note": "token super-secret stays out",
        "service": "postgres",
    }
    cleaned = measure.redact(payload, ["super-secret"])
    assert cleaned["POSTGRES_PASSWORD"] == "<redacted>"
    assert "super-secret" not in cleaned["note"]
    assert cleaned["service"] == "postgres"


def test_tree_bytes_counts_a_readable_directory(tmp_path: Path) -> None:
    target = tmp_path / "volume"
    target.mkdir()
    (target / "blob").write_bytes(b"abcd")
    assert measure.tree_bytes(target) > 0


def test_self_check_passes() -> None:
    measure.self_check()
