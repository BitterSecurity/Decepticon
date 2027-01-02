"""Termination-verified cancellation for engagement runs.

A cancellation request being *accepted* is not the same as background
execution having *stopped*. The bundled LangGraph runtime (cf.
langchain-ai/langgraph#9555) can flip the thread status while model and
tool activity is still in flight, so this module refuses to report
success until the run itself reaches a terminal status.

Callers should treat ``confirmed=False`` as "cancellation pending /
unconfirmed" and surface that to the operator instead of success.
"""

from __future__ import annotations

import asyncio
import logging
import time
from dataclasses import dataclass
from typing import Any

log = logging.getLogger(__name__)


TERMINAL_RUN_STATUSES: frozenset[str] = frozenset(
    {"success", "error", "cancelled", "timeout"}
)
"""Run statuses that prove background execution has ceased."""

DEFAULT_POLL_INTERVAL_SECONDS: float = 0.25
DEFAULT_CONFIRM_TIMEOUT_SECONDS: float = 30.0


@dataclass(frozen=True)
class CancellationResult:
    """Outcome of a termination-verified cancellation."""

    confirmed: bool
    run_status: str | None
    elapsed_seconds: float
    reason: str

    @property
    def pending(self) -> bool:
        """True when the cancellation was requested but not yet proven."""
        return not self.confirmed


async def confirm_cancellation(
    client: Any,
    *,
    thread_id: str,
    run_id: str,
    timeout_seconds: float = DEFAULT_CONFIRM_TIMEOUT_SECONDS,
    poll_interval_seconds: float = DEFAULT_POLL_INTERVAL_SECONDS,
) -> CancellationResult:
    """Wait until ``run_id`` on ``thread_id`` reaches a terminal status.

    Success is reported only after the run itself is terminal — a thread
    status change alone is never treated as proof that activity ceased.
    If the run is still non-terminal when ``timeout_seconds`` elapses,
    the result is reported as pending/unconfirmed rather than success.
    """
    started = time.monotonic()
    deadline = started + timeout_seconds
    last_status: str | None = None

    while True:
        try:
            run = await client.runs.get(thread_id, run_id)
        except Exception as exc:  # noqa: BLE001 - surfaced as unconfirmed
            log.warning("cancellation: run lookup failed: %r", exc)
            return CancellationResult(
                confirmed=False,
                run_status=last_status,
                elapsed_seconds=time.monotonic() - started,
                reason=f"run lookup failed: {exc!r}",
            )

        last_status = str(run.get("status")) if isinstance(run, dict) else None
        if last_status in TERMINAL_RUN_STATUSES:
            elapsed = time.monotonic() - started
            log.info(
                "cancellation: run %s terminal (%s) after %.2fs",
                run_id,
                last_status,
                elapsed,
            )
            return CancellationResult(
                confirmed=True,
                run_status=last_status,
                elapsed_seconds=elapsed,
                reason="run reached terminal status",
            )

        if time.monotonic() >= deadline:
            elapsed = time.monotonic() - started
            log.warning(
                "cancellation: run %s still %r after %.2fs; reporting pending",
                run_id,
                last_status,
                elapsed,
            )
            return CancellationResult(
                confirmed=False,
                run_status=last_status,
                elapsed_seconds=elapsed,
                reason="run did not reach a terminal status before timeout",
            )

        await asyncio.sleep(max(0.01, poll_interval_seconds))