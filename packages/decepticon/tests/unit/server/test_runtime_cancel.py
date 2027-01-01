"""Cancellation listener must keep waiting after an idle timeout.

langgraph-runtime-inmem 0.36.9 stops listening when ``queue.get()`` hits
the 240s idle timeout, so a later cancel never reaches the worker.
"""

from __future__ import annotations

import asyncio
import inspect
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
    task = asyncio.create_task(ops.listen_for_cancellation(queue, uuid4(), uuid4(), done))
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


def test_runtime_cancel_source_has_no_async_exception_injection() -> None:
    try:
        from decepticon.server import runtime_cancel
    except ImportError:
        pytest.fail("runtime_cancel is required to keep leftover confirmation fail-closed")
    source = inspect.getsource(runtime_cancel)
    assert "PyThreadState_SetAsyncExc" not in source
    assert "ctypes" not in source
    assert "SetAsyncExc" not in source


@pytest.mark.asyncio
async def test_confirm_wait_has_deadline_when_leftover_continues() -> None:
    from decepticon.server.runtime_cancel import LeftoverToken, confirm_run_stopped, register_token

    token = LeftoverToken()
    register_token("run-a", token)
    started = asyncio.get_running_loop().time()
    confirmed = await confirm_run_stopped("run-a", timeout=0.2)
    elapsed = asyncio.get_running_loop().time() - started
    token.mark_done()
    assert confirmed is False
    assert elapsed < 1.0


@pytest.mark.asyncio
async def test_run_a_confirm_does_not_observe_or_clear_run_b() -> None:
    from decepticon.server.runtime_cancel import LeftoverToken, confirm_run_stopped, register_token

    token_a = LeftoverToken()
    token_b = LeftoverToken()
    register_token("run-a", token_a)
    token_a.mark_done()
    register_token("run-b", token_b)
    confirmed_a = await confirm_run_stopped("run-a", timeout=0.2)
    confirmed_b = await confirm_run_stopped("run-b", timeout=0.2)
    assert confirmed_a is True
    assert confirmed_b is False
    assert token_b.done is False
    token_b.mark_done()


@pytest.mark.parametrize("raw", ["NaN", "inf", "1e999"])
def test_nonfinite_confirmation_duration_uses_default(monkeypatch, raw: str) -> None:
    from decepticon.server import runtime_cancel as cancel

    monkeypatch.setenv("DECEPTICON_CANCEL_CONFIRM_SECS", raw)
    assert cancel.confirm_timeout_secs() == cancel._DEFAULT_CONFIRM_SECS


@pytest.mark.asyncio
async def test_equivalent_uuid_cannot_confirm_live_work(monkeypatch) -> None:
    import sys
    from contextlib import nullcontext
    from types import SimpleNamespace
    from unittest.mock import AsyncMock
    from uuid import UUID

    from decepticon.server import runtime_cancel as cancel

    monkeypatch.setitem(
        sys.modules, "langgraph_api.utils", SimpleNamespace(validate_uuid=lambda raw, _: UUID(raw))
    )
    stream = SimpleNamespace(subscribe=AsyncMock(return_value=nullcontext()))
    runs = SimpleNamespace(Stream=stream, cancel=AsyncMock())
    monkeypatch.setitem(
        sys.modules, "langgraph_runtime.database", SimpleNamespace(connect=nullcontext)
    )
    monkeypatch.setitem(sys.modules, "langgraph_runtime.ops", SimpleNamespace(Runs=runs))

    run = uuid4()
    thread = uuid4()
    request = SimpleNamespace(
        path_params={"run_id": run.hex.upper(), "thread_id": thread.hex},
        query_params={"wait": "true"},
    )
    monkeypatch.setattr(cancel, "_ORIGINAL_CANCEL_RUN", AsyncMock())
    monkeypatch.setattr(cancel, "_drain_run_stream", AsyncMock())
    monkeypatch.setenv("DECEPTICON_CANCEL_CONFIRM_SECS", "0.01")
    token = cancel.LeftoverToken()
    cancel.register_token(str(run), token)
    try:
        response = await cancel._cancel_run_fail_closed(request)
        assert response.status_code == 202
        stream.subscribe.assert_awaited_once_with(str(run), str(thread))
    finally:
        cancel.unregister_token(str(run), token)
