"""Bounded synthetic graphs for the 2.2.x remaining-step guard."""

from typing import Any

from langchain.agents import create_agent
from langchain_core.language_models.chat_models import BaseChatModel
from langchain_core.messages import AIMessage, HumanMessage, ToolMessage
from langchain_core.outputs import ChatGeneration, ChatResult
from langchain_core.tools import tool

from decepticon.middleware.step_budget import StepBudgetMiddleware


class ToolLoopModel(BaseChatModel):
    """Always request another tool when bound; respect actual binding removal."""

    @property
    def _llm_type(self) -> str:
        return "offline-step-budget-fixture"

    def bind_tools(self, tools, **kwargs: Any):
        return self.bind(fixture_tools_enabled=bool(tools))

    def _generate(self, messages, stop=None, run_manager=None, **kwargs: Any):
        message = (
            AIMessage(
                content="",
                tool_calls=[
                    {
                        "name": "work",
                        "args": {},
                        "id": f"work-{len(messages)}",
                    }
                ],
            )
            if kwargs.get("fixture_tools_enabled")
            else AIMessage(content="finished")
        )
        return ChatResult(generations=[ChatGeneration(message=message)])


@tool
def work() -> str:
    """Return a deterministic local fixture result."""
    return "local fixture"


def test_graph_superstep_guard_stops_sync_tool_loop_before_runtime_limit():
    graph = create_agent(
        ToolLoopModel(),
        tools=[work],
        middleware=[StepBudgetMiddleware(total_steps=1000)],
    )
    result = graph.invoke(
        {"messages": [HumanMessage(content="bounded work")]}, {"recursion_limit": 12}
    )
    tool_messages = [message for message in result["messages"] if isinstance(message, ToolMessage)]
    assert tool_messages
    assert result["messages"][0].content == "bounded work"
    assert result["messages"][-1].content == "finished"


async def test_graph_superstep_guard_stops_async_tool_loop_before_runtime_limit():
    graph = create_agent(
        ToolLoopModel(),
        tools=[work],
        middleware=[StepBudgetMiddleware(total_steps=1000)],
    )
    result = await graph.ainvoke(
        {"messages": [HumanMessage(content="bounded work")]}, {"recursion_limit": 12}
    )
    tool_messages = [message for message in result["messages"] if isinstance(message, ToolMessage)]
    assert tool_messages
    assert result["messages"][0].content == "bounded work"
    assert result["messages"][-1].content == "finished"
