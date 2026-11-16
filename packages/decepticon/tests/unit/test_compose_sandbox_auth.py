"""Regression tests for sandbox daemon authentication defaults.

The daemon executes every agent command. A regression that drops the bearer
token, or lets a tokenless daemon bind a routable interface, would expose
command execution to any peer on ``sandbox-net``.
"""

from __future__ import annotations

import importlib
from pathlib import Path

import yaml

_DAEMON_MAIN = importlib.import_module("decepticon_sandbox.server.__main__")
_REPO_ROOT = Path(__file__).resolve().parents[4]


class TestBindAuthError:
    def test_loopback_without_token_is_allowed(self) -> None:
        for host in ("127.0.0.1", "localhost", "::1"):
            assert _DAEMON_MAIN.bind_auth_error(host, "") is None

    def test_non_loopback_without_token_is_refused(self) -> None:
        error = _DAEMON_MAIN.bind_auth_error("0.0.0.0", "")
        assert error is not None
        assert "SANDBOX_TOKEN" in error

    def test_non_loopback_with_token_is_allowed(self) -> None:
        assert _DAEMON_MAIN.bind_auth_error("0.0.0.0", "secret") is None


class TestTemplateDefaults:
    def test_both_env_templates_default_telemetry_off(self) -> None:
        for relative in (".env.example", "clients/launcher/internal/config/env.example"):
            text = (_REPO_ROOT / relative).read_text()
            assert "\nDECEPTICON_TELEMETRY=off\n" in text, relative

    def test_both_env_templates_declare_sandbox_token(self) -> None:
        for relative in (".env.example", "clients/launcher/internal/config/env.example"):
            text = (_REPO_ROOT / relative).read_text()
            assert "\nSANDBOX_TOKEN=\n" in text, relative


class TestComposeWiring:
    def test_sandbox_and_langgraph_share_the_token(self) -> None:
        compose = yaml.safe_load((_REPO_ROOT / "docker-compose.yml").read_text())
        services = compose["services"]
        for name in ("sandbox", "langgraph"):
            environment = services[name]["environment"]
            assert "SANDBOX_TOKEN=${SANDBOX_TOKEN:-}" in environment, name

    def test_entrypoint_refuses_start_without_token(self) -> None:
        entrypoint = (_REPO_ROOT / "containers/sandbox-entrypoint.sh").read_text()
        assert "SANDBOX_TOKEN is required" in entrypoint
        assert "exit 1" in entrypoint
