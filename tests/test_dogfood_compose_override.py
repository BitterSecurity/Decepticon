"""Dogfood attach rebuilds Compose images from the checkout, not from .dogfood."""

from __future__ import annotations

import os
import shutil
import subprocess
from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[1]
COMPOSE = ROOT / "docker-compose.yml"

REQUIRED_SECRETS = {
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

COMPOSE_PROFILES = ("cli", "openshell", "reversing", "c2-sliver")


def _dogfood_recipe() -> str:
    text = (ROOT / "Makefile").read_text()
    return text.split("\ndogfood:", 1)[1].split("\nlauncher:", 1)[0]


def _compose_build_services() -> set[str]:
    rendered = yaml.safe_load(COMPOSE.read_text())
    services = rendered["services"]
    return {
        name
        for name, service in services.items()
        if isinstance(service, dict) and "build" in service
    }


def test_dogfood_recipe_writes_override_for_every_compose_build_service() -> None:
    dogfood = _dogfood_recipe()
    assert "$(DOGFOOD_HOME)/docker-compose.override.yml" in dogfood
    assert 'context: "$(CURDIR)"' in dogfood
    for name in _compose_build_services():
        assert name in dogfood, name


def _write_override(home: Path) -> None:
    lines = [
        "services:",
    ]
    for name in sorted(_compose_build_services()):
        lines.extend(
            [
                f"  {name}:",
                "    build:",
                f'      context: "{ROOT}"',
            ]
        )
    (home / "docker-compose.override.yml").write_text("\n".join(lines) + "\n")


def _link_dogfood_home(home: Path, *, with_override: bool) -> None:
    home.mkdir(parents=True)
    (home / "workspace").mkdir()
    (home / "docker-compose.yml").symlink_to(COMPOSE)
    (home / "config").symlink_to(ROOT / "config")
    (home / "containers").symlink_to(ROOT / "containers")
    (home / ".env.example").symlink_to(ROOT / ".env.example")
    if with_override:
        _write_override(home)


def _compose_config(home: Path) -> dict:
    if shutil.which("docker") is None:
        pytest.skip("docker CLI not available")
    env = {**os.environ, **REQUIRED_SECRETS, "DECEPTICON_VERSION": "dev"}
    command = ["docker", "compose", "-f", str(home / "docker-compose.yml")]
    override = home / "docker-compose.override.yml"
    if override.exists():
        command.extend(["-f", str(override)])
    command.extend(["--project-directory", str(home)])
    for profile in COMPOSE_PROFILES:
        command.extend(["--profile", profile])
    command.append("config")
    result = subprocess.run(
        command,
        cwd=home,
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    if result.returncode != 0:
        pytest.fail(
            f"docker compose config failed (exit {result.returncode}):\n"
            f"{result.stderr}\n{result.stdout}"
        )
    rendered = yaml.safe_load(result.stdout)
    assert isinstance(rendered, dict)
    return rendered


def test_unmodified_four_link_home_builds_from_dogfood_directory(tmp_path: Path) -> None:
    home = tmp_path / "dogfood-unmodified"
    _link_dogfood_home(home, with_override=False)
    rendered = _compose_config(home)
    context = rendered["services"]["langgraph"]["build"]["context"]
    assert Path(context).resolve() == home.resolve()


def test_dogfood_override_builds_from_the_checkout(tmp_path: Path) -> None:
    home = tmp_path / "dogfood-fixed"
    _link_dogfood_home(home, with_override=True)
    rendered = _compose_config(home)
    for name in _compose_build_services():
        context = rendered["services"][name]["build"]["context"]
        assert Path(context).resolve() == ROOT.resolve(), name
        dockerfile = rendered["services"][name]["build"]["dockerfile"]
        assert dockerfile.startswith("containers/"), name
