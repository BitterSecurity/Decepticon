"""Default Compose starts the production Quantum Agent process."""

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
    """``docker compose config`` needs a .env to satisfy env_file refs."""
    env_file = REPO_ROOT / ".env"
    created = False
    if not env_file.exists():
        env_file.write_text("")
        created = True
    yield
    if created:
        env_file.unlink(missing_ok=True)


_REQUIRED_SECRET_FIXTURES = {
    "LITELLM_MASTER_KEY": "test-fixture-master-key",
    "LITELLM_SALT_KEY": "test-fixture-salt-key",
    "POSTGRES_PASSWORD": "test-fixture-postgres",
    "NEO4J_PASSWORD": "test-fixture-neo4j",
    "BHCE_POSTGRES_PASSWORD": "test-fixture-bhce-postgres",
    "BHCE_NEO4J_PASSWORD": "test-fixture-bhce-neo4j",
    "BHCE_DEFAULT_ADMIN_PASSWORD": "test-fixture-bhce-admin",
    "BHCE_JWT_SIGNING_KEY": "test-fixture-bhce-jwt",
}


def _rendered_default() -> dict:
    if shutil.which("docker") is None:
        pytest.skip("docker CLI not available")
    env = {**os.environ, **_REQUIRED_SECRET_FIXTURES}
    result = subprocess.run(
        ["docker", "compose", "-f", str(COMPOSE), "config"],
        cwd=REPO_ROOT,
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    if result.returncode != 0:
        pytest.fail(
            f"docker compose config failed (exit {result.returncode}):\n"
            f"--- stderr ---\n{result.stderr}\n"
            f"--- stdout ---\n{result.stdout}"
        )
    rendered = yaml.safe_load(result.stdout)
    assert isinstance(rendered, dict)
    return rendered


def test_default_command_starts_quantum_server_not_langgraph_dev():
    rendered = _rendered_default()
    langgraph = (rendered.get("services") or {}).get("langgraph") or {}
    command_text = yaml.safe_dump(langgraph.get("command"))
    image = str(langgraph.get("image") or "")
    dockerfile = ((langgraph.get("build") or {}).get("dockerfile")) or ""
    assert "decepticon-quantum-server" in command_text
    assert "langgraph dev" not in command_text
    assert "decepticon-langgraph" not in image
    assert dockerfile.endswith("containers/quantum-agent.Dockerfile")
    health = langgraph.get("healthcheck") or {}
    assert health.get("test") == ["CMD", "decepticon-quantum-server", "healthcheck"]
    assert "python" not in yaml.safe_dump(health.get("test")).lower()
    resumer = (rendered.get("services") or {}).get("time-window-resumer") or {}
    resumer_image = str(resumer.get("image") or "")
    resumer_command = yaml.safe_dump(
        {
            "entrypoint": resumer.get("entrypoint"),
            "command": resumer.get("command"),
        }
    )
    assert "decepticon-quantum-agent" in resumer_image
    assert "decepticon-langgraph" not in resumer_image
    assert "decepticon-time-window-resume" in resumer_command
    assert "python" not in resumer_command
    assert "decepticon.cli" not in resumer_command
    resumer_health = resumer.get("healthcheck") or {}
    assert not resumer_health.get("disable")
    resumer_probe = yaml.safe_dump(resumer_health.get("test"))
    assert "decepticon-time-window-resume" in resumer_probe
    assert "python" not in resumer_probe


def test_quantum_image_cmd_starts_the_production_server():
    dockerfile = (REPO_ROOT / "containers" / "quantum-agent.Dockerfile").read_text()
    assert 'ENTRYPOINT ["decepticon-quantum-server"]' in dockerfile
    assert 'CMD ["--host", "0.0.0.0", "--port", "2024"]' in dockerfile
    assert "langgraph dev" not in dockerfile


def test_dev_override_still_renders_with_the_quantum_default():
    if shutil.which("docker") is None:
        pytest.skip("docker CLI not available")
    env = {**os.environ, **_REQUIRED_SECRET_FIXTURES}
    result = subprocess.run(
        [
            "docker",
            "compose",
            "-f",
            str(COMPOSE),
            "-f",
            str(REPO_ROOT / "docker-compose.dev.yml"),
            "config",
        ],
        cwd=REPO_ROOT,
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    assert result.returncode == 0, result.stderr
    rendered = yaml.safe_load(result.stdout)
    command_text = yaml.safe_dump(
        ((rendered.get("services") or {}).get("langgraph") or {}).get("command")
    )
    assert "decepticon-quantum-server" in command_text
    assert "langgraph dev" not in command_text
