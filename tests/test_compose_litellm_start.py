"""Render the LiteLLM Compose start contract for the published image."""

from __future__ import annotations

import json
import os
import shutil
import subprocess
from pathlib import Path

import pytest

COMPOSE = Path(__file__).resolve().parents[1] / "docker-compose.yml"


def _rendered_litellm(tmp_path: Path, extra_env: dict[str, str] | None = None) -> dict:
    if shutil.which("docker") is None:
        pytest.skip("Docker CLI is unavailable")
    env = {
        **os.environ,
        "LITELLM_MASTER_KEY": "test-fixture-master-key",
        "LITELLM_SALT_KEY": "test-fixture-salt-key",
        "POSTGRES_PASSWORD": "test-fixture-postgres",
        "NEO4J_PASSWORD": "test-fixture-neo4j",
        "BHCE_POSTGRES_PASSWORD": "test-fixture-bhce-postgres",
        "BHCE_NEO4J_PASSWORD": "test-fixture-bhce-neo4j",
        "BHCE_DEFAULT_ADMIN_PASSWORD": "test-fixture-bhce-admin",
        "BHCE_JWT_SIGNING_KEY": "test-fixture-bhce-jwt",
    }
    if extra_env:
        env.update(extra_env)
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
    return json.loads(result.stdout)["services"]["litellm"]


def test_litellm_compose_starts_root_and_passes_runtime_user(tmp_path: Path) -> None:
    service = _rendered_litellm(tmp_path)
    assert service["user"] in {"0:0", "0"}
    environment = service["environment"]
    assert environment["HOME"] == "/tmp/decepticon-home"
    assert environment["DECEPTICON_LITELLM_USER"] == "10001:10001"
    assert service["entrypoint"] == ["python", "/app/litellm_compose_start.py"]
    sources = [mount["source"] for mount in service["volumes"]]
    assert any(source.endswith("config/litellm_compose_start.py") for source in sources)
    wrapper = next(
        mount
        for mount in service["volumes"]
        if mount["source"].endswith("litellm_compose_start.py")
    )
    assert wrapper["read_only"] is True


def test_litellm_compose_keeps_selected_runtime_user(tmp_path: Path) -> None:
    service = _rendered_litellm(tmp_path, {"DECEPTICON_LITELLM_USER": "1000:1000"})
    assert service["user"] in {"0:0", "0"}
    assert service["environment"]["DECEPTICON_LITELLM_USER"] == "1000:1000"
