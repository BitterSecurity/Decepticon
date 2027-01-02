"""Dev-version source synchronization.

Root ``VERSION`` records the latest published final release. Every
unstamped/dev source field must derive from it (``<base>.dev0`` for Python,
``<base>-dev`` elsewhere) so dev builds never report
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


def test_tui_versions_are_dev_of_latest_final() -> None:
    assert json.loads(_text("clients/tui/package.json"))["version"] == DEV
    lock = json.loads(_text("package-lock.json"))
    assert lock["packages"]["clients/tui"]["version"] == DEV


def test_rust_source_versions_are_dev_of_latest_final() -> None:
    manifest = tomllib.loads(_text("crates/agent/Cargo.toml"))
    assert manifest["package"]["version"] == DEV
    assert re.search(
        rf'name = "decepticon-quantum-runtime"\nversion = "{re.escape(DEV)}"',
        _text("crates/agent/Cargo.lock"),
    )


def test_tui_reads_dev_base_without_a_pinned_fallback() -> None:
    # The TUI reads VERSION directly. Its runtime precedence is tested in version.test.ts.
    tui = _text("clients/tui/src/utils/version.ts")
    assert '"VERSION"' in tui
    assert not re.search(r"\b\d+\.\d+\.\d+-dev\b", tui)


def test_unstamped_go_launcher_uses_dev_base_and_releases_stamp_it() -> None:
    source = _text("clients/launcher/cmd/root.go")
    assert 'var version = "dev"' in source
    assert re.search(rf'^const devVersion = "{re.escape(DEV)}"$', source, re.M)
    assert (
        "-X github.com/BitterSecurity/Decepticon/clients/launcher/cmd.version={{.Version}}"
        in _text("clients/launcher/.goreleaser.yml")
    )


def test_python_fallbacks_match_dev_base() -> None:
    assert f'DEV_VERSION = "{DEV}"' in _text("packages/decepticon/decepticon/telemetry/config.py")
    for path in (
        "packages/decepticon/decepticon/__init__.py",
        "packages/decepticon-core/decepticon_core/__init__.py",
        "packages/decepticon-sdk/decepticon_sdk/__init__.py",
    ):
        assert f'_DEV_VERSION = "{DEV}"' in _text(path), path
        assert "__version__ = _DEV_VERSION" in _text(path), path


def test_runtime_fallbacks_and_docker_defaults_match_dev_base() -> None:
    assert f'DEV_VERSION: &str = "{DEV}"' in _text("crates/agent/src/telemetry/config.rs")
    assert f"ARG VERSION={DEV}" in _text("containers/cli.Dockerfile")
    assert f"ARG VERSION={DEV}" in _text("containers/quantum-agent.Dockerfile")
    assert f"VERSION: ${{VERSION:-{DEV}}}" in _text("docker-compose.yml")
    for path in (
        "packages/decepticon/decepticon/telemetry/config.py",
        "crates/agent/src/telemetry/config.rs",
        "clients/tui/src/utils/version.ts",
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
    inventory = json.loads((ROOT / "crates/agent/assets/work_graph_inventory.json").read_text())
    entries = {entry["path"]: entry["sha256"] for entry in inventory["groups"]["quantum_api"]}
    for name in ("Cargo.toml", "Cargo.lock"):
        digest = hashlib.sha256((ROOT / "crates/agent" / name).read_bytes()).hexdigest()
        assert entries[name] == digest, f"refresh work graph inventory digest for {name}"
    manifest = json.loads((ROOT / "crates/agent/assets/work_graph_manifest.json").read_text())
    canonical = json.dumps(manifest, sort_keys=True, separators=(",", ":"))
    pin = (ROOT / "crates/agent/assets/work_graph_pin.sha256").read_text().strip()
    assert pin == hashlib.sha256(canonical.encode()).hexdigest(), "refresh work graph pin"
