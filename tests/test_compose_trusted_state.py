"""Sandbox must not see host-owned trusted RoE or HITL approvals."""

from __future__ import annotations

import os
import shutil
import subprocess
from pathlib import Path

import pytest
import yaml

REPO_ROOT = Path(__file__).resolve().parents[1]
COMPOSE = REPO_ROOT / "docker-compose.yml"


@pytest.fixture(autouse=True)
def _ensure_dotenv():
    env_file = REPO_ROOT / ".env"
    created = False
    if not env_file.exists():
        env_file.write_text("")
        created = True
    yield
    if created:
        env_file.unlink(missing_ok=True)


def _rendered_compose() -> dict:
    if shutil.which("docker") is None:
        pytest.skip("docker CLI not available")
    env = {**os.environ, "COMPOSE_PROFILES": "c2-sliver,reversing,cli,web"}
    result = subprocess.run(
        ["docker", "compose", "-f", str(COMPOSE), "config"],
        env=env,
        cwd=REPO_ROOT,
        capture_output=True,
        text=True,
        check=False,
    )
    if result.returncode != 0:
        pytest.fail(f"docker compose config failed:\n{result.stderr}")
    rendered = yaml.safe_load(result.stdout)
    if not isinstance(rendered, dict) or "services" not in rendered:
        pytest.fail("rendered compose has no services")
    return rendered


def _volume_targets(service: dict) -> list[str]:
    targets: list[str] = []
    for volume in service.get("volumes") or []:
        if isinstance(volume, str):
            parts = volume.split(":")
            if len(parts) >= 2:
                targets.append(parts[1])
        elif isinstance(volume, dict):
            target = volume.get("target")
            if isinstance(target, str):
                targets.append(target)
    return targets


def test_sandbox_does_not_mount_trusted_state() -> None:
    sandbox = _rendered_compose()["services"]["sandbox"]
    targets = _volume_targets(sandbox)
    assert not any("trusted" in target for target in targets)
    env = sandbox.get("environment") or {}
    if isinstance(env, list):
        joined = "\n".join(str(item) for item in env)
        assert "DECEPTICON_TRUSTED_STATE" not in joined
    else:
        assert "DECEPTICON_TRUSTED_STATE_ROOT" not in env
        assert "DECEPTICON_TRUSTED_STATE_DIR" not in env


def _volume_entries(service: dict) -> list[tuple[str, str, bool]]:
    entries: list[tuple[str, str, bool]] = []
    for volume in service.get("volumes") or []:
        if isinstance(volume, str):
            parts = volume.split(":")
            if len(parts) >= 2:
                read_only = len(parts) >= 3 and "ro" in parts[2].split(",")
                entries.append((parts[0], parts[1], read_only))
        elif isinstance(volume, dict):
            source = volume.get("source")
            target = volume.get("target")
            if isinstance(source, str) and isinstance(target, str):
                entries.append((source, target, bool(volume.get("read_only"))))
    return entries


def test_runtime_services_mount_trusted_state() -> None:
    services = _rendered_compose()["services"]
    langgraph_targets = _volume_targets(services["langgraph"])
    assert any(target.startswith("/run/decepticon/trusted") for target in langgraph_targets)
    web_targets = _volume_targets(services["web"])
    assert any(target.startswith("/run/decepticon/trusted") for target in web_targets)


def test_web_mounts_only_bound_approvals_not_trusted_root() -> None:
    web = _rendered_compose()["services"]["web"]
    trusted_mounts = [
        (source, target, read_only)
        for source, target, read_only in _volume_entries(web)
        if "trusted" in source or "trusted" in target
    ]
    assert trusted_mounts, "web must bind the disposable approvals directory"
    for source, target, _read_only in trusted_mounts:
        assert target != "/run/decepticon/trusted"
        assert source.rstrip("/").endswith("/approvals")
        assert target.rstrip("/").endswith("/approvals")


def test_uid_1001_reaches_approvals_only_through_nested_bind(tmp_path: Path) -> None:
    if shutil.which("docker") is None:
        pytest.skip("docker CLI not available")
    trusted = tmp_path / "trusted"
    engagement = trusted / "demo"
    approvals = engagement / "approvals"
    trusted.mkdir(mode=0o700)
    engagement.mkdir(mode=0o700)
    (engagement / "roe.json").write_text("{}\n")
    (engagement / "roe.json").chmod(0o600)
    approvals.mkdir(mode=0o777)
    approvals.chmod(0o777)

    whole_tree = subprocess.run(
        [
            "docker",
            "run",
            "--rm",
            "--user",
            "1001:1001",
            "--network",
            "none",
            "--cap-drop",
            "ALL",
            "--security-opt",
            "no-new-privileges",
            "-v",
            f"{trusted}:/run/decepticon/trusted",
            "alpine:3.20",
            "sh",
            "-c",
            "echo probe > /run/decepticon/trusted/demo/approvals/decisions.jsonl",
        ],
        capture_output=True,
        text=True,
        check=False,
    )
    assert whole_tree.returncode != 0
    assert not (approvals / "decisions.jsonl").exists()

    nested = subprocess.run(
        [
            "docker",
            "run",
            "--rm",
            "--user",
            "1001:1001",
            "--network",
            "none",
            "--cap-drop",
            "ALL",
            "--security-opt",
            "no-new-privileges",
            "-v",
            f"{approvals}:/run/decepticon/trusted/demo/approvals",
            "alpine:3.20",
            "sh",
            "-c",
            "echo probe > /run/decepticon/trusted/demo/approvals/decisions.jsonl",
        ],
        capture_output=True,
        text=True,
        check=False,
    )
    assert nested.returncode == 0, nested.stderr
    assert (approvals / "decisions.jsonl").read_text() == "probe\n"
