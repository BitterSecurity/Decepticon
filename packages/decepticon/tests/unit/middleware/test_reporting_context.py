"""Report tool dispatch binds and restores the current graph partition."""

from pathlib import Path
from types import SimpleNamespace

import pytest
from langchain.agents import create_agent
from langchain_core.language_models.fake_chat_models import GenericFakeChatModel
from langchain_core.messages import AIMessage, HumanMessage
from langchain_core.tools import tool

from decepticon.middleware.engagement import EngagementContextMiddleware, ReportingScopeError
from decepticon_core.utils.engagement_scope import (
    get_active_engagement,
    reset_active_engagement,
    set_active_engagement,
)


def request(tool_name: str = "report_executive"):
    return SimpleNamespace(
        tool=SimpleNamespace(name=tool_name),
        state={
            "engagement_name": "audit-case",
            "kg_engagement": "tenant-a.audit-case",
            "workspace_path": "/workspace/audit-case",
        },
        runtime=SimpleNamespace(config={"configurable": {"kg_engagement": "tenant-a.audit-case"}}),
    )


def test_report_uses_composite_partition_and_restores_previous_context():
    token = set_active_engagement("previous-case")
    try:
        answer = EngagementContextMiddleware().wrap_tool_call(
            request(), lambda _: get_active_engagement()
        )
        assert answer == "tenant-a.audit-case"
        assert get_active_engagement() == "previous-case"
    finally:
        reset_active_engagement(token)


def test_report_rejects_conflicting_run_partition():
    call = request()
    call.runtime.config["configurable"]["kg_engagement"] = "other-case"
    with pytest.raises(ReportingScopeError):
        EngagementContextMiddleware().wrap_tool_call(call, lambda _: "unreachable")


def test_report_restores_context_when_handler_raises():
    def failing_handler(_):
        raise RuntimeError("report failed")

    token = set_active_engagement("previous-case")
    try:
        with pytest.raises(RuntimeError, match="report failed"):
            EngagementContextMiddleware().wrap_tool_call(request(), failing_handler)
        assert get_active_engagement() == "previous-case"
    finally:
        reset_active_engagement(token)


@pytest.mark.asyncio
async def test_async_report_uses_composite_partition_and_restores_context():
    async def handler(_):
        return get_active_engagement()

    token = set_active_engagement("previous-case")
    try:
        assert (
            await EngagementContextMiddleware().awrap_tool_call(request(), handler)
            == "tenant-a.audit-case"
        )
        assert get_active_engagement() == "previous-case"
    finally:
        reset_active_engagement(token)


@pytest.mark.parametrize("async_mode", [False, True])
async def test_non_report_tool_uses_trusted_graph_partition_and_restores_context(async_mode):
    token = set_active_engagement("previous-case")
    try:
        call = request("kg_record")

        def handler(_request):
            return get_active_engagement()

        async def ahandler(_request):
            return get_active_engagement()

        if async_mode:
            answer = await EngagementContextMiddleware().awrap_tool_call(call, ahandler)
        else:
            answer = EngagementContextMiddleware().wrap_tool_call(call, handler)
        assert answer == "tenant-a.audit-case"
        assert get_active_engagement() == "previous-case"
    finally:
        reset_active_engagement(token)


def test_real_agent_binds_engagement_to_every_tool_call(tmp_path: Path) -> None:
    observed: list[str | None] = []

    @tool
    def probe() -> str:
        """Record the active engagement partition."""
        observed.append(get_active_engagement())
        return "ok"

    class FakeModel(GenericFakeChatModel):
        def bind_tools(self, tools, **kwargs):
            return self

    model = FakeModel(
        messages=iter(
            [
                AIMessage(content="", tool_calls=[{"name": "probe", "args": {}, "id": "c1"}]),
                AIMessage(content="done"),
            ]
        )
    )
    agent = create_agent(
        model=model,
        tools=[probe],
        middleware=[EngagementContextMiddleware()],
    )
    previous = get_active_engagement()
    agent.invoke(
        {"messages": [HumanMessage("go")]},
        {
            "configurable": {
                "engagement_name": "audit-case",
                "kg_engagement": "tenant-a.audit-case",
                "workspace_path": str(tmp_path),
            }
        },
    )
    assert observed == ["tenant-a.audit-case"]
    assert get_active_engagement() == previous
