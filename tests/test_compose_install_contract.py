"""An install has docker-compose.yml and config/litellm.yaml, not the repo tree."""

from __future__ import annotations

from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[1]
SERVICES = yaml.safe_load((ROOT / "docker-compose.yml").read_text(encoding="utf-8"))["services"]

# The installers and the launcher updater download these besides the compose file.
SHIPPED = {"./config/litellm.yaml"}
# Docker creates this directory empty on an install. The sidecars do the same work.
TOLERATED = {"./containers/postgres-init"}


@pytest.mark.parametrize(
    ("service", "key", "index", "source"),
    [
        ("litellm", "entrypoint", 3, "config/litellm_compose_start.py"),
        ("quantum-db-init", "command", 3, "containers/postgres-init/03-quantum-db.sh"),
        (
            "bhce-postgres-init",
            "command",
            3,
            "containers/postgres-init/reject-legacy-bhce-admin.sh",
        ),
        ("bhce-postgres-init", "command", 4, "containers/postgres-init/02-bloodhound-db.sh"),
    ],
)
def test_inline_script_matches_source(service: str, key: str, index: int, source: str) -> None:
    inline = SERVICES[service][key][index]
    # Compose treats "$" as interpolation, so every literal one is written "$$".
    assert "$" not in inline.replace("$$", "")
    assert inline.replace("$$", "$") == (ROOT / source).read_text(encoding="utf-8")


def test_compose_mounts_no_unshipped_repo_file() -> None:
    repo_mounts = {
        volume.split(":", 1)[0]
        for spec in SERVICES.values()
        for volume in spec.get("volumes", [])
        if isinstance(volume, str) and volume.startswith("./")
    }
    assert repo_mounts <= SHIPPED | TOLERATED


@pytest.mark.parametrize(
    "name",
    [
        "DECEPTICON_HITL__ENABLED",
        "DECEPTICON_BUDGET__ENGAGEMENT_USD",
        "DECEPTICON_BUDGET__PER_AGENT_USD",
        "BENCHMARK_MODE",
        "DECEPTICON_LLM__TIMEOUT",
    ],
)
def test_runtime_receives_operator_safety_settings(name: str) -> None:
    # The service has no env_file, so an unlisted .env setting is silently ignored.
    environment = SERVICES["langgraph"]["environment"]
    assert name in environment
    assert environment[name] is None
