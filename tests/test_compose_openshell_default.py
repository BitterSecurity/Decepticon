"""OpenShell is the only way the shipped stack runs agent commands (#2201).

A plain ``docker compose up`` (no profile) must start the gateway and hand the
server what it needs to reach it, with no legacy sandbox container beside it.
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]

SECRETS = {
    "LITELLM_MASTER_KEY": "test-fixture-master-key",
    "LITELLM_SALT_KEY": "test-fixture-salt-key",
    "POSTGRES_PASSWORD": "test-fixture-postgres",
    "NEO4J_PASSWORD": "test-fixture-neo4j",
    "BHCE_POSTGRES_PASSWORD": "test-fixture-bhce-postgres",
    "BHCE_NEO4J_PASSWORD": "test-fixture-bhce-neo4j",
    "BHCE_DEFAULT_ADMIN_PASSWORD": "test-fixture-bhce-admin",
    "BHCE_JWT_SIGNING_KEY": "test-fixture-bhce-jwt",
    "QUANTUM_ASSISTANT_JOURNAL_KEY_HEX": "11" * 32,
    "QUANTUM_CRON_AUTH_KEY_HEX": "33" * 32,
    "DECEPTICON_QUANTUM_UID": "1000",
    "DECEPTICON_QUANTUM_GID": "1000",
}


@pytest.mark.parametrize("overlay", [(), ("docker-compose.quantum.yml",)])
def test_default_stack_runs_commands_through_openshell(
    tmp_path: Path, overlay: tuple[str, ...]
) -> None:
    if shutil.which("docker") is None:
        pytest.skip("docker CLI not available")
    empty_env = tmp_path / "empty.env"
    empty_env.write_text("")
    # Only the fixtures reach interpolation, so an operator's own settings
    # cannot stand in for the compose defaults under test.
    env = {name: os.environ[name] for name in ("PATH", "HOME") if name in os.environ}
    env.update(SECRETS)
    files = ["-f", "docker-compose.yml"]
    for name in overlay:
        files += ["-f", name]
    rendered = subprocess.run(
        ["docker", "compose", "--env-file", str(empty_env), *files, "config", "--format", "json"],
        cwd=ROOT,
        env=env,
        capture_output=True,
        text=True,
        check=True,
    )
    services = json.loads(rendered.stdout)["services"]

    assert {
        "openshell-gateway-init",
        "openshell-gateway",
        "openshell-client-bundle",
        "openshell-sandbox-image",
    } <= services.keys()
    assert "sandbox" not in services

    server = services["langgraph"]
    assert server["environment"]["DECEPTICON_OPENSHELL_ENDPOINT"] == "openshell-gateway:8080"
    tls_dir = server["environment"]["DECEPTICON_OPENSHELL_TLS_DIR"]
    assert tls_dir in {volume["target"] for volume in server["volumes"]}
    assert "SANDBOX_URL" not in server["environment"]
    assert {"openshell-gateway", "openshell-client-bundle"} <= server["depends_on"].keys()

    # Docker creates a missing workspace as root; the root job that runs first
    # must hand that same directory to the server's user.
    prepare = services["openshell-sandbox-image"]
    assert "openshell-sandbox-image" in server["depends_on"]
    workspace = {
        volume["source"] for volume in server["volumes"] if volume["target"] == "/workspace"
    }
    assert workspace == {
        volume["source"] for volume in prepare["volumes"] if volume["target"] == "/workspace"
    }
    assert prepare["environment"]["WORKSPACE_OWNER"] == server["user"]

    # The image the server asks the gateway for is one this stack provides.
    assert (
        server["environment"]["DECEPTICON_OPENSHELL_IMAGE"]
        == services["openshell-sandbox-image"]["image"]
    )
