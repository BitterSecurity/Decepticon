"""Exercise the metadata checker in a disposable source tree."""

from __future__ import annotations

import hashlib
import json
import shutil
import subprocess
import sys
import tomllib
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = "scripts/maintenance/dev_versions.py"


@pytest.fixture
def checkout(tmp_path: Path) -> Path:
    files = [
        SCRIPT,
        "clients/tui/package.json",
        "package-lock.json",
        "pyproject.toml",
        "uv.lock",
        "packages/decepticon/decepticon/telemetry/config.py",
        "runtime/quantum-agent/Cargo.toml",
        "runtime/quantum-agent/Cargo.lock",
        "runtime/quantum-agent/assets/work_graph_inventory.json",
        "runtime/quantum-agent/assets/work_graph_manifest.json",
        "runtime/quantum-agent/assets/work_graph_pin.sha256",
        "runtime/quantum-agent/src/telemetry/config.rs",
        "runtime/quantum-agent/src/telemetry/tests.rs",
        "containers/cli.Dockerfile",
        "containers/quantum-agent.Dockerfile",
        "docker-compose.yml",
    ]
    for name in ("decepticon", "decepticon-core", "decepticon-sdk"):
        files.extend(
            [
                f"packages/{name}/pyproject.toml",
                f"packages/{name}/{name.replace('-', '_')}/__init__.py",
            ]
        )
    for path in files:
        (tmp_path / path).parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(ROOT / path, tmp_path / path)
    (tmp_path / "VERSION").write_text("12.34.56\n")
    return tmp_path


def run(root: Path, *args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, str(root / SCRIPT), *args], capture_output=True, text=True, check=False
    )


def snapshot(root: Path) -> dict[Path, bytes]:
    return {p: p.read_bytes() for p in root.rglob("*") if p.is_file()}


def test_only_development_fields_change(checkout: Path) -> None:
    before = snapshot(checkout)
    check = run(checkout)
    assert check.returncode == 1 and len(check.stdout.splitlines()) == 19
    assert snapshot(checkout) == before
    result = run(checkout, "--write")
    assert result.returncode == 0, result.stderr
    assert result.stdout == check.stdout
    lock = checkout / "uv.lock"
    original = tomllib.loads(before[lock].decode())
    for package in original["package"]:
        if package["name"] in {
            "decepticon",
            "decepticon-core",
            "decepticon-sdk",
            "decepticon-workspace",
        }:
            package["version"] = "12.34.56.dev0"
    assert tomllib.loads(lock.read_text()) == original
    npm = checkout / "package-lock.json"
    expected = json.loads(before[npm])
    expected["packages"]["clients/tui"]["version"] = "12.34.56-dev"
    assert json.loads(npm.read_text()) == expected
    rust = checkout / "runtime/quantum-agent"
    cargo = rust / "Cargo.toml"
    cargo_lock = rust / "Cargo.lock"
    assert tomllib.loads(cargo.read_text())["package"]["version"] == "12.34.56-dev"
    local = [
        package
        for package in tomllib.loads(cargo_lock.read_text())["package"]
        if package["name"] == "decepticon-quantum-runtime"
    ]
    assert len(local) == 1 and local[0]["version"] == "12.34.56-dev"
    inventory = rust / "assets/work_graph_inventory.json"
    expected_inventory = json.loads(before[inventory])
    for entry in expected_inventory["groups"]["quantum_api"]:
        if entry["path"] in {"Cargo.toml", "Cargo.lock"}:
            entry["sha256"] = hashlib.sha256((rust / entry["path"]).read_bytes()).hexdigest()
    assert json.loads(inventory.read_text()) == expected_inventory
    assert (rust / "assets/work_graph_manifest.json").read_bytes() == before[
        rust / "assets/work_graph_manifest.json"
    ]
    assert (rust / "assets/work_graph_pin.sha256").read_bytes() == before[
        rust / "assets/work_graph_pin.sha256"
    ]
    assert 'DEV_VERSION: &str = "12.34.56-dev"' in (rust / "src/telemetry/config.rs").read_text()
    assert "ARG VERSION=12.34.56-dev" in (checkout / "containers/cli.Dockerfile").read_text()
    assert (
        "ARG VERSION=12.34.56-dev" in (checkout / "containers/quantum-agent.Dockerfile").read_text()
    )
    assert "VERSION: ${VERSION:-12.34.56-dev}" in (checkout / "docker-compose.yml").read_text()
    after = snapshot(checkout)
    assert run(checkout).returncode == 0
    assert run(checkout, "--write").stdout == ""
    assert snapshot(checkout) == after


@pytest.mark.parametrize("invalid", ["12.1", "1.2.3-rc.1", "1.2.3\n4.5.6", "01.2.3"])
def test_invalid_base_leaves_checkout_intact(checkout: Path, invalid: str) -> None:
    (checkout / "VERSION").write_text(invalid)
    before = snapshot(checkout)
    result = run(checkout, "--write")
    assert result.returncode == 2 and result.stderr.startswith("error: ")
    assert snapshot(checkout) == before


def test_stamped_metadata_is_not_rewritten(checkout: Path) -> None:
    path = checkout / "package-lock.json"
    data = json.loads(path.read_bytes())
    data["packages"]["clients/tui"]["version"] = "1.2.3"
    path.write_text(json.dumps(data, indent=2))
    before = snapshot(checkout)
    result = run(checkout, "--write")
    assert result.returncode == 2 and result.stderr.startswith("error: ")
    assert snapshot(checkout) == before


def test_stale_work_graph_inventory_is_not_silently_repaired(checkout: Path) -> None:
    path = checkout / "runtime/quantum-agent/assets/work_graph_inventory.json"
    path.write_text(
        path.read_text().replace(
            '"path":"Cargo.toml","sha256":"', '"path":"Cargo.toml","sha256":"0'
        )
    )
    before = snapshot(checkout)
    result = run(checkout, "--write")
    assert result.returncode == 2 and "stale digest" in result.stderr
    assert snapshot(checkout) == before
