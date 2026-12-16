"""A failed delegated run must reach the coordinator as a failed task result."""

from __future__ import annotations

from typing import Any

import pytest
from deepagents.backends import FilesystemBackend
from deepagents.middleware.subagents import CompiledSubAgent, SubAgentMiddleware
from langchain.tools import ToolRuntime
from langchain_core.messages import AIMessage
from langchain_core.runnables import Runnable

from decepticon.core.subagent_streaming import (
    StreamingRunnable,
    clear_subagent_renderer,
    set_subagent_renderer,
)
from decepticon.middleware import opplan_dispatch


class _Child(Runnable):
    def __init__(self, *, outcome: str) -> None:
        self.outcome = outcome

    def invoke(self, input: Any, config: Any = None, **kwargs: Any) -> Any:
        raise AssertionError("streaming path expected")

    async def ainvoke(self, input: Any, config: Any = None, **kwargs: Any) -> Any:
        raise AssertionError("streaming path expected")

    def stream(self, input: Any, config: Any = None, **kwargs: Any):
        if self.outcome == "exception":
            raise RuntimeError("specialist unavailable")
        if self.outcome == "ok":
            yield {"messages": [AIMessage(content="recon completed")]}

    async def astream(self, input: Any, config: Any = None, **kwargs: Any):
        if self.outcome == "exception":
            raise RuntimeError("specialist unavailable")
        if self.outcome == "ok":
            yield {"messages": [AIMessage(content="recon completed")]}


class _Renderer:
    def on_subagent_start(self, *args: Any, **kwargs: Any) -> None: ...
    def on_subagent_end(self, *args: Any, **kwargs: Any) -> None: ...
    def on_subagent_message(self, *args: Any, **kwargs: Any) -> None: ...


@pytest.mark.asyncio
@pytest.mark.parametrize("outcome", ["exception", "empty", "ok"])
@pytest.mark.parametrize("async_mode", [False, True], ids=["sync", "async"])
@pytest.mark.parametrize("workflow_snapshot", [False, True], ids=["plain", "workflow"])
async def test_delegated_failure_is_a_failed_task_result(
    tmp_path, monkeypatch, outcome: str, async_mode: bool, workflow_snapshot: bool
) -> None:
    backend = FilesystemBackend(root_dir=tmp_path, virtual_mode=True)
    subagent = CompiledSubAgent(
        name="recon",
        description="Recon specialist",
        runnable=StreamingRunnable(_Child(outcome=outcome), "recon"),
    )
    original = SubAgentMiddleware(backend=backend, subagents=[subagent]).tools[0]
    tool = opplan_dispatch.planned_task_tool(original, backend=backend)
    monkeypatch.setattr(opplan_dispatch, "validate_task_plan", lambda *args, **kwargs: None)
    runtime = ToolRuntime(
        state={"messages": [], **({"workflow_snapshot": "pinned"} if workflow_snapshot else {})},
        context=None,
        config={},
        stream_writer=lambda _: None,
        tool_call_id="task-call",
        store=None,
        tools=[],
    )
    token = set_subagent_renderer(_Renderer())
    try:
        arguments = dict(
            description="Fetch one in-scope page",
            subagent_type="recon",
            task_id="OBJ-01",
            plan_revision=1,
            runtime=runtime,
        )
        result = await tool.coroutine(**arguments) if async_mode else tool.func(**arguments)
    finally:
        clear_subagent_renderer(token)
    assert result.update["messages"][0].status == ("success" if outcome == "ok" else "error")
    assert "recon" in result.update["messages"][0].text
    assert "_decepticon_subagent_failed" not in result.update
    assert ("delegation_failure_events" in result.update) is (outcome != "ok")
