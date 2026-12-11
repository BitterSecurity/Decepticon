"""Regression tests for id-less tool calls (issue #1321).

Gateways that omit the tool-call ``id`` in streaming deltas produce a
merged ``AIMessage`` whose ``tool_calls`` carry ``id=None``. Constructing
the matching ``ToolMessage`` then fails pydantic validation
(``tool_call_id`` must be a string) and kills the run. The
``patch-tool-calls`` slot middleware must synthesize ids before tool
execution, while leaving well-formed calls untouched.
"""

from __future__ import annotations

from types import SimpleNamespace

import pytest
from langchain_core.messages import AIMessage, HumanMessage, ToolMessage

from decepticon.middleware.tool_call_ids import (
    ToolCallIdSanitizingMiddleware,
    sanitize_tool_call_ids,
)


def _ai_with_tool_calls(*tool_calls: dict) -> AIMessage:
    return AIMessage(
        content="",
        tool_calls=list(tool_calls),
    )


def _tc(name: str, tc_id: str | None) -> dict:
    return {"name": name, "args": {}, "id": tc_id, "type": "tool_call"}


class TestSanitizeToolCallIds:
    def test_assigns_synthetic_id_to_id_less_call(self) -> None:
        msg = _ai_with_tool_calls(_tc("bash", None))
        sanitized, changed = sanitize_tool_call_ids([msg])
        assert changed is True
        new_id = sanitized[0].tool_calls[0]["id"]
        assert isinstance(new_id, str) and new_id.startswith("call_")
        # The original message is not mutated.
        assert msg.tool_calls[0]["id"] is None

    def test_preserves_existing_ids_and_objects(self) -> None:
        msg = _ai_with_tool_calls(_tc("bash", "call_real"), _tc("read_file", None))
        sanitized, changed = sanitize_tool_call_ids([msg])
        assert changed is True
        assert sanitized[0].tool_calls[0]["id"] == "call_real"
        assert sanitized[0].tool_calls[1]["id"] != None  # noqa: E711
        assert isinstance(sanitized[0].tool_calls[1]["id"], str)

    def test_no_change_when_all_ids_present(self) -> None:
        msg = _ai_with_tool_calls(_tc("bash", "call_1"))
        sanitized, changed = sanitize_tool_call_ids([msg])
        assert changed is False
        assert sanitized[0] is msg

    def test_empty_string_id_is_treated_as_missing(self) -> None:
        msg = _ai_with_tool_calls(_tc("bash", ""))
        sanitized, changed = sanitize_tool_call_ids([msg])
        assert changed is True
        assert sanitized[0].tool_calls[0]["id"]

    def test_non_ai_messages_pass_through(self) -> None:
        human = HumanMessage(content="hi")
        sanitized, changed = sanitize_tool_call_ids([human])
        assert changed is False
        assert sanitized[0] is human

    def test_synthesized_id_constructs_valid_tool_message(self) -> None:
        # The exact crash from issue #1321.
        msg = _ai_with_tool_calls(_tc("bash", None))
        sanitized, _ = sanitize_tool_call_ids([msg])
        tool_call_id = sanitized[0].tool_calls[0]["id"]
        tool_message = ToolMessage(content="ok", tool_call_id=tool_call_id)
        assert tool_message.tool_call_id == tool_call_id
        with pytest.raises(Exception):  # noqa: B017 - pydantic ValidationError
            ToolMessage(content="ok", tool_call_id=None)


class TestMiddlewareHooks:
    def test_wrap_model_call_sanitizes_model_response(self) -> None:
        middleware = ToolCallIdSanitizingMiddleware()
        ai = _ai_with_tool_calls(_tc("bash", None))
        response = SimpleNamespace(result=[ai], structured_response=None)
        out = middleware.wrap_model_call(None, lambda req: response)
        assert out.result[0].tool_calls[0]["id"] is not None

    def test_wrap_model_call_sanitizes_bare_ai_message(self) -> None:
        middleware = ToolCallIdSanitizingMiddleware()
        ai = _ai_with_tool_calls(_tc("bash", None))
        out = middleware.wrap_model_call(None, lambda req: ai)
        assert isinstance(out, AIMessage)
        assert out.tool_calls[0]["id"] is not None

    def test_wrap_model_call_leaves_valid_response_untouched(self) -> None:
        middleware = ToolCallIdSanitizingMiddleware()
        ai = _ai_with_tool_calls(_tc("bash", "call_1"))
        response = SimpleNamespace(result=[ai], structured_response=None)
        out = middleware.wrap_model_call(None, lambda req: response)
        assert out.result[0] is ai

    async def test_awrap_model_call_sanitizes(self) -> None:
        middleware = ToolCallIdSanitizingMiddleware()
        ai = _ai_with_tool_calls(_tc("bash", None))
        response = SimpleNamespace(result=[ai], structured_response=None)

        async def handler(req: object) -> object:
            return response

        out = await middleware.awrap_model_call(None, handler)
        assert out.result[0].tool_calls[0]["id"] is not None

    def test_before_agent_sanitizes_history(self) -> None:
        middleware = ToolCallIdSanitizingMiddleware()
        ai = _ai_with_tool_calls(_tc("bash", None))
        state = {"messages": [HumanMessage(content="hi"), ai]}
        update = middleware.before_agent(state, None)
        assert update is not None
        messages = update["messages"]
        # RemoveMessage(REMOVE_ALL_MESSAGES) + sanitized history.
        ai_msgs = [m for m in messages if isinstance(m, AIMessage)]
        assert ai_msgs and ai_msgs[0].tool_calls[0]["id"] is not None

    def test_before_agent_noop_when_ids_present(self) -> None:
        middleware = ToolCallIdSanitizingMiddleware()
        ai = _ai_with_tool_calls(_tc("bash", "call_1"))
        state = {"messages": [HumanMessage(content="hi"), ai]}
        assert middleware.before_agent(state, None) is None
