"""Tests for extra-tool plumbing and MCP auto-wiring in ``build_tools``."""

from __future__ import annotations

import logging
import sys
import types
from types import SimpleNamespace
from typing import Any

import pytest
from langchain_core.language_models.fake_chat_models import FakeListChatModel
from langchain_core.tools import tool

from decepticon.agents import build as build_module
from decepticon.agents.build import build_tools
from decepticon.agents.standard.recon import create_recon_agent
from decepticon.agents.standard.soundwave import create_soundwave_agent
from decepticon.tools.mcp import client as mcp_client


@tool
def mcp_kali_scan(target: str) -> str:
    """Stub MCP tool for tests."""
    return f"scanned {target}"


class _FakeMCPClient:
    """Stand-in for ``MultiServerMCPClient`` keyed by connection name."""

    instances: list[dict[str, Any]] = []
    fail_names: set[str] = set()

    def __init__(self, connections: dict[str, Any]):
        self.connections = connections
        type(self).instances.append(connections)

    async def get_tools(self) -> list[Any]:
        name = next(iter(self.connections))
        if name in type(self).fail_names:
            raise RuntimeError(f"server {name} is down")
        return [mcp_kali_scan]


@pytest.fixture(autouse=True)
def _reset_mcp_state(monkeypatch: pytest.MonkeyPatch) -> None:
    build_module._MCP_CACHE.clear()
    _FakeMCPClient.instances = []
    _FakeMCPClient.fail_names = set()

    async def _no_sleep(_delay: float) -> None:
        return None

    monkeypatch.setattr(mcp_client, "_sleep", _no_sleep)
    monkeypatch.delenv("DECEPTICON_MCP__SERVERS", raising=False)


def _install_fake_mcp(monkeypatch: pytest.MonkeyPatch) -> None:
    fake_pkg = types.ModuleType("langchain_mcp_adapters")
    fake_client_mod = types.ModuleType("langchain_mcp_adapters.client")
    fake_client_mod.MultiServerMCPClient = _FakeMCPClient  # type: ignore[attr-defined]
    fake_pkg.client = fake_client_mod  # type: ignore[attr-defined]
    monkeypatch.setitem(sys.modules, "langchain_mcp_adapters", fake_pkg)
    monkeypatch.setitem(sys.modules, "langchain_mcp_adapters.client", fake_client_mod)


def _tool_names(tools: list[Any]) -> list[str]:
    return [getattr(item, "name", getattr(item, "__name__", "")) for item in tools]


# ── extra_tools plumbing ─────────────────────────────────────────────


def test_extra_tools_are_appended_after_baseline() -> None:
    base_tool = SimpleNamespace(name="bash")
    extra_tool = SimpleNamespace(name="vendor_probe")

    result = build_tools(
        role="recon",
        standard_tools={"bash": base_tool},
        extra_tools=[extra_tool],
    )

    names = _tool_names(result)
    assert "bash" in names
    assert "vendor_probe" in names
    assert names.index("bash") < names.index("vendor_probe")


def test_disabled_tools_drops_extra_tool_by_name() -> None:
    base_tool = SimpleNamespace(name="bash")
    extra_tool = SimpleNamespace(name="vendor_probe")

    result = build_tools(
        role="recon",
        standard_tools={"bash": base_tool},
        extra_tools=[extra_tool],
        disabled_tools={"vendor_probe"},
    )

    assert "vendor_probe" not in _tool_names(result)
    assert "bash" in _tool_names(result)


def test_name_collision_with_baseline_keeps_baseline() -> None:
    base_tool = SimpleNamespace(name="bash")
    colliding_extra = SimpleNamespace(name="bash")
    other_extra = SimpleNamespace(name="vendor_probe")

    result = build_tools(
        role="recon",
        standard_tools={"bash": base_tool},
        extra_tools=[colliding_extra, other_extra],
    )

    names = _tool_names(result)
    assert names.count("bash") == 1
    assert next(item for item in result if item.name == "bash") is base_tool
    assert "vendor_probe" in names


# ── MCP auto-wiring (Branch A: cached sync load) ─────────────────────


def test_build_tools_auto_loads_mcp_tools_and_caches_once(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    _install_fake_mcp(monkeypatch)
    monkeypatch.setenv(
        "DECEPTICON_MCP__SERVERS",
        '{"kali": {"url": "http://localhost:8000/mcp", "transport": "streamable_http"}}',
    )
    base_tool = SimpleNamespace(name="bash")

    root = logging.getLogger("decepticon")
    prev = root.propagate
    root.propagate = True
    try:
        with caplog.at_level(logging.WARNING, logger="decepticon.agents.build"):
            first = build_tools(role="recon", standard_tools={"bash": base_tool})
    finally:
        root.propagate = prev
    second = build_tools(role="exploit", standard_tools={"bash": base_tool})

    assert "mcp_kali_scan" in _tool_names(first)
    assert "mcp_kali_scan" in _tool_names(second)
    assert len(_FakeMCPClient.instances) == 1
    # Non-policy auto-wiring is loud: names the tools wired without host approval.
    assert any(
        "auto-wiring" in record.getMessage() and "mcp_kali_scan" in record.getMessage()
        for record in caplog.records
    )


def test_one_bad_mcp_server_does_not_break_agent_startup(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    _install_fake_mcp(monkeypatch)
    _FakeMCPClient.fail_names = {"down"}
    monkeypatch.setenv(
        "DECEPTICON_MCP__SERVERS",
        '{"down": {"url": "http://down/mcp", "transport": "streamable_http"},'
        ' "kali": {"url": "http://localhost:8000/mcp", "transport": "streamable_http"}}',
    )
    root = logging.getLogger("decepticon")
    prev = root.propagate
    root.propagate = True
    try:
        with caplog.at_level(logging.WARNING, logger="decepticon.tools.mcp"):
            agent = create_recon_agent(
                llm=FakeListChatModel(responses=["ok"]),
                fallback_models=[],
            )
    finally:
        root.propagate = prev

    tool_names = set(agent.nodes["tools"].bound._tools_by_name)
    assert "mcp_kali_scan" in tool_names
    assert "bash" in tool_names
    assert any("down" in record.getMessage() for record in caplog.records)


def test_soundwave_plan_mode_stays_planning_only_with_mcp_configured(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _install_fake_mcp(monkeypatch)
    monkeypatch.setenv(
        "DECEPTICON_MCP__SERVERS",
        '{"kali": {"url": "http://localhost:8000/mcp", "transport": "streamable_http"}}',
    )
    agent = create_soundwave_agent(
        llm=FakeListChatModel(responses=["ok"]),
        fallback_models=[],
    )

    tool_names = set(agent.nodes["tools"].bound._tools_by_name)
    assert "ask_user_question" in tool_names
    assert "mcp_kali_scan" not in tool_names


@pytest.mark.asyncio
async def test_build_tools_inside_running_loop_skips_mcp_without_crashing(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    _install_fake_mcp(monkeypatch)
    monkeypatch.setenv(
        "DECEPTICON_MCP__SERVERS",
        '{"kali": {"url": "http://localhost:8000/mcp", "transport": "streamable_http"}}',
    )
    root = logging.getLogger("decepticon")
    prev = root.propagate
    root.propagate = True
    try:
        with caplog.at_level(logging.WARNING, logger="decepticon.agents.build"):
            result = build_tools(
                role="recon",
                standard_tools={"bash": SimpleNamespace(name="bash")},
            )
    finally:
        root.propagate = prev

    assert "bash" in _tool_names(result)
    assert "mcp_kali_scan" not in _tool_names(result)
    assert any("running event loop" in record.getMessage() for record in caplog.records)


def test_mcp_loader_crash_is_logged_and_skipped(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    monkeypatch.setenv(
        "DECEPTICON_MCP__SERVERS",
        '{"kali": {"url": "http://localhost:8000/mcp", "transport": "streamable_http"}}',
    )

    async def _boom(_config: Any = None) -> list[Any]:
        raise RuntimeError("unexpected loader crash")

    monkeypatch.setattr(mcp_client, "load_mcp_tools", _boom)
    root = logging.getLogger("decepticon")
    prev = root.propagate
    root.propagate = True
    try:
        with caplog.at_level(logging.WARNING, logger="decepticon.agents.build"):
            result = build_tools(
                role="recon",
                standard_tools={"bash": SimpleNamespace(name="bash")},
            )
    finally:
        root.propagate = prev

    assert "bash" in _tool_names(result)
    assert any("MCP tool loading failed" in record.getMessage() for record in caplog.records)


def _install_fake_host() -> None:
    from decepticon_core.contracts.host_integration import (
        NullHostIntegration,
        set_host_integration,
    )

    class _FakeHost(NullHostIntegration):
        def read_policy(self) -> object:
            return {"revision": 1}

        def policy_tools(self, role: str) -> list[Any]:
            return [SimpleNamespace(name="host_approved_tool")]

    set_host_integration(_FakeHost())


def test_policy_backed_build_excludes_auto_loaded_mcp_tools(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from decepticon_core.contracts.host_integration import set_host_integration

    _install_fake_mcp(monkeypatch)
    _install_fake_host()
    monkeypatch.setenv(
        "DECEPTICON_MCP__SERVERS",
        '{"kali": {"url": "http://localhost:8000/mcp", "transport": "streamable_http"}}',
    )
    try:
        result = build_tools(role="recon", standard_tools={"bash": SimpleNamespace(name="bash")})
        explicit = build_tools(
            role="recon",
            standard_tools={"bash": SimpleNamespace(name="bash")},
            extra_tools=[SimpleNamespace(name="caller_tool")],
        )
    finally:
        set_host_integration(None)

    names = _tool_names(result)
    assert "host_approved_tool" in names
    assert "bash" in names
    assert "mcp_kali_scan" not in names
    assert "caller_tool" in _tool_names(explicit)
