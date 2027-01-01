"""Regression tests for id-less tool calls (issue #1321).

A streamed OpenAI-compatible response can assemble an ``AIMessage`` whose
``tool_calls`` carry ``id=None``. ``ToolMessage.tool_call_id`` must be a
string, so the 2.2.x ``patch-tool-calls`` slot has to give that call an
id before tool execution. These tests pin that slot behavior.
"""

from __future__ import annotations

from types import SimpleNamespace
from typing import Annotated, Any, Self

import pytest
from langchain.agents import create_agent
from langchain_core.language_models.fake_chat_models import GenericFakeChatModel
from langchain_core.messages import AIMessage, AIMessageChunk, HumanMessage, ToolMessage
from langchain_core.tools import tool
from langchain_core.tools.base import InjectedToolCallId
from langgraph.types import Command
from pydantic import ValidationError

from decepticon.agents.middleware_slots import _make_patch_tool_calls
from decepticon.middleware.tool_call_ids import (
    ToolCallIdSanitizingMiddleware,
    sanitize_tool_call_ids,
)


class FakeToolModel(GenericFakeChatModel):
    def bind_tools(self, tools: Any, **kwargs: Any) -> Self:
        return self


@tool
def echo(text: str) -> str:
    """Echo text uppercased."""
    return text.upper()


@tool
def echo_with_injected_id(
    text: str, tool_call_id: Annotated[str, InjectedToolCallId]
) -> Command[Any]:
    """Return a ToolMessage the way OPPLAN tools do."""
    return Command(
        update={"messages": [ToolMessage(content=text.upper(), tool_call_id=tool_call_id)]}
    )


def _id_less_model(tool_name: str) -> FakeToolModel:
    return FakeToolModel(
        messages=iter(
            [
                AIMessage(
                    content="",
                    tool_calls=[
                        {
                            "name": tool_name,
                            "args": {"text": "hi"},
                            "id": None,
                            "type": "tool_call",
                        }
                    ],
                ),
                AIMessage(content="done"),
            ]
        )
    )


def test_tool_message_rejects_none_tool_call_id() -> None:
    with pytest.raises(ValidationError, match="tool_call_id"):
        ToolMessage(content="ok", tool_call_id=None)


def test_stream_assembly_keeps_none_id_when_every_chunk_omits_it() -> None:
    first = AIMessageChunk(
        content="",
        tool_call_chunks=[
            {
                "name": "echo",
                "args": '{"text":',
                "id": None,
                "index": 0,
                "type": "tool_call_chunk",
            }
        ],
    )
    rest = AIMessageChunk(
        content="",
        tool_call_chunks=[
            {
                "name": None,
                "args": '"hi"}',
                "id": None,
                "index": 0,
                "type": "tool_call_chunk",
            }
        ],
    )
    merged = first + rest
    assert merged.tool_calls[0]["id"] is None
    assert merged.tool_calls[0]["args"] == {"text": "hi"}


def test_patch_tool_calls_slot_completes_id_less_tool_call() -> None:
    agent = create_agent(
        _id_less_model("echo"),
        tools=[echo],
        middleware=[_make_patch_tool_calls()],
    )
    result = agent.invoke({"messages": [{"role": "user", "content": "say hi"}]})
    tool_messages = [m for m in result["messages"] if isinstance(m, ToolMessage)]
    assert len(tool_messages) == 1
    assert isinstance(tool_messages[0].tool_call_id, str)
    assert tool_messages[0].tool_call_id
    assert tool_messages[0].content == "HI"
    assert result["messages"][-1].content == "done"


def test_patch_tool_calls_slot_completes_injected_id_tool_call() -> None:
    agent = create_agent(
        _id_less_model("echo_with_injected_id"),
        tools=[echo_with_injected_id],
        middleware=[_make_patch_tool_calls()],
    )
    result = agent.invoke({"messages": [{"role": "user", "content": "say hi"}]})
    tool_messages = [m for m in result["messages"] if isinstance(m, ToolMessage)]
    assert len(tool_messages) == 1
    assert isinstance(tool_messages[0].tool_call_id, str)
    assert tool_messages[0].tool_call_id
    assert tool_messages[0].content == "HI"


def _ai_with_tool_calls(*tool_calls: dict[str, Any]) -> AIMessage:
    return AIMessage(content="", tool_calls=list(tool_calls))


def _tc(name: str, tc_id: str | None) -> dict[str, Any]:
    return {"name": name, "args": {}, "id": tc_id, "type": "tool_call"}


def test_slot_factory_returns_id_sanitizer() -> None:
    assert isinstance(_make_patch_tool_calls(), ToolCallIdSanitizingMiddleware)


def test_sanitize_assigns_synthetic_id_to_id_less_call() -> None:
    msg = _ai_with_tool_calls(_tc("bash", None))
    sanitized, changed = sanitize_tool_call_ids([msg])
    assert changed is True
    new_id = sanitized[0].tool_calls[0]["id"]
    assert isinstance(new_id, str) and new_id.startswith("call_")
    assert msg.tool_calls[0]["id"] is None


def test_sanitize_preserves_existing_ids() -> None:
    msg = _ai_with_tool_calls(_tc("bash", "call_real"), _tc("read_file", None))
    sanitized, changed = sanitize_tool_call_ids([msg])
    assert changed is True
    assert sanitized[0].tool_calls[0]["id"] == "call_real"
    assert isinstance(sanitized[0].tool_calls[1]["id"], str)


def test_sanitize_leaves_complete_ids_untouched() -> None:
    msg = _ai_with_tool_calls(_tc("bash", "call_1"))
    sanitized, changed = sanitize_tool_call_ids([msg])
    assert changed is False
    assert sanitized[0] is msg


def test_sanitize_treats_empty_string_id_as_missing() -> None:
    msg = _ai_with_tool_calls(_tc("bash", ""))
    sanitized, changed = sanitize_tool_call_ids([msg])
    assert changed is True
    assert sanitized[0].tool_calls[0]["id"]


def test_wrap_model_call_sanitizes_model_response() -> None:
    middleware = ToolCallIdSanitizingMiddleware()
    ai = _ai_with_tool_calls(_tc("bash", None))
    response = SimpleNamespace(result=[ai], structured_response=None)
    out = middleware.wrap_model_call(None, lambda req: response)
    assert out.result[0].tool_calls[0]["id"] is not None


def test_before_agent_still_patches_dangling_valid_id_call() -> None:
    middleware = ToolCallIdSanitizingMiddleware()
    ai = _ai_with_tool_calls(_tc("bash", "call_1"))
    state = {"messages": [HumanMessage(content="hi"), ai]}
    update = middleware.before_agent(state, None)
    assert update is not None
    patched = [m for m in update["messages"] if isinstance(m, ToolMessage)]
    assert patched and patched[0].tool_call_id == "call_1"
    assert patched[0].status == "error"


def test_delta_assembly_preserves_id_from_first_chunk() -> None:
    first = AIMessageChunk(
        content="",
        tool_call_chunks=[
            {"name": "bash", "args": "", "id": "call_1", "index": 0, "type": "tool_call_chunk"},
        ],
    )
    rest = AIMessageChunk(
        content="",
        tool_call_chunks=[
            {
                "name": None,
                "args": '{"command": "echo hi"}',
                "id": None,
                "index": 0,
                "type": "tool_call_chunk",
            },
        ],
    )
    merged = first + rest
    assert merged.tool_calls[0]["id"] == "call_1"
    assert merged.tool_calls[0]["args"] == {"command": "echo hi"}


def test_parallel_id_less_replay_keeps_pairing() -> None:
    model = FakeToolModel(
        messages=iter(
            [
                AIMessage(
                    content="",
                    tool_calls=[
                        {
                            "name": "echo",
                            "args": {"text": "one"},
                            "id": "call_real",
                            "type": "tool_call",
                        },
                        {
                            "name": "echo",
                            "args": {"text": "two"},
                            "id": None,
                            "type": "tool_call",
                        },
                    ],
                ),
                AIMessage(content="done"),
            ]
        )
    )
    agent = create_agent(
        model,
        tools=[echo],
        middleware=[_make_patch_tool_calls()],
    )
    result = agent.invoke({"messages": [{"role": "user", "content": "say hi"}]})
    ai = next(m for m in result["messages"] if isinstance(m, AIMessage) and m.tool_calls)
    tool_messages = [m for m in result["messages"] if isinstance(m, ToolMessage)]
    assert ai.tool_calls[0]["id"] == "call_real"
    generated_id = ai.tool_calls[1]["id"]
    assert isinstance(generated_id, str) and generated_id.startswith("call_")
    assert {m.tool_call_id for m in tool_messages} == {"call_real", generated_id}
    assert [m.content for m in tool_messages] == ["ONE", "TWO"]
