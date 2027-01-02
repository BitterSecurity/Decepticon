"""Exercise the metadata checker in a disposable source tree."""

from __future__ import annotations

import hashlib
import json
import os
import runpy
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
        "clients/launcher/cmd/root.go",
        "clients/tui/package.json",
        "package-lock.json",
        "pyproject.toml",
        "uv.lock",
        "packages/decepticon/decepticon/telemetry/config.py",
        "crates/agent/Cargo.toml",
        "crates/agent/Cargo.lock",
        "crates/agent/assets/work_graph_inventory.json",
        "crates/agent/assets/work_graph_manifest.json",
        "crates/agent/assets/work_graph_pin.sha256",
        "crates/agent/src/telemetry/config.rs",
        "crates/agent/src/telemetry/tests.rs",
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
    assert check.returncode == 1 and len(check.stdout.splitlines()) == 20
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
    assert (
        'const devVersion = "12.34.56-dev"'
        in (checkout / "clients/launcher/cmd/root.go").read_text()
    )
    rust = checkout / "crates/agent"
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


@pytest.mark.parametrize(
    ("old", "new"),
    [
        ('const devVersion = "3.0.0-dev"', 'const devVersion = "3.0.0"'),
        ('var version = "dev"', 'var version = "3.0.0"'),
    ],
)
def test_go_release_stamp_is_not_rewritten_as_development_metadata(
    checkout: Path, old: str, new: str
) -> None:
    path = checkout / "clients/launcher/cmd/root.go"
    path.write_text(path.read_text().replace(old, new))
    before = snapshot(checkout)
    result = run(checkout, "--write")
    assert result.returncode == 2 and result.stderr.startswith("error: ")
    assert snapshot(checkout) == before


def test_stale_work_graph_inventory_is_not_silently_repaired(checkout: Path) -> None:
    path = checkout / "crates/agent/assets/work_graph_inventory.json"
    path.write_text(
        path.read_text().replace(
            '"path":"Cargo.toml","sha256":"', '"path":"Cargo.toml","sha256":"0'
        )
    )
    before = snapshot(checkout)
    result = run(checkout, "--write")
    assert result.returncode == 2 and "stale digest" in result.stderr
    assert snapshot(checkout) == before


def test_write_error_restores_all_original_files(
    checkout: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    module = runpy.run_path(str(ROOT / SCRIPT))
    pending = module["changes"](checkout)
    before = snapshot(checkout)
    fail_at = list(pending)[2]
    real_replace = os.replace
    failed = False

    def fail_once(source: os.PathLike[str], destination: os.PathLike[str]) -> None:
        nonlocal failed
        if destination == fail_at and not failed:
            failed = True
            raise OSError("simulated write error")
        real_replace(source, destination)

    monkeypatch.setattr(os, "replace", fail_once)
    with pytest.raises(OSError, match="simulated write error"):
        module["write_changes"](checkout, pending)
    assert failed
    assert snapshot(checkout) == before
    assert not list(checkout.glob(".dev-version-sync-*"))


def test_unfinished_transaction_requires_inspection(checkout: Path) -> None:
    (checkout / ".dev-version-sync-interrupted").mkdir()
    before = snapshot(checkout)
    result = run(checkout, "--write")
    assert result.returncode == 2
    assert "unfinished" in result.stderr
    assert snapshot(checkout) == before


def test_external_edit_during_write_is_preserved(
    checkout: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    module = runpy.run_path(str(ROOT / SCRIPT))
    pending = module["changes"](checkout)
    before = snapshot(checkout)
    edited = list(pending)[2]
    first = next(iter(pending))
    real_replace = os.replace
    edited_once = False

    def edit_after_first_replace(source: os.PathLike[str], destination: os.PathLike[str]) -> None:
        nonlocal edited_once
        real_replace(source, destination)
        if destination == first and not edited_once:
            edited_once = True
            edited.write_bytes(edited.read_bytes() + b"\n# concurrent edit\n")

    monkeypatch.setattr(os, "replace", edit_after_first_replace)
    with pytest.raises(OSError, match="source changed during version sync"):
        module["write_changes"](checkout, pending)
    after = snapshot(checkout)
    assert after[edited] == before[edited] + b"\n# concurrent edit\n"
    assert {path: value for path, value in after.items() if path != edited} == {
        path: value for path, value in before.items() if path != edited
    }


def test_external_go_version_edit_during_write_is_preserved(
    checkout: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    module = runpy.run_path(str(ROOT / SCRIPT))
    pending = module["changes"](checkout)
    edited = checkout / "clients/launcher/cmd/root.go"
    first = next(iter(pending))
    assert first != edited and edited in pending
    before = snapshot(checkout)
    real_replace = os.replace
    changed = False

    def edit_go_after_first_replace(
        source: os.PathLike[str], destination: os.PathLike[str]
    ) -> None:
        nonlocal changed
        real_replace(source, destination)
        if destination == first and not changed:
            changed = True
            edited.write_bytes(edited.read_bytes() + b"\n// concurrent edit\n")

    monkeypatch.setattr(os, "replace", edit_go_after_first_replace)
    with pytest.raises(OSError, match="source changed during version sync"):
        module["write_changes"](checkout, pending)
    after = snapshot(checkout)
    assert changed and after[edited] == before[edited] + b"\n// concurrent edit\n"
    assert {path: value for path, value in after.items() if path != edited} == {
        path: value for path, value in before.items() if path != edited
    }


def test_later_failure_rolls_back_go_version(
    checkout: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    module = runpy.run_path(str(ROOT / SCRIPT))
    pending = module["changes"](checkout)
    go = checkout / "clients/launcher/cmd/root.go"
    later = checkout / "docker-compose.yml"
    assert list(pending).index(go) < list(pending).index(later)
    before = snapshot(checkout)
    real_replace = os.replace
    failed = False

    def fail_after_go_replace(source: os.PathLike[str], destination: os.PathLike[str]) -> None:
        nonlocal failed
        if destination == later and not failed:
            failed = True
            raise OSError("simulated later write error")
        real_replace(source, destination)

    monkeypatch.setattr(os, "replace", fail_after_go_replace)
    with pytest.raises(OSError, match="simulated later write error"):
        module["write_changes"](checkout, pending)
    assert failed and snapshot(checkout) == before


def test_cleanup_error_reports_applied_state(
    checkout: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    module = runpy.run_path(str(ROOT / SCRIPT))
    pending = module["changes"](checkout)

    def fail_cleanup(path: Path) -> None:
        raise OSError(f"cannot remove {path}")

    monkeypatch.setattr(shutil, "rmtree", fail_cleanup)
    module["write_changes"](checkout, pending)
    assert module["changes"](checkout) == {}
    assert "version sync applied" in capsys.readouterr().err


def test_external_edit_before_backup_is_preserved(
    checkout: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    module = runpy.run_path(str(ROOT / SCRIPT))
    pending = module["changes"](checkout)
    before = snapshot(checkout)
    edited = list(pending)[2]
    original_copy = shutil.copy2
    changed = False

    def edit_before_backup(source: Path, destination: Path) -> Path:
        nonlocal changed
        if not changed:
            changed = True
            edited.write_bytes(edited.read_bytes() + b"\n# concurrent edit\n")
        return original_copy(source, destination)

    monkeypatch.setattr(shutil, "copy2", edit_before_backup)
    with pytest.raises(OSError, match="changed while version sync replacements were staged"):
        module["write_changes"](checkout, pending)
    after = snapshot(checkout)
    assert after[edited] == before[edited] + b"\n# concurrent edit\n"
    assert {path: value for path, value in after.items() if path != edited} == {
        path: value for path, value in before.items() if path != edited
    }


def test_external_edit_after_replace_retains_recovery_copy(
    checkout: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    module = runpy.run_path(str(ROOT / SCRIPT))
    pending = module["changes"](checkout)
    first, second = list(pending)[:2]
    original = first.read_bytes()
    real_replace = os.replace

    def edit_then_fail(source: os.PathLike[str], destination: os.PathLike[str]) -> None:
        if destination == second:
            raise OSError("simulated later failure")
        real_replace(source, destination)
        if destination == first:
            first.write_bytes(first.read_bytes() + b"\n# concurrent edit\n")

    monkeypatch.setattr(os, "replace", edit_then_fail)
    with pytest.raises(OSError, match="rollback incomplete"):
        module["write_changes"](checkout, pending)
    assert first.read_bytes() == pending[first].encode("utf-8") + b"\n# concurrent edit\n"
    transactions = list(checkout.glob(".dev-version-sync-*"))
    assert len(transactions) == 1
    assert (transactions[0] / "previous" / first.relative_to(checkout)).read_bytes() == original
