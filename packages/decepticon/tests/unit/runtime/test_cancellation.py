"""Unit tests for termination-verified cancellation."""

from __future__ import annotations

import asyncio
from typing import Any

import pytest

from decepticon.runtime.cancellation import (
    CancellationResult,
    TERMINAL_RUN_STATUSES,
    confirm_cancellation,
)


class StubRunClient:
    """Stub LangGraph client whose run status changes over time."""

    def __init__(self, statuses: list[str]) -> None:
        self._statuses = list(statuses)
        self.calls = 0

    async def runs_get(self, thread_id: str, run_id: str) -> dict[str, Any]:
        del thread_id, run_id
        self.calls += 1
        index = min(self.calls - 1, len(self._statuses) - 1)
        return {"status": self._statuses[index]}

    # Attribute-style access used by the langgraph SDK surface.
    @property
    def runs(self) -> "StubRunClient":
        return self

    async def get(self, thread_id: str, run_id: str) -> dict[str, Any]:
        return await self.runs_get(thread_id, run_id)


@pytest.mark.asyncio
async def test_confirmed_after_terminal_status() -> None:
    client = StubRunClient(["running", "running", "cancelled"])
    result = await confirm_cancellation(
        client,
        thread_id="t1",
        run_id="r1",
        timeout_seconds=5.0,
        poll_interval_seconds=0.01,
    )
    assert isinstance(result, CancellationResult)
    assert result.confirmed is True
    assert result.pending is False
    assert result.run_status == "cancelled"
    assert client.calls == 3


@pytest.mark.asyncio
async def test_pending_when_run_never_terminates() -> None:
    client = StubRunClient(["running"])
    result = await confirm_cancellation(
        client,
        thread_id="t1",
        run_id="r1",
        timeout_seconds=0.05,
        poll_interval_seconds=0.01,
    )
    assert result.confirmed is False
    assert result.pending is True
    assert result.run_status == "running"
    assert "timeout" in result.reason


@pytest.mark.asyncio
async def test_lookup_failure_reports_pending() -> None:
    class FailingClient:
        @property
        def runs(self) -> "FailingClient":
            return self

        async def get(self, thread_id: str, run_id: str) -> dict[str, Any]:
            del thread_id, run_id
            raise RuntimeError("boom")

    result = await confirm_cancellation(
        FailingClient(),
        thread_id="t1",
        run_id="r1",
        timeout_seconds=1.0,
    )
    assert result.confirmed is False
    assert "boom" in result.reason


@pytest.mark.parametrize("status", sorted(TERMINAL_RUN_STATUSES))
@pytest.mark.asyncio
async def test_all_terminal_statuses_confirm(status: str) -> None:
    client = StubRunClient([status])
    result = await confirm_cancellation(
        client,
        thread_id="t1",
        run_id="r1",
        timeout_seconds=1.0,
    )
    assert result.confirmed is True
    assert result.run_status == status


@pytest.mark.asyncio
async def test_thread_status_alone_is_not_polled_as_proof() -> None:
    """A run stuck in a non-terminal status must never confirm, even
    after many polls — regression for issue #2272."""
    client = StubRunClient(["running"])
    result = await confirm_cancellation(
        client,
        thread_id="t1",
        run_id="r1",
        timeout_seconds=0.1,
        poll_interval_seconds=0.01,
    )
    assert result.confirmed is False
    assert client.calls > 1