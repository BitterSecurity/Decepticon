"""Regression tests for id-less tool calls (issue #1321).

A streamed OpenAI-compatible response can assemble an ``AIMessage`` whose
``tool_calls`` carry ``id=None``. ``ToolMessage.tool_call_id`` must be a
string, so the 2.2.x ``patch-tool-calls`` slot has to give that call an
id before tool execution. These tests pin that slot behavior.
"""

from __future__ import annotations

from typing import Annotated, Any, Self

import pytest
from langchain.agents import create_agent
from langchain_core.language_models.fake_chat_models import GenericFakeChatModel
from langchain_core.messages import AIMessage, AIMessageChunk, ToolMessage
from langchain_core.tools import tool
from langchain_core.tools.base import InjectedToolCallId
from langgraph.types import Command
from pydantic import ValidationError

from decepticon.agents.middleware_slots import _make_patch_tool_calls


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
