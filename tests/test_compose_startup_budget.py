"""Render real Compose interpolation to catch premature startup health failure."""

import json
import os
import re
import shutil
import subprocess
from pathlib import Path

import pytest

COMPOSE = Path(__file__).resolve().parents[1] / "docker-compose.yml"


def _rendered_services(tmp_path: Path, env: dict[str, str]) -> dict:
    if shutil.which("docker") is None:
        pytest.skip("Docker CLI is unavailable")
    # Fixture values for the required (${VAR:?…}) secret interpolations.
    # Preserves the caller-provided env (incl. the startup-budget override).
    env = {
        **env,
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
    dotenv = tmp_path / ".env"
    dotenv.write_text("")
    result = subprocess.run(
        [
            "docker",
            "compose",
            "--project-directory",
            str(tmp_path),
            "--env-file",
            str(dotenv),
            "-f",
            str(COMPOSE),
            "config",
            "--format",
            "json",
        ],
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    assert result.returncode == 0, result.stderr
    return json.loads(result.stdout)["services"]


@pytest.mark.parametrize("budget", [None, "", "600", "1200"])
def test_health_startup_grace_respects_operator_budget(tmp_path: Path, budget: str | None) -> None:
    env = os.environ.copy()
    env.pop("DECEPTICON_STARTUP_TIMEOUT_SECONDS", None)
    if budget is not None:
        env["DECEPTICON_STARTUP_TIMEOUT_SECONDS"] = budget
    services = _rendered_services(tmp_path, env)
    for name in ("litellm", "langgraph"):
        health = services[name]["healthcheck"]
        duration = health["start_period"]
        actual = sum(
            int(value) * {"h": 3600, "m": 60, "s": 1}[unit]
            for value, unit in re.findall(r"(\d+)([hms])", duration)
        )
        assert actual == int(budget or "600"), (name, duration)
        assert health["retries"] == 12
        assert health["test"][0] == "CMD"


def test_time_window_resumer_health_probes_the_langgraph_service(tmp_path: Path) -> None:
    health = _rendered_services(tmp_path, os.environ.copy())["time-window-resumer"]["healthcheck"]
    probe = " ".join(health["test"])
    assert not health.get("disable")
    assert "decepticon-time-window-resume" in probe
    assert "python" not in probe
    assert "curl" not in probe
    assert "localhost" not in probe


def test_langgraph_memory_limits_default_and_override(tmp_path: Path) -> None:
    env = os.environ.copy()
    env.pop("DECEPTICON_LANGGRAPH_MEM_LIMIT", None)
    env.pop("DECEPTICON_LANGGRAPH_MEMSWAP_LIMIT", None)
    default_lg = _rendered_services(tmp_path, env)["langgraph"]
    assert int(default_lg["mem_limit"]) == 4 * 1024**3
    assert int(default_lg["memswap_limit"]) == 8 * 1024**3

    env["DECEPTICON_LANGGRAPH_MEM_LIMIT"] = "6g"
    env["DECEPTICON_LANGGRAPH_MEMSWAP_LIMIT"] = "12g"
    custom_lg = _rendered_services(tmp_path, env)["langgraph"]
    assert int(custom_lg["mem_limit"]) == 6 * 1024**3
    assert int(custom_lg["memswap_limit"]) == 12 * 1024**3
