"""Check the launcher's PTY gate with an isolated stand-in process."""

from __future__ import annotations

import importlib
import json
import os
import stat
import sys
from pathlib import Path

import pytest


@pytest.fixture
def verifier(monkeypatch: pytest.MonkeyPatch):
    monkeypatch.syspath_prepend(str(Path(__file__).parent))
    return importlib.import_module("verify_launcher_tui")


def test_stage_home_keeps_installed_inputs_private(tmp_path: Path, verifier) -> None:
    source = tmp_path / "source"
    (source / "config").mkdir(parents=True)
    for name, body in {
        "VERSION": "3.0.0\n",
        "docker-compose.yml": "services: {}\n",
        ".env.example": "EXAMPLE=1\n",
        ".env": "LITELLM_MASTER_KEY=ci-fixture-master-key\nPOSTGRES_PASSWORD=ci-fixture\n",
        "config/litellm.yaml": "model_list: []\n",
    }.items():
        (source / name).write_text(body)
    home = tmp_path / "launcher-smoke-unit"
    assert verifier.stage_home(source, home) == "3.0.0-dev"
    assert (home / "docker-compose.yml").read_bytes() == (
        source / "docker-compose.yml"
    ).read_bytes()
    assert (home / ".version").read_text() == "3.0.0-dev\n"
    assert (home / ".env").stat().st_mode & 0o777 == 0o600
    assert (home / "workspace" / verifier.ENGAGEMENT).is_dir()
    assert not (home / "workspace" / verifier.ENGAGEMENT / "plan" / "roe.json").exists()
    assert not (home / "containers/postgres-init").exists()
    assert not (home / "openshell-gateway.toml").exists()
    assert f"DECEPTICON_STACK_NAME={verifier.STACK_NAME}" in (home / ".env").read_text()
    with pytest.raises(ValueError, match="empty"):
        verifier.stage_home(source, home)
    (source / ".env").write_text("LITELLM_MASTER_KEY=private-key\n")
    with pytest.raises(ValueError, match="Blue CI fixture"):
        verifier.stage_home(source, tmp_path / "launcher-smoke-unsafe")


def test_live_entrypoint_rejects_a_non_ci_home(
    tmp_path: Path, verifier, monkeypatch: pytest.MonkeyPatch
) -> None:
    launcher = tmp_path / "launcher"
    launcher.touch()
    monkeypatch.setenv("GITHUB_ACTIONS", "false")
    monkeypatch.setattr(
        sys,
        "argv",
        ["verify_launcher_tui.py", "--home", str(tmp_path), "--launcher", str(launcher)],
    )
    with pytest.raises(ValueError, match="CI runner temp"):
        verifier.main()


def _fake_launcher(path: Path, status: str) -> None:
    path.write_text(
        "#!/usr/bin/env python3\n"
        "import sys, tty\n"
        "tty.setraw(0)\n"
        "read = sys.stdin.buffer.read\n"
        "write = sys.stdout.buffer.write\n"
        "write(b'Share basic telemetry?\\r\\nNo, keep it off\\r\\n'); sys.stdout.flush()\n"
        "if read(1) != b'n': sys.exit(6)\n"
        "write(b'Telemetry: kept off.\\r\\n'); sys.stdout.flush()\n"
        "write(b'engagements (1)\\r\\nci-session\\r\\n'); sys.stdout.flush()\n"
        "if read(3) != b'\\x1b[B' or read(1) != b'\\r': sys.exit(2)\n"
        "write(b'[5/5] Connect\\r\\nConversation\\r\\n'); sys.stdout.flush()\n"
        "if read(7) != b'/status': sys.exit(3)\n"
        "write(b'/status'); sys.stdout.flush()\n"
        "if read(1) != b'\\r': sys.exit(4)\n"
        f"write(b'Engagement: ci-session\\r\\nLangGraph: {status}\\r\\n'); sys.stdout.flush()\n"
        "if read(1) != b'\\x03': sys.exit(5)\n"
    )
    path.chmod(path.stat().st_mode | stat.S_IXUSR)


@pytest.mark.parametrize("status,passes", [("connected", True), ("disconnected", False)])
def test_launcher_gate_requires_live_connection(
    tmp_path: Path, verifier, status: str, passes: bool
) -> None:
    home = tmp_path / "launcher-smoke-unit"
    (home / "host-home").mkdir(parents=True)
    launcher = tmp_path / "launcher"
    _fake_launcher(launcher, status)
    if passes:
        verifier.drive_launcher(launcher, home, 3)
    else:
        with pytest.raises(AssertionError, match="LangGraph: connected"):
            verifier.drive_launcher(launcher, home, 3)
    assert os.path.isdir(home / "host-home")


def test_installed_bind_check_requires_launcher_inputs(
    tmp_path: Path, verifier, monkeypatch: pytest.MonkeyPatch
) -> None:
    home = tmp_path / "launcher-smoke-unit"
    init_dir = home / "containers/postgres-init"
    init_dir.mkdir(parents=True)
    gateway = home / "openshell-gateway.toml"
    gateway.write_text("[gateway]\n")
    config = home / "config/litellm.yaml"
    config.parent.mkdir()
    config.write_text("model_list: []\n")
    services = {
        "postgres": {
            "volumes": [
                {
                    "type": "bind",
                    "source": str(init_dir),
                    "target": "/docker-entrypoint-initdb.d",
                }
            ]
        },
        "openshell-gateway": {
            "volumes": [
                {
                    "type": "bind",
                    "source": str(gateway),
                    "target": "/etc/openshell/gateway.toml",
                }
            ]
        },
        "litellm": {"volumes": [{"type": "bind", "source": str(config), "target": "/etc/litellm"}]},
    }

    actual_gateway = [str(gateway)]

    def rendered(command, **kwargs):
        if command[:2] == ["docker", "compose"]:
            assert kwargs["cwd"] == home
            assert kwargs["env"]["OPENSHELL_GATEWAY_TOML"] == str(gateway)
            return json.dumps({"services": services})
        if command[:2] == ["docker", "ps"]:
            if "label=com.docker.compose.service=postgres" in command:
                return "postgres-id\n"
            if "label=com.docker.compose.service=openshell-gateway" in command:
                return "gateway-id\n"
        if command[:2] == ["docker", "inspect"]:
            if command[-1] == "postgres-id":
                return json.dumps(
                    [
                        {
                            "Type": "bind",
                            "Source": str(init_dir),
                            "Destination": "/docker-entrypoint-initdb.d",
                        }
                    ]
                )
            if command[-1] == "gateway-id":
                return json.dumps(
                    [
                        {
                            "Type": "bind",
                            "Source": actual_gateway[0],
                            "Destination": "/etc/openshell/gateway.toml",
                        }
                    ]
                )
        raise AssertionError(f"unexpected Docker command: {command}")

    monkeypatch.setattr(verifier.subprocess, "check_output", rendered)
    verifier.verify_installed_bind_sources(home)
    actual_gateway[0] = "/tmp/unrelated-gateway.toml"
    with pytest.raises(AssertionError, match="running openshell-gateway has an unexpected"):
        verifier.verify_installed_bind_sources(home)
    actual_gateway[0] = str(gateway)
    config.unlink()
    with pytest.raises(AssertionError, match="litellm bind source is missing"):
        verifier.verify_installed_bind_sources(home)
    config.write_text("model_list: []\n")
    (init_dir / "unexpected.sh").touch()
    with pytest.raises(AssertionError, match="empty Compose-created"):
        verifier.verify_installed_bind_sources(home)
