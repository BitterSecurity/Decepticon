"""Dev-version source synchronization.

Root ``VERSION`` records the latest published final release. Every
unstamped/dev source field must derive from it (``<base>.dev0`` for Python,
``<base>-dev`` elsewhere) so dev builds report e.g. ``2.2.2-dev`` and never
a bare ``0.0.0``. After a final release, the post-release sync PR updates
``VERSION`` and these fields together; this test fails until they agree.
Release builds stamp the exact git tag over the dev fields.
"""

from __future__ import annotations

import hashlib
import json
import re
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
BASE = (ROOT / "VERSION").read_text(encoding="utf-8").strip()
DEV = f"{BASE}-dev"
PY_DEV = f"{BASE}.dev0"


def _text(path: str) -> str:
    return (ROOT / path).read_text(encoding="utf-8")


def test_version_file_is_a_final_release() -> None:
    assert re.fullmatch(r"\d+\.\d+\.\d+", BASE), BASE


def test_python_source_versions_are_dev_of_latest_final() -> None:
    for path in (
        "pyproject.toml",
        "packages/decepticon/pyproject.toml",
        "packages/decepticon-core/pyproject.toml",
        "packages/decepticon-sdk/pyproject.toml",
    ):
        data = tomllib.loads(_text(path))
        assert data["project"]["version"] == PY_DEV, path
    lock = _text("uv.lock")
    for name in ("decepticon", "decepticon-core", "decepticon-sdk", "decepticon-workspace"):
        assert re.search(rf'name = "{name}"\nversion = "{re.escape(PY_DEV)}"', lock), name


def test_rust_and_js_source_versions_are_dev_of_latest_final() -> None:
    for path in (
        "runtime/quantum-agent/Cargo.toml",
        "clients/desktop/src-tauri/Cargo.toml",
        "clients/tui/Cargo.toml",
    ):
        data = tomllib.loads(_text(path))
        assert data["package"]["version"] == DEV, path
    for path in (
        "clients/cli/package.json",
        "clients/desktop/package.json",
        "clients/desktop/src-tauri/tauri.conf.json",
    ):
        assert json.loads(_text(path))["version"] == DEV, path
    lock = json.loads(_text("package-lock.json"))
    assert lock["packages"]["clients/cli"]["version"] == DEV
    assert lock["packages"]["clients/desktop"]["version"] == DEV
    for path, name in (
        ("runtime/quantum-agent/Cargo.lock", "decepticon-quantum-runtime"),
        ("clients/desktop/src-tauri/Cargo.lock", "decepticon-oss-desktop"),
        ("clients/tui/Cargo.lock", "decepticon-tui"),
    ):
        assert re.search(rf'name = "{name}"\nversion = "{re.escape(DEV)}"', _text(path)), path


def test_runtime_fallbacks_and_docker_defaults_match_dev_base() -> None:
    assert f'DEV_VERSION = "{DEV}"' in _text("packages/decepticon/decepticon/telemetry/config.py")
    assert f'DEV_VERSION: &str = "{DEV}"' in _text("runtime/quantum-agent/src/telemetry/config.rs")
    assert f'"{DEV}"' in _text("clients/cli/src/utils/version.ts")
    for path in (
        "packages/decepticon/decepticon/__init__.py",
        "packages/decepticon-core/decepticon_core/__init__.py",
        "packages/decepticon-sdk/decepticon_sdk/__init__.py",
    ):
        assert f'__version__ = "{DEV}"' in _text(path), path
    assert f"ARG VERSION={PY_DEV}" in _text("containers/langgraph.Dockerfile")
    assert f"ARG VERSION={DEV}" in _text("containers/cli.Dockerfile")
    assert f"ARG VERSION={DEV}" in _text("containers/quantum-agent.Dockerfile")
    assert f"VERSION: ${{VERSION:-{DEV}}}" in _text("docker-compose.yml")
    for path in (
        "packages/decepticon/decepticon/telemetry/config.py",
        "runtime/quantum-agent/src/telemetry/config.rs",
        "clients/cli/src/utils/version.ts",
        "containers/langgraph.Dockerfile",
        "containers/cli.Dockerfile",
        "containers/quantum-agent.Dockerfile",
        "docker-compose.yml",
    ):
        assert "0.0.0-dev" not in _text(path), path


def test_gateway_schema_allows_dev_version() -> None:
    schema = json.loads(_text("telemetry-gateway/schema.json"))
    pattern = schema["properties"]["client"]["properties"]["decepticon_version"]["pattern"]
    assert re.fullmatch(pattern, DEV)
    assert re.fullmatch(pattern, BASE)


def test_quantum_work_graph_inventory_covers_version_files() -> None:
    """Cargo version bumps must refresh the build.rs inventory digests."""
    inventory = json.loads(
        (ROOT / "runtime/quantum-agent/assets/work_graph_inventory.json").read_text()
    )
    entries = {entry["path"]: entry["sha256"] for entry in inventory["groups"]["quantum_api"]}
    for name in ("Cargo.toml", "Cargo.lock"):
        digest = hashlib.sha256((ROOT / "runtime/quantum-agent" / name).read_bytes()).hexdigest()
        assert entries[name] == digest, f"refresh work graph inventory digest for {name}"
    manifest = json.loads(
        (ROOT / "runtime/quantum-agent/assets/work_graph_manifest.json").read_text()
    )
    canonical = json.dumps(manifest, sort_keys=True, separators=(",", ":"))
    pin = (ROOT / "runtime/quantum-agent/assets/work_graph_pin.sha256").read_text().strip()
    assert pin == hashlib.sha256(canonical.encode()).hexdigest(), "refresh work graph pin"
