"""Accessors for LangGraph's ``ToolCallRequest`` shape.

``ToolCallRequest`` carries the model's raw call in ``tool_call`` (a dict with
``name``, ``args`` and ``id``) and the call id on ``runtime.tool_call_id``.
There is no ``tool_call_args`` or ``tool_call_id`` attribute on the request.
These helpers keep tool middlewares aligned with that structure.
"""

from __future__ import annotations

from collections.abc import Mapping
from typing import Any


def tool_call(request: Any) -> Mapping[str, Any]:
    call = getattr(request, "tool_call", None)
    return call if isinstance(call, Mapping) else {}


def tool_args(request: Any) -> dict[str, Any]:
    args = tool_call(request).get("args")
    if isinstance(args, Mapping):
        return dict(args)
    legacy = getattr(request, "tool_call_args", None)
    return dict(legacy) if isinstance(legacy, Mapping) else {}


def tool_name(request: Any) -> str:
    tool = getattr(request, "tool", None)
    name = getattr(tool, "name", "") if tool is not None else ""
    if isinstance(name, str) and name:
        return name
    call_name = tool_call(request).get("name")
    return call_name if isinstance(call_name, str) else ""


def tool_call_id(request: Any) -> str:
    call_id = tool_call(request).get("id")
    if call_id:
        return str(call_id)
    legacy = getattr(request, "tool_call_id", None)
    if legacy:
        return str(legacy)
    runtime = getattr(request, "runtime", None)
    runtime_id = getattr(runtime, "tool_call_id", None)
    return str(runtime_id) if runtime_id else ""


def override_tool_args(request: Any, args: dict[str, Any]) -> Any:
    """Return a request whose tool call carries ``args``."""
    call = tool_call(request)
    if call:
        return request.override(tool_call={**call, "args": args})
    return request.override(tool_call_args=args)
