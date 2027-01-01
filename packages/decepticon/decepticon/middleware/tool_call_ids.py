"""Tolerance for tool calls that arrive without an ``id`` (issue #1321).

Some OpenAI-compatible gateways omit the tool-call ``id`` in streaming
deltas (or send it only in a later chunk), so the merged ``AIMessage``
can carry ``tool_calls`` entries whose ``id`` is ``None``. That is valid
per the LangChain ``ToolCall`` spec (``id: str | None``), but downstream
construction of the matching ``ToolMessage`` requires a string id and
crashes the run with a pydantic validation error.

This middleware extends deepagents' ``PatchToolCallsMiddleware`` (the
existing ``patch-tool-calls`` slot) to synthesize an id for id-less tool
calls before they can reach tool execution:

* ``wrap_model_call`` / ``awrap_model_call`` — sanitize the fresh model
  response so tool execution in the same turn sees string ids.
* ``before_agent`` / ``abefore_agent`` — sanitize resumed history, then
  delegate to the upstream dangling-call patcher unchanged.

Calls that already have ids pass through untouched (same objects), so
well-formed providers see no behavior change.
"""

from __future__ import annotations

import logging
import uuid
from typing import Any, override

from deepagents.middleware.patch_tool_calls import PatchToolCallsMiddleware
from langchain_core.messages import AIMessage, AnyMessage, RemoveMessage
from langgraph.graph.message import REMOVE_ALL_MESSAGES

logger = logging.getLogger(__name__)


def _synthetic_tool_call_id() -> str:
    return f"call_{uuid.uuid4().hex[:24]}"


def sanitize_tool_call_ids(
    messages: list[AnyMessage],
) -> tuple[list[AnyMessage], bool]:
    """Return ``(messages, changed)`` with synthetic ids for id-less calls.

    Only ``AIMessage.tool_calls`` entries missing an ``id`` are touched;
    each such call gets a fresh synthetic id and a warning is logged.
    Messages without id-less calls are returned as the same objects.
    """
    changed = False
    sanitized: list[AnyMessage] = []
    for msg in messages:
        if not isinstance(msg, AIMessage) or not msg.tool_calls:
            sanitized.append(msg)
            continue
        if all(tc.get("id") for tc in msg.tool_calls):
            sanitized.append(msg)
            continue
        new_tool_calls: list[dict[str, Any]] = []
        for tc in msg.tool_calls:
            if tc.get("id"):
                new_tool_calls.append(tc)
                continue
            synthetic = _synthetic_tool_call_id()
            logger.warning(
                "tool call %r arrived without an id; assigning synthetic "
                "id %s so its ToolMessage can be constructed",
                tc.get("name"),
                synthetic,
            )
            new_tool_calls.append({**tc, "id": synthetic})
        sanitized.append(msg.model_copy(update={"tool_calls": new_tool_calls}))
        changed = True
    return sanitized, changed


def _sanitize_response(response: Any) -> Any:
    """Sanitize tool-call ids inside a ``wrap_model_call`` response.

    Handles the response shapes ``create_agent`` may return: a bare
    ``AIMessage``, a ``ModelResponse`` (``.result`` messages), and an
    ``ExtendedModelResponse`` (``.model_response.result``).
    """
    if isinstance(response, AIMessage):
        sanitized, changed = sanitize_tool_call_ids([response])
        return sanitized[0] if changed else response
    result = getattr(response, "result", None)
    if isinstance(result, AIMessage):
        sanitized, changed = sanitize_tool_call_ids([result])
        if changed:
            response.result = sanitized[0]
    elif isinstance(result, list):
        sanitized, changed = sanitize_tool_call_ids(list(result))
        if changed:
            response.result = sanitized
    model_response = getattr(response, "model_response", None)
    if model_response is not None and model_response is not response:
        _sanitize_response(model_response)
    return response


class ToolCallIdSanitizingMiddleware(PatchToolCallsMiddleware):
    """``PatchToolCallsMiddleware`` plus id synthesis for id-less calls."""

    @override
    def before_agent(self, state: Any, runtime: Any) -> dict[str, Any] | None:
        messages = list(state.get("messages") or []) if hasattr(state, "get") else []
        sanitized, changed = sanitize_tool_call_ids(messages)
        effective_state = {**state, "messages": sanitized} if changed else state
        patched = super().before_agent(effective_state, runtime)
        if patched is not None:
            return patched
        if changed:
            return {
                "messages": [RemoveMessage(id=REMOVE_ALL_MESSAGES), *sanitized],
            }
        return None

    @override
    async def abefore_agent(self, state: Any, runtime: Any) -> dict[str, Any] | None:
        return self.before_agent(state, runtime)

    @override
    def wrap_model_call(self, request: Any, handler: Any) -> Any:
        return _sanitize_response(handler(request))

    @override
    async def awrap_model_call(self, request: Any, handler: Any) -> Any:
        return _sanitize_response(await handler(request))


__all__ = ["ToolCallIdSanitizingMiddleware", "sanitize_tool_call_ids"]
