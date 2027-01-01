from __future__ import annotations

from types import SimpleNamespace
from typing import Any

import pytest
from langchain.agents import create_agent
from langchain.agents.middleware import AgentMiddleware
from langchain_core.messages import AIMessage, HumanMessage, SystemMessage, ToolMessage
from langchain_core.tools import tool

from decepticon.middleware.step_budget import StepBudgetMiddleware


def _state(n: int, remaining_steps: int | None = None) -> SimpleNamespace:
    messages = [AIMessage(content=f"m{i}") for i in range(n)]
    state: dict[str, Any] = {"messages": messages}
    if remaining_steps is not None:
        state["remaining_steps"] = remaining_steps

    def override(**kwargs: Any) -> SimpleNamespace:
        return SimpleNamespace(
            state=state,
            messages=kwargs.get("messages", messages),
            tools=kwargs.get("tools", [object()]),
            tool_choice=kwargs.get("tool_choice"),
            override=override,
        )

    return SimpleNamespace(
        state=state,
        messages=messages,
        tools=[object()],
        tool_choice=None,
        override=override,
    )


async def _async_identity(request):
    return request


def test_injects_wrap_up_at_80pct():
    mw = StepBudgetMiddleware(total_steps=100)
    request = _state(85)
    handled = mw.wrap_model_call(request, lambda r: r)
    notes = [
        m for m in handled.messages if isinstance(m, SystemMessage) and "step budget" in m.content
    ]
    assert len(notes) == 1 and "85 of 100" in notes[0].content


def test_injects_hard_stop_at_100pct():
    mw = StepBudgetMiddleware(total_steps=100)
    request = _state(100)
    handled = mw.wrap_model_call(request, lambda r: r)
    notes = [
        m for m in handled.messages if isinstance(m, SystemMessage) and "HARD STOP" in m.content
    ]
    assert len(notes) == 1 and "Do not call any more tools" in notes[0].content
    assert handled.tools == []
    assert handled.tool_choice == "none"


def test_silent_well_under_budget():
    mw = StepBudgetMiddleware(total_steps=100)
    request = _state(10)
    handled = mw.wrap_model_call(request, lambda r: r)
    notes = [
        m for m in handled.messages if isinstance(m, SystemMessage) and "step budget" in m.content
    ]
    assert notes == []


def test_invalid_total_rejected():
    with pytest.raises(ValueError):
        StepBudgetMiddleware(total_steps=0)


async def test_async_injects_hard_stop_at_100pct():
    mw = StepBudgetMiddleware(total_steps=100)
    request = _state(100)
    handled = await mw.awrap_model_call(request, _async_identity)
    notes = [
        m for m in handled.messages if isinstance(m, SystemMessage) and "HARD STOP" in m.content
    ]
    assert len(notes) == 1 and "Do not call any more tools" in notes[0].content
    assert handled.tools == []
    assert handled.tool_choice == "none"


async def test_async_injects_wrap_up_at_80pct():
    mw = StepBudgetMiddleware(total_steps=100)
    request = _state(85)
    handled = await mw.awrap_model_call(request, _async_identity)
    notes = [
        m for m in handled.messages if isinstance(m, SystemMessage) and "step budget" in m.content
    ]
    assert len(notes) == 1 and "85 of 100" in notes[0].content


async def test_async_silent_well_under_budget():
    mw = StepBudgetMiddleware(total_steps=100)
    request = _state(10)
    handled = await mw.awrap_model_call(request, _async_identity)
    notes = [
        m for m in handled.messages if isinstance(m, SystemMessage) and "step budget" in m.content
    ]
    assert notes == []


async def test_sync_and_async_notes_match():
    mw = StepBudgetMiddleware(total_steps=100)
    for steps in (10, 85, 100):
        request = _state(steps)
        sync_handled = mw.wrap_model_call(request, lambda r: r)
        async_handled = await mw.awrap_model_call(request, _async_identity)
        assert [m.content for m in sync_handled.messages] == [
            m.content for m in async_handled.messages
        ]


def test_remaining_supersteps_hard_stop_before_message_budget():
    middleware = StepBudgetMiddleware(total_steps=1000)
    request = _state(5, remaining_steps=4)
    stopped = middleware.wrap_model_call(request, lambda r: r)
    assert stopped.tools == []
    assert stopped.tool_choice == "none"
    assert "HARD STOP" in stopped.messages[-1].content
    assert "supersteps away" in stopped.messages[-1].content


def test_effective_recursion_limit_adds_margin():
    from decepticon.middleware.step_budget import RECURSION_MARGIN, effective_recursion_limit

    assert RECURSION_MARGIN == 50
    assert effective_recursion_limit(150) == 200
    assert effective_recursion_limit(20) == 70


class _AlwaysToolCallingModel:
    """Keep tool-calling until the hard stop strips tools or injects wrap-up."""

    def __init__(self) -> None:
        self.calls = 0

    def bind_tools(self, tools: Any, **kwargs: Any) -> "_AlwaysToolCallingModel":
        return self

    def bind(self, **kwargs: Any) -> "_AlwaysToolCallingModel":
        return self

    def invoke(self, messages: list[Any], **kwargs: Any) -> AIMessage:
        self.calls += 1
        last = messages[-1] if messages else None
        if isinstance(last, SystemMessage) and "HARD STOP" in last.content:
            return AIMessage(content="final answer")
        return AIMessage(
            content="working",
            tool_calls=[{"id": f"call_{self.calls}", "name": "noop", "args": {}}],
        )

    async def ainvoke(self, messages: list[Any], **kwargs: Any) -> AIMessage:
        return self.invoke(messages, **kwargs)


def _model_hook_middleware(index: int) -> AgentMiddleware:
    namespace = {
        "before_model": lambda self, state, runtime: None,
        "after_model": lambda self, state, runtime: None,
    }
    return type(f"_ModelHookMiddleware{index}", (AgentMiddleware,), namespace)()


def _hook_heavy_agent(model: Any, middleware: list[Any], budget: int) -> Any:
    @tool
    def noop() -> str:
        """No-op tool exercised by the scripted model."""
        return "ok"

    return create_agent(
        model,
        tools=[noop],
        middleware=[*middleware, StepBudgetMiddleware(total_steps=budget)],
    )


def test_superstep_guard_stops_hook_heavy_run_before_recursion_limit():
    """Hook nodes consume graph steps faster than the message budget."""
    from decepticon.middleware.step_budget import effective_recursion_limit

    budget = 20
    model = _AlwaysToolCallingModel()
    agent = _hook_heavy_agent(model, [_model_hook_middleware(i) for i in range(6)], budget)
    result = agent.invoke(
        {"messages": [HumanMessage(content="go")]},
        {"recursion_limit": effective_recursion_limit(budget)},
    )
    assert result["messages"][-1].content == "final answer"
    assert any(isinstance(message, HumanMessage) for message in result["messages"])
    assert any(isinstance(message, ToolMessage) for message in result["messages"])
    assert model.calls == 5
