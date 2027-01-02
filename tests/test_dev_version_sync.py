"""Exercise the metadata checker in a disposable source tree."""

from __future__ import annotations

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
    assert check.returncode == 1 and len(check.stdout.splitlines()) == 11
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
