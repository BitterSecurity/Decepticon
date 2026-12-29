from __future__ import annotations

import os
import shutil
import stat
import subprocess
from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[1]
BASE = ROOT / "docker-compose.yml"
QUANTUM = ROOT / "docker-compose.quantum.yml"
INIT_SCRIPT = ROOT / "containers" / "postgres-init" / "03-quantum-db.sh"

REQUIRED_SECRETS = (
    "LITELLM_MASTER_KEY",
    "LITELLM_SALT_KEY",
    "POSTGRES_PASSWORD",
    "QUANTUM_ASSISTANT_JOURNAL_KEY_HEX",
    "QUANTUM_CRON_AUTH_KEY_HEX",
    "NEO4J_PASSWORD",
    "BHCE_POSTGRES_PASSWORD",
    "BHCE_NEO4J_PASSWORD",
    "BHCE_DEFAULT_ADMIN_PASSWORD",
    "BHCE_JWT_SIGNING_KEY",
)


@pytest.fixture(autouse=True)
def _ensure_dotenv():
    env_file = ROOT / ".env"
    created = False
    if not env_file.exists():
        env_file.write_text("")
        created = True
    yield
    if created:
        env_file.unlink(missing_ok=True)


def test_quantum_overlay_text_uses_shared_postgres() -> None:
    overlay = QUANTUM.read_text(encoding="utf-8")
    base = BASE.read_text(encoding="utf-8")
    script = INIT_SCRIPT.read_text(encoding="utf-8")

    assert "quantum-postgres:" not in overlay
    assert "quantum_postgres_data" not in overlay
    assert "quantum-db-init:" in overlay
    assert "@postgres:5432/decepticon_quantum" in overlay
    assert "${POSTGRES_PASSWORD:?" in overlay
    assert "POSTGRES_DB: litellm" in overlay
    assert "PGHOST: postgres" in overlay
    assert "03-quantum-db.sh" in overlay
    assert "CREATE DATABASE" in script
    assert "DROP" not in script
    assert "decepticon_quantum" in script
    assert "DATABASE_URL=postgresql://decepticon:" in base
    assert "@postgres:5432/litellm" in base
    assert "quantum-db-init:" in base
    assert "@postgres:5432/decepticon_quantum" in base
    assert "quantum-postgres:" not in base


def test_postgres_init_scripts_are_directly_executable() -> None:
    scripts = sorted((ROOT / "containers" / "postgres-init").glob("*.sh"))
    assert scripts, "the Postgres first-boot mount must contain its init scripts"
    for script in scripts:
        assert script.is_file()
        if os.name != "nt":
            assert stat.S_IMODE(script.stat().st_mode) & 0o111 == 0o111, (
                f"{script} needs executable bits for all users: the Postgres entrypoint "
                "may execute Docker Desktop bind mounts directly"
            )
        assert script.read_bytes().startswith(b"#!/usr/bin/env bash\n")
        if (ROOT / ".git").exists() and shutil.which("git"):
            entry = subprocess.run(
                ["git", "ls-files", "--stage", "--", str(script.relative_to(ROOT))],
                cwd=ROOT,
                capture_output=True,
                text=True,
                check=True,
            ).stdout
            assert entry.split()[0] == "100755", f"Git must ship {script} as executable"


def _compose_env() -> dict[str, str]:
    env = {
        **os.environ,
        "DECEPTICON_QUANTUM_UID": "1000",
        "DECEPTICON_QUANTUM_GID": "1000",
        "DECEPTICON_QUANTUM_MODEL": "compose-contract",
    }
    for key in REQUIRED_SECRETS:
        env.setdefault(key, "render-only-test-value")
    return env


def _env_value(environment: object, key: str) -> str:
    if isinstance(environment, dict):
        value = environment[key]
        assert isinstance(value, str)
        return value
    if isinstance(environment, list):
        prefix = f"{key}="
        for item in environment:
            if isinstance(item, str) and item.startswith(prefix):
                return item[len(prefix) :]
    raise AssertionError(f"{key} missing from environment")


def _render(files: list[Path]) -> dict:
    if shutil.which("docker") is None:
        pytest.skip("docker CLI not available")
    command = ["docker", "compose"]
    for path in files:
        command.extend(["-f", str(path)])
    command.append("config")
    result = subprocess.run(
        command,
        cwd=ROOT,
        env=_compose_env(),
        capture_output=True,
        text=True,
        check=False,
    )
    assert result.returncode == 0, result.stderr
    rendered = yaml.safe_load(result.stdout)
    assert isinstance(rendered, dict)
    return rendered


def test_rendered_quantum_overlay_uses_shared_postgres() -> None:
    rendered = _render([BASE, QUANTUM])
    services = rendered["services"]
    assert "quantum-postgres" not in services
    assert "quantum-db-init" in services
    assert "postgres" in services
    database_uri = _env_value(services["langgraph"]["environment"], "DATABASE_URI")
    assert "@postgres:5432/decepticon_quantum" in database_uri
    assert "quantum-postgres" not in database_uri
    litellm_url = _env_value(services["litellm"]["environment"], "DATABASE_URL")
    assert "@postgres:5432/litellm" in litellm_url
    depends_on = services["langgraph"]["depends_on"]
    for name in ("litellm", "postgres", "quantum-db-init", "neo4j"):
        assert depends_on[name]["condition"] == "service_healthy"
    volumes = rendered.get("volumes") or {}
    assert "quantum_postgres_data" not in volumes


def test_rendered_default_stack_keeps_one_postgres() -> None:
    rendered = _render([BASE])
    services = rendered["services"]
    postgres_servers = []
    for name, spec in services.items():
        image = str(spec.get("image", ""))
        command = spec.get("command") or []
        command_text = " ".join(command) if isinstance(command, list) else str(command)
        if image.startswith("postgres:") and command_text.split(" ", 1)[0] == "postgres":
            postgres_servers.append(name)
    assert postgres_servers == ["postgres"]
    assert "quantum-postgres" not in services
    assert "quantum-db-init" in services
    litellm_url = _env_value(services["litellm"]["environment"], "DATABASE_URL")
    assert "@postgres:5432/litellm" in litellm_url
    database_uri = _env_value(services["langgraph"]["environment"], "DATABASE_URI")
    assert "@postgres:5432/decepticon_quantum" in database_uri
