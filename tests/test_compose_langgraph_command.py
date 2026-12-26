"""Exercise the rendered LangGraph startup command with stubbed external tools."""

from __future__ import annotations

import os
import shutil
import subprocess
import sys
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


# Fixture values for the required (${VAR:?…}) secret interpolations.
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


def _rendered_langgraph_command() -> list[str] | str:
    """Render the command that Compose will pass to the LangGraph container."""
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
    cmd = (rendered.get("services") or {}).get("langgraph", {}).get("command")
    if cmd is None:
        pytest.fail("langgraph service has no `command` after compose render")
    return cmd


def test_default_command_includes_allow_blocking(tmp_path: Path):
    result, marker = _run_langgraph_shell(tmp_path, blue_enabled=False)
    assert result.returncode == 0, result.stderr
    argv = marker.read_text()
    assert "--allow-blocking" in argv
    # Shipped server must not hot-reload: a .py file written under /app
    # while a stream is open makes watchfiles restart the server mid-run.
    # Agent writes outside /app, such as the engagement workspace, do not
    # trigger this (#1809).
    assert "--no-reload" in argv


def test_strict_async_removes_allow_blocking(tmp_path: Path):
    result, marker = _run_langgraph_shell(tmp_path, blue_enabled=False, strict_async=True)
    assert result.returncode == 0, result.stderr
    argv = marker.read_text()
    assert "--allow-blocking" not in argv
    assert "--no-reload" in argv


def test_image_cmd_disables_reload():
    cmd_lines = [
        line
        for line in (REPO_ROOT / "containers" / "langgraph.Dockerfile").read_text().splitlines()
        if line.startswith("CMD")
    ]
    assert cmd_lines and "--no-reload" in cmd_lines[0]


def test_reload_env_restores_hot_reload(tmp_path: Path):
    result, marker = _run_langgraph_shell(tmp_path, blue_enabled=False, reload=True)
    assert result.returncode == 0, result.stderr
    assert "--no-reload" not in marker.read_text()


def test_dev_override_enables_reload():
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
    environment = (rendered.get("services") or {}).get("langgraph", {}).get("environment")
    if isinstance(environment, dict):
        assert environment.get("DECEPTICON_LANGGRAPH_RELOAD") == "1"
    else:
        assert "DECEPTICON_LANGGRAPH_RELOAD=1" in (environment or [])


def _run_langgraph_shell(
    tmp_path: Path,
    *,
    blue_enabled: bool,
    install_exit: int = 0,
    registry_exit: int = 0,
    config_exit: int = 0,
    registry_json: str = '{"autobot":"x:y"}',
    autobot_model: str = "ollama/qwen2.5:0.5b",
    gateway_model: str = "",
    strict_async: bool = False,
    reload: bool = False,
) -> tuple[subprocess.CompletedProcess[str], Path]:
    command = _rendered_langgraph_command()
    assert isinstance(command, list) and command[:2] == ["sh", "-c"]
    # Compose config preserves escaped dollars; the container receives one dollar.
    command[2] = command[2].replace("$$", "$")
    stubs = tmp_path / "bin"
    stubs.mkdir()
    for name, body in {
        "uv": '#!/bin/sh\nexit "$INSTALL_EXIT"\n',
        "python": (
            "#!/bin/sh\n"
            'if [ "$1" = "-m" ] && [ "$2" = "decepticon.graph_registry" ]; then\n'
            '  if [ "$REGISTRY_EXIT" != "0" ]; then exit "$REGISTRY_EXIT"; fi\n'
            '  printf "%s" "$REGISTRY_JSON"\n'
            'elif [ "$1" = "/app/scripts/render_langgraph_runtime_config.py" ]; then\n'
            "  cat >/dev/null\n"
            '  exit "$CONFIG_EXIT"\n'
            "else\n"
            '  exec "$REAL_PYTHON" "$@"\n'
            "fi\n"
        ),
        "langgraph": '#!/bin/sh\nprintf "%s" "$*" > "$START_MARKER"\n',
    }.items():
        path = stubs / name
        path.write_text(body)
        path.chmod(0o755)
    marker = tmp_path / "started"
    env = {
        **os.environ,
        "PATH": f"{stubs}:{os.environ['PATH']}",
        "DECEPTICON_ENABLE_BLUE": "1" if blue_enabled else "0",
        "AUTOBOT_MODEL": autobot_model,
        "DECEPTICON_BLUE_MODEL": gateway_model,
        "LANGGRAPH_STRICT_ASYNC": "1" if strict_async else "",
        "DECEPTICON_LANGGRAPH_RELOAD": "1" if reload else "",
        "INSTALL_EXIT": str(install_exit),
        "REGISTRY_EXIT": str(registry_exit),
        "CONFIG_EXIT": str(config_exit),
        "REGISTRY_JSON": registry_json,
        "REAL_PYTHON": sys.executable,
        "START_MARKER": str(marker),
    }
    result = subprocess.run(command, env=env, cwd=tmp_path, capture_output=True, text=True)
    return result, marker


def test_blue_requires_configured_model(tmp_path: Path):
    result, marker = _run_langgraph_shell(tmp_path, blue_enabled=True, autobot_model="")
    assert result.returncode != 0
    assert "AUTOBOT_MODEL" in result.stderr
    assert not marker.exists()


def test_blue_accepts_shared_gateway_model(tmp_path: Path):
    result, marker = _run_langgraph_shell(
        tmp_path, blue_enabled=True, autobot_model="", gateway_model="ollama_chat/qwen2.5:0.5b"
    )
    assert result.returncode == 0, result.stderr
    assert marker.exists()


@pytest.mark.parametrize(
    ("blue_enabled", "install_exit", "registry_exit", "config_exit", "registry_json", "starts"),
    [
        (True, 7, 0, 0, '{"autobot":"x:y"}', False),
        (True, 0, 8, 0, '{"autobot":"x:y"}', False),
        (True, 0, 0, 0, "{}", False),
        (True, 0, 0, 8, '{"autobot":"x:y"}', False),
        (True, 0, 0, 0, '{"autobot":"x:y"}', True),
        (False, 7, 8, 0, "{}", True),
    ],
)
def test_blue_startup_requires_discovered_graph(
    tmp_path: Path,
    blue_enabled: bool,
    install_exit: int,
    registry_exit: int,
    config_exit: int,
    registry_json: str,
    starts: bool,
):
    result, marker = _run_langgraph_shell(
        tmp_path,
        blue_enabled=blue_enabled,
        install_exit=install_exit,
        registry_exit=registry_exit,
        config_exit=config_exit,
        registry_json=registry_json,
    )
    assert (result.returncode == 0) is starts, result.stderr
    assert marker.exists() is starts
