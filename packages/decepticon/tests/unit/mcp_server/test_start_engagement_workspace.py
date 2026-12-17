"""Create, bind and enforce read one workspace: the run-state ``workspace_path``.

``decepticon_start_engagement`` used to materialize ``plan/roe.json`` under one
path and dispatch the run with another, so the runtime (which reads
``<workspace_path>/plan/roe.json``) found no RoE. These tests drive the real MCP
protocol and assert the file lands where the dispatched run reads it.
"""

from __future__ import annotations

from pathlib import Path

import pytest
from mcp.shared.memory import create_connected_server_and_client_session

from decepticon.mcp_server.server import build_server
from decepticon.middleware._roe_rules import load_machine_enforcement
from decepticon_core.utils.engagement_workspace import BOUND_ENGAGEMENT_ENV

from .test_engagements import _config, _FakeClient

_ARGS = {"targets": ["192.0.2.10"], "instruction": "scope only"}


async def _start(fake: _FakeClient, **overrides):
    async with create_connected_server_and_client_session(
        build_server(_config(), client=fake)
    ) as session:
        return await session.call_tool("decepticon_start_engagement", {**_ARGS, **overrides})


def _dispatched_workspace(fake: _FakeClient) -> str:
    call = fake.runs.create_calls[0]
    path = call["config"]["configurable"]["workspace_path"]
    assert call["input"]["workspace_path"] == path
    return path


def _scope(fake: _FakeClient) -> list[str]:
    """In-scope patterns the runtime reads back from the dispatched workspace."""
    rules = load_machine_enforcement(_dispatched_workspace(fake)).in_scope
    return [rule.pattern for rule in rules]


async def test_stack_holding_many_engagements_places_the_roe_where_the_run_reads_it(
    _roe_hermetic: Path,
) -> None:
    fake = _FakeClient()

    result = await _start(fake, engagement_name="eng-a")

    assert not result.isError
    workspace = _dispatched_workspace(fake)
    assert workspace == f"{_roe_hermetic}/eng-a"
    assert (Path(workspace) / "plan" / "roe.json").is_file()
    # The runtime's own read of the dispatched path sees the scope that was created.
    assert load_machine_enforcement(workspace).configured is True


async def test_two_engagements_on_one_stack_do_not_share_a_workspace(
    _roe_hermetic: Path,
) -> None:
    first, second = _FakeClient(), _FakeClient()

    await _start(first, engagement_name="eng-a")
    await _start(second, targets=["192.0.2.77"], engagement_name="eng-b")

    assert _dispatched_workspace(first) != _dispatched_workspace(second)
    assert _scope(first) == ["192.0.2.10"]
    assert _scope(second) == ["192.0.2.77"]


async def test_bound_stack_places_the_roe_in_the_bound_workspace(
    _roe_hermetic: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv(BOUND_ENGAGEMENT_ENV, "eng-a")
    fake = _FakeClient()

    result = await _start(fake, engagement_name="eng-a")

    assert not result.isError
    workspace = _dispatched_workspace(fake)
    assert workspace == str(_roe_hermetic)
    assert (_roe_hermetic / "plan" / "roe.json").is_file()
    assert load_machine_enforcement(workspace).configured is True


async def test_bound_stack_refuses_another_engagement_before_writing_anything(
    _roe_hermetic: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv(BOUND_ENGAGEMENT_ENV, "eng-a")
    fake = _FakeClient()

    result = await _start(fake, engagement_name="eng-b")

    assert result.isError
    assert "bound to engagement 'eng-a'" in str(result.content)
    assert list(_roe_hermetic.iterdir()) == []
    assert fake.threads.created == 0
    assert fake.runs.create_calls == []


async def test_workspace_is_not_a_caller_supplied_tool_argument(_roe_hermetic: Path) -> None:
    async with create_connected_server_and_client_session(
        build_server(_config(), client=_FakeClient())
    ) as session:
        tools = {tool.name: tool for tool in (await session.list_tools()).tools}

    assert "workspace_path" not in tools["decepticon_start_engagement"].inputSchema["properties"]


async def test_status_reports_no_findings_for_an_engagement_the_stack_cannot_hold(
    _roe_hermetic: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv(BOUND_ENGAGEMENT_ENV, "eng-a")
    fake = _FakeClient(runs=[{"run_id": "r1", "status": "running"}])
    async with create_connected_server_and_client_session(
        build_server(_config(), client=fake)
    ) as session:
        result = await session.call_tool(
            "decepticon_engagement_status", {"thread_id": "t1", "engagement_name": "eng-b"}
        )

    assert not result.isError
    assert result.structuredContent is not None
    assert result.structuredContent["findings_available"] is False
