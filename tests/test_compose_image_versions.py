from __future__ import annotations

import os
import subprocess
from pathlib import Path

import pytest

COMPOSE = Path(__file__).resolve().parents[1] / "docker-compose.yml"


@pytest.mark.parametrize(
    "version,expected", [("", "latest"), ("stable", "stable"), ("1.4.1", "1.4.1")]
)
def test_compose_image_versions(tmp_path: Path, version: str, expected: str) -> None:
    # Given no version marker, or an explicit channel/version pin.
    (tmp_path / ".env").write_text("", encoding="utf-8")
    env = os.environ | {
        "DECEPTICON_VERSION": version,
        # Fixture values for the required (${VAR:?…}) secret interpolations.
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

    # When Compose resolves the actual image references for every profile.
    completed = subprocess.run(
        [
            "docker",
            "compose",
            "--project-directory",
            str(tmp_path),
            "--env-file",
            str(tmp_path / ".env"),
            "-f",
            str(COMPOSE),
            "--profile",
            "*",
            "config",
            "--images",
        ],
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )

    # Then every Decepticon image uses the selected tag.
    assert completed.returncode == 0, completed.stderr
    images = [
        image
        for image in completed.stdout.splitlines()
        if image.startswith("ghcr.io/bittersecurity/decepticon-")
    ]
    # The Quantum server and resumer share one image, as do the OpenShell
    # gateway and its init job.
    assert len(images) == 10
    assert len(set(images)) == 8
    assert not any("decepticon-public-web:" in image for image in images)
    assert all(image.endswith(f":{expected}") for image in images), images


def test_compose_langgraph_telemetry_wiring(tmp_path: Path) -> None:
    # Given launcher-style .env telemetry settings and an installed version pin.
    (tmp_path / ".env").write_text(
        "DECEPTICON_TELEMETRY=basic\n"
        "DECEPTICON_TELEMETRY_ENDPOINT=https://gw.example/v1/telemetry\n",
        encoding="utf-8",
    )
    env = os.environ | {
        "DECEPTICON_VERSION": "2.2.2",
        "DECEPTICON_HOME": str(tmp_path),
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

    # When Compose resolves the langgraph (quantum) service.
    completed = subprocess.run(
        [
            "docker",
            "compose",
            "--project-directory",
            str(tmp_path),
            "--env-file",
            str(tmp_path / ".env"),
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

    # Then telemetry env reaches quantum and install_id state is host-mounted.
    assert completed.returncode == 0, completed.stderr
    import json

    langgraph = json.loads(completed.stdout)["services"]["langgraph"]
    environment = langgraph["environment"]
    assert environment["DECEPTICON_VERSION"] == "2.2.2"
    assert environment["DECEPTICON_TELEMETRY"] == "basic"
    assert environment["DECEPTICON_TELEMETRY_ENDPOINT"].endswith("/v1/telemetry")
    assert environment["DECEPTICON_HOME"] == "/decepticon-home"
    targets = {volume["target"] for volume in langgraph["volumes"]}
    assert "/decepticon-home/telemetry" in targets
