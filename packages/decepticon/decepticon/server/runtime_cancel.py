"""Stop 2.2.x LangGraph work after cancel, timeout, or worker exit.

The shipped in-memory runtime drops cancel messages after a 240s idle
wait, and sync nodes keep running on executor threads after the asyncio
wrapper is cancelled. This module patches those two paths in-process.
"""

from __future__ import annotations

import asyncio
import ctypes
import logging
import sys
import threading
from collections.abc import Callable
from contextvars import ContextVar
from typing import Any
from uuid import UUID

logger = logging.getLogger(__name__)

_CURRENT_RUN: ContextVar[str | None] = ContextVar("decepticon_cancel_run_id", default=None)
_RUN_THREADS: dict[str, set[int]] = {}
_THREADS_LOCK = threading.Lock()
_LISTENER_PATCHED = False
_WORKER_PATCHED = False
_ORIGINAL_LISTENER: Callable[..., Any] | None = None
_ORIGINAL_WORKER: Callable[..., Any] | None = None
_EXECUTOR_ORIGINALS: dict[Callable[..., Any], Callable[..., Any]] = {}

_SET_ASYNC_EXC = ctypes.pythonapi.PyThreadState_SetAsyncExc
_SET_ASYNC_EXC.argtypes = [ctypes.c_ulong, ctypes.py_object]
_SET_ASYNC_EXC.restype = ctypes.c_int


class LeftoverNodeStopped(BaseException):
    """Raised in a sync node thread after cancel, timeout, or worker exit."""


class RuntimeCancelPatchError(RuntimeError):
    """Raised when a run starts before the worker patch is installed."""


def install() -> None:
    """Patch the loaded 2.2.x runtime. Missing server modules are skipped."""
    _patch_listener()
    _patch_worker()
    _ensure_executor_patches()
    if _LISTENER_PATCHED or _WORKER_PATCHED:
        logger.debug("installed 2.2.x runtime cancel patches")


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
    worker_mod.worker = _worker_with_thread_stop
    _rebind_attr(worker_mod, "worker", _ORIGINAL_WORKER, _worker_with_thread_stop)
    _WORKER_PATCHED = True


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


async def _worker_with_thread_stop(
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
        try:
            await _stop_run_work(run_id)
            _flush_runtime_persistence()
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


def _wrap_run_in_executor(
    original: Callable[..., Any],
) -> Callable[..., Any]:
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
            ident = threading.get_ident()
            _register(run_id, ident)
            try:
                return func(*tracked_args, **tracked_kwargs)
            finally:
                _unregister(run_id, ident)

        return await original(executor_or_config, tracked, *args, **kwargs)

    return run_in_executor


def _register(run_id: str, ident: int) -> None:
    with _THREADS_LOCK:
        _RUN_THREADS.setdefault(run_id, set()).add(ident)


def _unregister(run_id: str, ident: int) -> None:
    with _THREADS_LOCK:
        threads = _RUN_THREADS.get(run_id)
        if threads is None:
            return
        threads.discard(ident)
        if not threads:
            del _RUN_THREADS[run_id]


def _live_threads(run_id: str) -> set[int]:
    with _THREADS_LOCK:
        return set(_RUN_THREADS.get(run_id, ()))


def _raise_in_thread(ident: int) -> None:
    result = _SET_ASYNC_EXC(ident, ctypes.py_object(LeftoverNodeStopped))
    if result > 1:
        _SET_ASYNC_EXC(ident, ctypes.py_object(None))


async def _stop_run_work(run_id: str) -> None:
    while True:
        idents = _live_threads(run_id)
        if not idents:
            return
        for ident in idents:
            _raise_in_thread(ident)
        await asyncio.sleep(0.01)


def _flush_runtime_persistence() -> None:
    """Write rollback/timeout state before a crash can revive the run.

    The in-memory dev runtime flushes every 10s. A SIGKILL inside that
    window reloads the pre-cancel run and resumes the counter.
    """
    try:
        from langgraph_runtime_inmem import _persistence
    except ImportError:
        return
    stores = getattr(_persistence, "_stores", {})
    for store_ref in list(stores.values()):
        store = store_ref()
        if store is not None:
            store.sync()
