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
    "QUANTUM_ASSISTANT_JOURNAL_KEY_HEX": "11" * 32,
    "QUANTUM_CRON_AUTH_KEY_HEX": "33" * 32,
    "NEO4J_PASSWORD": "test-fixture-neo4j",
    "BHCE_POSTGRES_PASSWORD": "test-fixture-bhce-postgres",
    "BHCE_NEO4J_PASSWORD": "test-fixture-bhce-neo4j",
    "BHCE_DEFAULT_ADMIN_PASSWORD": "test-fixture-bhce-admin",
    "BHCE_JWT_SIGNING_KEY": "test-fixture-bhce-jwt",
}


def _rendered_compose(*compose_files: Path) -> dict:
    if shutil.which("docker") is None:
        pytest.skip("docker CLI not available")
    env = {**os.environ, **_REQUIRED_SECRET_FIXTURES}
    command = ["docker", "compose"]
    for compose_file in compose_files:
        command.extend(["-f", str(compose_file)])
    command.append("config")
    result = subprocess.run(
        command,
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


def _rendered_default() -> dict:
    return _rendered_compose(COMPOSE)


def _langgraph_environment(langgraph: dict) -> dict | list:
    environment = langgraph.get("environment") or {}
    assert isinstance(environment, (dict, list))
    return environment


def _assert_quantum_langgraph(rendered: dict) -> dict:
    services = rendered.get("services") or {}
    langgraph = services.get("langgraph") or {}
    command_text = yaml.safe_dump(langgraph.get("command"))
    image = str(langgraph.get("image") or "")
    dockerfile = ((langgraph.get("build") or {}).get("dockerfile")) or ""
    environment = _langgraph_environment(langgraph)
    environment_text = yaml.safe_dump(environment)
    assert "decepticon-quantum-server" in command_text
    assert "langgraph dev" not in command_text
    assert "decepticon-quantum-agent" in image
    assert "decepticon-langgraph" not in image
    assert dockerfile.endswith("containers/quantum-agent.Dockerfile")
    assert "DECEPTICON_LANGGRAPH_RELOAD" not in environment_text
    assert "postgres" in services
    assert "quantum-postgres" not in services
    return langgraph


def _watch_rules(langgraph: dict) -> list[dict]:
    develop = langgraph.get("develop") or {}
    watch = develop.get("watch") or []
    assert isinstance(watch, list)
    return watch


def _rule_path(rule: dict) -> str:
    return str(rule.get("path") or "").replace("\\", "/")


def _rule_target(rule: dict) -> str:
    return str(rule.get("target") or "").replace("\\", "/")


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
    rendered = _rendered_compose(COMPOSE, REPO_ROOT / "config/compose/dev.yml")
    _assert_quantum_langgraph(rendered)


def test_dev_and_watch_overlays_rebuild_quantum_not_python_langgraph():
    rendered = _rendered_compose(
        COMPOSE,
        REPO_ROOT / "config/compose/dev.yml",
        REPO_ROOT / "config/compose/watch.yml",
    )
    langgraph = _assert_quantum_langgraph(rendered)
    rules = _watch_rules(langgraph)
    assert rules, "make cli-dev watches service langgraph and needs watch rules"

    quantum_rebuilds = {
        "runtime/quantum-agent",
        "packages/decepticon/decepticon/skills",
        "containers/quantum-agent.Dockerfile",
    }
    found_rebuilds: set[str] = set()
    python_sync_roots = (
        "packages/decepticon/decepticon",
        "packages/decepticon-core/decepticon_core",
        "langgraph.json",
    )
    python_rebuilds = (
        "containers/langgraph.Dockerfile",
        "pyproject.toml",
        "packages/decepticon/pyproject.toml",
        "packages/decepticon-core/pyproject.toml",
    )
    python_targets = (
        "/app/packages/decepticon/decepticon",
        "/app/packages/decepticon-core/decepticon_core",
        "/app/langgraph.json",
    )

    for rule in rules:
        path = _rule_path(rule)
        target = _rule_target(rule)
        action = str(rule.get("action") or "")
        for suffix in quantum_rebuilds:
            if path.endswith(suffix):
                assert action == "rebuild"
                found_rebuilds.add(suffix)
        if action == "sync":
            assert not any(path.endswith(root) for root in python_sync_roots)
            assert not any(target.endswith(python_target) for python_target in python_targets)
        assert not any(path.endswith(rebuild) for rebuild in python_rebuilds)
        assert "langgraph.Dockerfile" not in path
        assert "/app/packages/" not in target
        assert not target.endswith("/app/langgraph.json")

    assert found_rebuilds == quantum_rebuilds
