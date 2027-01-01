"""Cancellation listener must keep waiting after an idle timeout.

langgraph-runtime-inmem 0.36.9 stops listening when ``queue.get()`` hits
the 240s idle timeout, so a later cancel never reaches the worker.
"""

from __future__ import annotations

import asyncio
from typing import Any
from uuid import uuid4

import pytest
from langgraph_api.asyncio import ValueEvent
from langgraph_runtime_inmem import ops


def _install_if_present() -> None:
    try:
        from decepticon.server.runtime_cancel import install
    except ImportError:
        return
    install()


class _ControlMessage:
    def __init__(self, data: bytes) -> None:
        self.data = data
        self.reason = None


@pytest.mark.asyncio
async def test_listener_accepts_cancel_after_idle_timeout(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _install_if_present()
    real_wait_for = asyncio.wait_for
    idle_timeouts = 0

    async def wait_for_idle_once(awaitable: Any, timeout: float | None) -> Any:
        nonlocal idle_timeouts
        if idle_timeouts == 0:
            idle_timeouts += 1
            return await real_wait_for(awaitable, 0.05)
        return await real_wait_for(awaitable, timeout)

    monkeypatch.setattr(asyncio, "wait_for", wait_for_idle_once)

    queue: asyncio.Queue[_ControlMessage] = asyncio.Queue()
    done = ValueEvent()
    task = asyncio.create_task(
        ops.listen_for_cancellation(queue, uuid4(), uuid4(), done)
    )
    try:
        await asyncio.sleep(0.15)
        monkeypatch.setattr(asyncio, "wait_for", real_wait_for)
        await queue.put(_ControlMessage(b"rollback"))
        deadline = asyncio.get_running_loop().time() + 1.0
        while not done.is_set() and asyncio.get_running_loop().time() < deadline:
            await asyncio.sleep(0.05)
    finally:
        if not task.done():
            task.cancel()
            with pytest.raises(asyncio.CancelledError):
                await task

    assert idle_timeouts == 1
    assert done.is_set()
