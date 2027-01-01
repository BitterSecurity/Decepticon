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


def test_runtime_services_mount_trusted_state() -> None:
    services = _rendered_compose()["services"]
    langgraph_targets = _volume_targets(services["langgraph"])
    assert any(target.startswith("/run/decepticon/trusted") for target in langgraph_targets)
    web_targets = _volume_targets(services["web"])
    assert any(target.startswith("/run/decepticon/trusted") for target in web_targets)
