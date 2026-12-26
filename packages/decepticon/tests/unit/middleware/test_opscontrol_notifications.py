"""OpsControlNotificationMiddleware: async polling must not block or hang the loop."""

from __future__ import annotations

import asyncio
import threading
import time

from langchain.agents import create_agent
from langchain_core.language_models.fake_chat_models import GenericFakeChatModel
from langchain_core.messages import AIMessage, HumanMessage

from decepticon.middleware import opscontrol_notifications as mod
from decepticon.middleware.opscontrol_notifications import OpsControlNotificationMiddleware


class _StubClient:
    """Stub OpsControlClient with configurable latency / blocking."""

    def __init__(
        self,
        profiles: list[dict] | None = None,
        delay: float = 0.0,
        block_seconds: float = 0.0,
    ) -> None:
        self._profiles = profiles or []
        self._delay = delay
        self._block_seconds = block_seconds
        self.calls = 0

    def list_profiles(self) -> list[dict]:
        self.calls += 1
        if self._block_seconds:
            threading.Event().wait(self._block_seconds)
        if self._delay:
            time.sleep(self._delay)
        return self._profiles


async def test_abefore_model_does_not_block_event_loop() -> None:
    """A slow sync client must not stall the event loop while abefore_model awaits."""
    client = _StubClient(delay=0.5)
    mw = OpsControlNotificationMiddleware(client=client)

    ticks = 0
    done = asyncio.Event()

    async def ticker() -> None:
        nonlocal ticks
        while not done.is_set():
            ticks += 1
            await asyncio.sleep(0.01)

    task = asyncio.create_task(ticker())
    try:
        result = await mw.abefore_model({"messages": []}, None)
    finally:
        done.set()
        await task

    assert result is None
    assert client.calls == 1
    # A blocking call on the loop would leave ticker at 0.
    assert ticks >= 10


async def test_abefore_model_times_out_instead_of_hanging(monkeypatch) -> None:
    """A wedged daemon poll must be abandoned after the configured timeout."""
    monkeypatch.setattr(mod, "OPS_POLL_TIMEOUT_SECONDS", 0.2)
    client = _StubClient(block_seconds=5.0)
    mw = OpsControlNotificationMiddleware(client=client)

    started = time.monotonic()
    result = await mw.abefore_model({"messages": []}, None)
    elapsed = time.monotonic() - started

    assert result is None
    assert elapsed < 1.5


async def test_abefore_model_notifies_once_per_transition() -> None:
    """Dedup semantics are preserved on the async path."""
    client = _StubClient(profiles=[{"workload": "ad", "state": "running"}])
    mw = OpsControlNotificationMiddleware(client=client)

    first = await mw.abefore_model({"messages": []}, None)
    second = await mw.abefore_model({"messages": []}, None)

    assert first is not None
    assert "running" in first["messages"][0].content
    assert second is None


def test_before_model_notifies_once_per_transition() -> None:
    """Dedup semantics are preserved on the sync path."""
    client = _StubClient(profiles=[{"workload": "ad", "state": "running"}])
    mw = OpsControlNotificationMiddleware(client=client)

    first = mw.before_model({"messages": []}, None)
    second = mw.before_model({"messages": []}, None)

    assert first is not None
    assert "running" in first["messages"][0].content
    assert second is None


async def test_middleware_runs_in_create_agent_graph() -> None:
    """The middleware is wired end-to-end through LangChain's agent factory."""
    model = GenericFakeChatModel(messages=iter([AIMessage(content="ok")]))
    client = _StubClient(profiles=[{"workload": "ad", "state": "running"}])
    agent = create_agent(
        model=model,
        tools=[],
        middleware=[OpsControlNotificationMiddleware(client=client)],
    )

    out = await asyncio.wait_for(
        agent.ainvoke({"messages": [HumanMessage(content="hi")]}),
        timeout=10,
    )

    assert client.calls >= 1
    assert any("<system-reminder>" in m.content for m in out["messages"])
    assert out["messages"][-1].content == "ok"
