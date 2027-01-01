"""Keep 2.2.x cancel delivery alive and refuse unconfirmed leftover stops.

The shipped in-memory runtime drops cancel messages after a 240s idle
wait. Sync nodes also keep running on executor threads after the asyncio
wrapper is cancelled. This module patches those paths in-process.

Leftover sync work is observed with run-scoped completion tokens. The
runtime cannot stop that work without injecting exceptions into a
reusable thread, so cancel and timeout stay unconfirmed while leftover
tokens remain live.
"""

from __future__ import annotations

import asyncio
import logging
import math
import os
import sys
import threading
from collections.abc import Callable
from contextvars import ContextVar
from typing import Any
from uuid import UUID

from starlette.responses import Response

logger = logging.getLogger(__name__)

_CURRENT_RUN: ContextVar[str | None] = ContextVar("decepticon_cancel_run_id", default=None)
_RUN_TOKENS: dict[str, set[LeftoverToken]] = {}
_TOKENS_LOCK = threading.Lock()
_DEFERRED_STATUS: dict[str, tuple[Any, ...]] = {}
_WATCHERS: dict[str, asyncio.Task[None]] = {}
_LISTENER_PATCHED = False
_WORKER_PATCHED = False
_STATUS_PATCHED = False
_CANCEL_PATCHED = False
_ORIGINAL_LISTENER: Callable[..., Any] | None = None
_ORIGINAL_WORKER: Callable[..., Any] | None = None
_ORIGINAL_SET_JOINT_STATUS: Callable[..., Any] | None = None
_ORIGINAL_CANCEL_RUN: Callable[..., Any] | None = None
_EXECUTOR_ORIGINALS: dict[Callable[..., Any], Callable[..., Any]] = {}

_TERMINAL_STOP_STATUSES = frozenset({"timeout", "rollback", "interrupted"})
_DEFAULT_CONFIRM_SECS = 2.0


class LeftoverToken:
    """Run-scoped completion flag for one executor call. Not a thread ID."""

    def __init__(self) -> None:
        self._done = threading.Event()

    @property
    def done(self) -> bool:
        return self._done.is_set()

    def mark_done(self) -> None:
        self._done.set()


class RuntimeCancelPatchError(RuntimeError):
    """Raised when a patched runtime entry point is used before install."""


def confirm_timeout_secs() -> float:
    raw = os.environ.get("DECEPTICON_CANCEL_CONFIRM_SECS")
    if raw is None or raw == "":
        return _DEFAULT_CONFIRM_SECS
    try:
        value = float(raw)
    except ValueError:
        logger.warning("invalid DECEPTICON_CANCEL_CONFIRM_SECS %r; using default", raw)
        return _DEFAULT_CONFIRM_SECS
    if not math.isfinite(value) or value <= 0:
        return _DEFAULT_CONFIRM_SECS
    return value


def install() -> None:
    """Patch the loaded 2.2.x runtime. Missing server modules are skipped."""
    _patch_listener()
    _patch_worker()
    _patch_joint_status()
    _patch_cancel_route()
    _ensure_executor_patches()
    if _LISTENER_PATCHED or _WORKER_PATCHED:
        logger.debug("installed 2.2.x runtime cancel patches")


def register_token(run_id: str, token: LeftoverToken) -> None:
    with _TOKENS_LOCK:
        _RUN_TOKENS.setdefault(run_id, set()).add(token)


def unregister_token(run_id: str, token: LeftoverToken) -> None:
    with _TOKENS_LOCK:
        tokens = _RUN_TOKENS.get(run_id)
        if tokens is None:
            return
        tokens.discard(token)
        if not tokens:
            del _RUN_TOKENS[run_id]


def leftover_running(run_id: str) -> bool:
    with _TOKENS_LOCK:
        tokens = _RUN_TOKENS.get(run_id, ())
        return any(not token.done for token in tokens)


async def confirm_run_stopped(run_id: str, timeout: float | None = None) -> bool:
    """Wait until this run's leftover tokens finish, or the deadline expires."""
    limit = confirm_timeout_secs() if timeout is None else timeout
    loop = asyncio.get_running_loop()
    deadline = loop.time() + limit
    while leftover_running(run_id):
        remaining = deadline - loop.time()
        if remaining <= 0:
            return False
        await asyncio.sleep(min(0.05, remaining))
    return True


def _patch_listener() -> None:
    global _LISTENER_PATCHED, _ORIGINAL_LISTENER
    if _LISTENER_PATCHED:
        return
    try:
        import langgraph_runtime_inmem.ops as ops
    except (ImportError, KeyError, ValueError):
        return
    _ORIGINAL_LISTENER = ops.listen_for_cancellation
    ops.listen_for_cancellation = _listen_for_cancellation
    _rebind_attr(ops, "listen_for_cancellation", _ORIGINAL_LISTENER, _listen_for_cancellation)
    _LISTENER_PATCHED = True


def _patch_worker() -> None:
    global _WORKER_PATCHED, _ORIGINAL_WORKER
    if _WORKER_PATCHED:
        return
    try:
        import langgraph_api.worker as worker_mod
    except (ImportError, KeyError, ValueError):
        return
    _ORIGINAL_WORKER = worker_mod.worker
    worker_mod.worker = _worker_with_run_scope
    _rebind_attr(worker_mod, "worker", _ORIGINAL_WORKER, _worker_with_run_scope)
    _WORKER_PATCHED = True


def _patch_joint_status() -> None:
    global _STATUS_PATCHED, _ORIGINAL_SET_JOINT_STATUS
    if _STATUS_PATCHED:
        return
    try:
        from langgraph_runtime_inmem.ops import Threads
    except (ImportError, KeyError, ValueError):
        return
    _ORIGINAL_SET_JOINT_STATUS = Threads.set_joint_status
    Threads.set_joint_status = _set_joint_status_fail_closed
    try:
        import langgraph_api.worker as worker_mod
    except (ImportError, KeyError, ValueError):
        worker_mod = None
    if worker_mod is not None:
        worker_mod.Threads.set_joint_status = _set_joint_status_fail_closed
    _STATUS_PATCHED = True


def _patch_cancel_route() -> None:
    global _CANCEL_PATCHED, _ORIGINAL_CANCEL_RUN
    if _CANCEL_PATCHED:
        return
    try:
        import langgraph_api.api.runs as runs_api
        from langgraph_api.route import api_request_response
    except (ImportError, KeyError, ValueError):
        return
    _ORIGINAL_CANCEL_RUN = runs_api.cancel_run
    runs_api.cancel_run = _cancel_run_fail_closed
    _replace_cancel_route(runs_api.runs_routes, api_request_response)
    api_mod = sys.modules.get("langgraph_api.api")
    if api_mod is not None:
        protected = getattr(api_mod, "protected_routes", None)
        if isinstance(protected, list):
            _replace_cancel_route(protected, api_request_response)
    _CANCEL_PATCHED = True


def _replace_cancel_route(routes: list[Any], api_request_response: Callable[..., Any]) -> None:
    for route in routes:
        if getattr(route, "path", None) != "/threads/{thread_id}/runs/{run_id}/cancel":
            continue
        route.endpoint = _cancel_run_fail_closed
        route.app = api_request_response(_cancel_run_fail_closed)


def _rebind_attr(
    module: object,
    attr: str,
    original: Callable[..., Any],
    replacement: Callable[..., Any],
) -> None:
    for loaded in list(sys.modules.values()):
        if loaded is None or loaded is module:
            continue
        namespace = getattr(loaded, "__dict__", None)
        if isinstance(namespace, dict) and namespace.get(attr) is original:
            setattr(loaded, attr, replacement)


async def _listen_for_cancellation(
    queue: asyncio.Queue[Any],
    run_id: UUID,
    thread_id: UUID | None,
    done: Any,
) -> None:
    """Keep waiting for cancel until the run finishes.

    The stock 0.36.9 listener returns on the first idle timeout, so a
    later rollback never sets ``done``.
    """
    from langgraph_api.errors import UserInterrupt, UserRollback
    from langgraph_runtime_inmem.inmem_stream import get_stream_manager

    stream_manager = get_stream_manager()

    def _handle_control_message(message: Any) -> bool:
        reason = message.reason
        if message.data == b"rollback":
            done.set(UserRollback(reason) if reason else UserRollback())
        elif message.data == b"interrupt":
            done.set(UserInterrupt(reason) if reason else UserInterrupt())
        elif message.data == b"done":
            done.set()
            return True
        return False

    if control_key := stream_manager.get_control_key(run_id, thread_id):
        _handle_control_message(control_key)

    while not done.is_set():
        try:
            message = await asyncio.wait_for(queue.get(), timeout=240)
        except TimeoutError:
            continue
        if _handle_control_message(message):
            break


async def _worker_with_run_scope(
    run: Any,
    attempt: int,
    main_loop: asyncio.AbstractEventLoop,
    *,
    encryption_context: dict[str, Any] | None = None,
) -> Any:
    if _ORIGINAL_WORKER is None:
        raise RuntimeCancelPatchError("runtime cancel patches are not installed")
    _ensure_executor_patches()
    run_id = str(run["run_id"])
    token = _CURRENT_RUN.set(run_id)
    try:
        return await _ORIGINAL_WORKER(
            run,
            attempt,
            main_loop,
            encryption_context=encryption_context,
        )
    finally:
        _CURRENT_RUN.reset(token)


def _ensure_executor_patches() -> None:
    originals: list[Callable[..., Any]] = []
    try:
        from langchain_core.runnables.config import run_in_executor as langchain_exec

        originals.append(langchain_exec)
    except ImportError:
        pass
    try:
        from langgraph_api.utils.config import run_in_executor as api_exec

        originals.append(api_exec)
    except (ImportError, KeyError, ValueError):
        pass
    try:
        from langgraph.pregel._call import run_in_executor as pregel_exec

        originals.append(pregel_exec)
    except ImportError:
        pass

    for current in originals:
        source = _EXECUTOR_ORIGINALS.get(current, current)
        wrapped = next(
            (
                candidate
                for candidate, original in _EXECUTOR_ORIGINALS.items()
                if original is source
            ),
            None,
        )
        if wrapped is None:
            wrapped = _wrap_run_in_executor(source)
            _EXECUTOR_ORIGINALS[wrapped] = source
        _replace_executor(source, wrapped)


def _replace_executor(original: Callable[..., Any], wrapped: Callable[..., Any]) -> None:
    for loaded in list(sys.modules.values()):
        if loaded is None:
            continue
        namespace = getattr(loaded, "__dict__", None)
        if isinstance(namespace, dict) and namespace.get("run_in_executor") is original:
            setattr(loaded, "run_in_executor", wrapped)


def _wrap_run_in_executor(original: Callable[..., Any]) -> Callable[..., Any]:
    async def run_in_executor(
        executor_or_config: Any,
        func: Callable[..., Any],
        *args: Any,
        **kwargs: Any,
    ) -> Any:
        _ensure_executor_patches()
        run_id = _CURRENT_RUN.get()
        if run_id is None:
            return await original(executor_or_config, func, *args, **kwargs)

        def tracked(*tracked_args: Any, **tracked_kwargs: Any) -> Any:
            leftover = LeftoverToken()
            register_token(run_id, leftover)
            try:
                return func(*tracked_args, **tracked_kwargs)
            finally:
                leftover.mark_done()
                unregister_token(run_id, leftover)

        return await original(executor_or_config, tracked, *args, **kwargs)

    return run_in_executor


async def _set_joint_status_fail_closed(
    conn: Any,
    thread_id: Any,
    run_id: Any,
    run_status: str,
    graph_id: str,
    checkpoint: Any = None,
    exception: BaseException | None = None,
) -> None:
    if _ORIGINAL_SET_JOINT_STATUS is None:
        raise RuntimeCancelPatchError("runtime cancel patches are not installed")
    run_key = str(run_id)
    if run_status in _TERMINAL_STOP_STATUSES and leftover_running(run_key):
        _DEFERRED_STATUS[run_key] = (
            thread_id,
            run_id,
            run_status,
            graph_id,
            checkpoint,
            exception,
        )
        _ensure_watcher(run_key)
        logger.info(
            "leaving run %s unconfirmed; leftover work is still running after %s",
            run_key,
            run_status,
        )
        return
    await _ORIGINAL_SET_JOINT_STATUS(
        conn,
        thread_id,
        run_id,
        run_status,
        graph_id,
        checkpoint,
        exception,
    )


def _ensure_watcher(run_id: str) -> None:
    existing = _WATCHERS.get(run_id)
    if existing is not None and not existing.done():
        return
    _WATCHERS[run_id] = asyncio.create_task(
        _apply_deferred_status_when_stopped(run_id),
        name=f"decepticon-cancel-watch-{run_id}",
    )


async def _apply_deferred_status_when_stopped(run_id: str) -> None:
    while leftover_running(run_id):
        await asyncio.sleep(0.05)
    deferred = _DEFERRED_STATUS.pop(run_id, None)
    _WATCHERS.pop(run_id, None)
    if deferred is None or _ORIGINAL_SET_JOINT_STATUS is None:
        return
    thread_id, stored_run_id, run_status, graph_id, checkpoint, exception = deferred
    from langgraph_runtime.database import connect

    async with connect() as conn:
        await _ORIGINAL_SET_JOINT_STATUS(
            conn,
            thread_id,
            stored_run_id,
            run_status,
            graph_id,
            checkpoint,
            exception,
        )


async def _cancel_run_fail_closed(request: Any) -> Response:
    if _ORIGINAL_CANCEL_RUN is None:
        raise RuntimeCancelPatchError("runtime cancel patches are not installed")
    wait_str = request.query_params.get("wait", "false")
    wait = wait_str.lower() in {"true", "yes", "1"}
    if not wait:
        return await _ORIGINAL_CANCEL_RUN(request)

    thread_id = request.path_params["thread_id"]
    run_id = request.path_params["run_id"]
    from langgraph_api.utils import validate_uuid

    thread_id = str(validate_uuid(thread_id, "Invalid thread ID: must be a UUID"))
    run_id = str(validate_uuid(run_id, "Invalid run ID: must be a UUID"))
    action_str = request.query_params.get("action", "interrupt")
    action = action_str if action_str in {"interrupt", "rollback"} else "interrupt"

    from langgraph_runtime.database import connect
    from langgraph_runtime.ops import Runs

    sub = await Runs.Stream.subscribe(run_id, thread_id)
    loop = asyncio.get_running_loop()
    deadline = loop.time() + confirm_timeout_secs()
    try:
        async with connect() as conn:
            await Runs.cancel(
                conn,
                [run_id],
                action=action,
                thread_id=thread_id,
                reason=f"{action} requested via POST /threads/{{thread_id}}/runs/{{run_id}}/cancel",
            )
        remaining = deadline - loop.time()
        if remaining <= 0:
            return Response(status_code=202)
        try:
            await asyncio.wait_for(
                _drain_run_stream(run_id, thread_id, sub),
                timeout=remaining,
            )
        except TimeoutError:
            return Response(status_code=202)
    finally:
        await sub.__aexit__(None, None, None)

    remaining = deadline - loop.time()
    if remaining <= 0:
        return Response(status_code=202)
    if await confirm_run_stopped(str(run_id), timeout=remaining):
        return Response(status_code=200)
    return Response(status_code=202)


async def _drain_run_stream(run_id: Any, thread_id: Any, sub: Any) -> None:
    from langgraph_runtime.ops import Runs

    async for _mode, _chunk, _meta in Runs.Stream.join(
        run_id,
        stream_channel=sub,
        thread_id=thread_id,
    ):
        pass
