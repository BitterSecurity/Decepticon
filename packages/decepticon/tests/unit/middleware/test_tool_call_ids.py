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
from typing import Annotated, Any, Self

import pytest
from langchain_core.messages import AIMessage, AIMessageChunk, HumanMessage, ToolMessage
from langchain_core.tools.base import InjectedToolCallId
from langgraph.types import Command
from pydantic import ValidationError

from decepticon.middleware.tool_call_ids import (
    ToolCallIdSanitizingMiddleware,
    repair_tool_message_pairs,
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
        assert isinstance(sanitized[0], AIMessage)
        new_id = sanitized[0].tool_calls[0]["id"]
        assert isinstance(new_id, str) and new_id.startswith("call_")
        assert msg.tool_calls[0]["id"] is None

    def test_preserves_existing_ids_and_objects(self) -> None:
        msg = _ai_with_tool_calls(_tc("bash", "call_real"), _tc("read_file", None))
        sanitized, changed = sanitize_tool_call_ids([msg])
        assert changed is True
        assert isinstance(sanitized[0], AIMessage)
        assert sanitized[0].tool_calls[0]["id"] == "call_real"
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
        assert isinstance(sanitized[0], AIMessage)
        assert sanitized[0].tool_calls[0]["id"]

    def test_non_ai_messages_pass_through(self) -> None:
        human = HumanMessage(content="hi")
        sanitized, changed = sanitize_tool_call_ids([human])
        assert changed is False
        assert sanitized[0] is human

    def test_synthesized_id_constructs_valid_tool_message(self) -> None:
        msg = _ai_with_tool_calls(_tc("bash", None))
        sanitized, _ = sanitize_tool_call_ids([msg])
        assert isinstance(sanitized[0], AIMessage)
        tool_call_id = sanitized[0].tool_calls[0]["id"]
        assert isinstance(tool_call_id, str)
        tool_message = ToolMessage(content="ok", tool_call_id=tool_call_id)
        assert tool_message.tool_call_id == tool_call_id
        with pytest.raises(ValidationError):
            ToolMessage(content="ok", tool_call_id=None)


class TestRepairToolMessagePairs:
    def test_drops_orphaned_tool_result_after_compaction(self) -> None:
        orphan = ToolMessage(content="result", tool_call_id="call_missing")
        human = HumanMessage(content="next turn")
        repaired, changed = repair_tool_message_pairs([orphan, human])
        assert changed is True
        assert repaired == [human]

    def test_keeps_valid_tool_call_pair(self) -> None:
        ai = _ai_with_tool_calls(_tc("bash", "call_1"))
        result = ToolMessage(content="ok", tool_call_id="call_1")
        human = HumanMessage(content="hi")
        repaired, changed = repair_tool_message_pairs([human, ai, result])
        assert changed is False
        assert repaired == [human, ai, result]

    def test_drops_only_orphans_and_preserves_order(self) -> None:
        human = HumanMessage(content="hi")
        ai = _ai_with_tool_calls(_tc("bash", "call_1"))
        valid = ToolMessage(content="ok", tool_call_id="call_1")
        orphan = ToolMessage(content="stale", tool_call_id="call_old")
        repaired, changed = repair_tool_message_pairs([human, ai, valid, orphan])
        assert changed is True
        assert repaired == [human, ai, valid]

    def test_wrap_model_call_repairs_request_before_handler(self) -> None:
        middleware = ToolCallIdSanitizingMiddleware()
        seen: list[list[Any]] = []

        class Request:
            def __init__(self, messages: list[Any]) -> None:
                self.messages = messages

            def override(self, *, messages: list[Any]) -> "Request":
                return Request(messages)

        human = HumanMessage(content="next")
        orphan = ToolMessage(content="stale", tool_call_id="call_old")
        request = Request([human, orphan])

        def handler(req: Request) -> AIMessage:
            seen.append(req.messages)
            return AIMessage(content="done")

        middleware.wrap_model_call(request, handler)
        assert seen == [[human]]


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
        answered = ToolMessage(content="ok", tool_call_id="call_1")
        state = {"messages": [HumanMessage(content="hi"), ai, answered]}
        assert middleware.before_agent(state, None) is None

    def test_before_agent_patches_dangling_valid_id_call(self) -> None:
        # A valid-id call with no answering ToolMessage is dangling;
        # the inherited upstream patcher must still repair it. This pins
        # the delegation so the sanitizer cannot suppress it.
        middleware = ToolCallIdSanitizingMiddleware()
        ai = _ai_with_tool_calls(_tc("bash", "call_1"))
        state = {"messages": [HumanMessage(content="hi"), ai]}
        update = middleware.before_agent(state, None)
        assert update is not None
        patched = [m for m in update["messages"] if isinstance(m, ToolMessage)]
        assert patched and patched[0].tool_call_id == "call_1"
        assert patched[0].status == "error"


class TestStreamingAssembly:
    """Distinguish a gateway-omitted id from an id lost while assembling
    streamed deltas (issue #1321), on the locked langchain-core."""

    def test_delta_assembly_preserves_id_from_first_chunk(self) -> None:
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

    def test_missing_id_replay_through_agent(self) -> None:
        from langchain.agents import create_agent
        from langchain_core.language_models.fake_chat_models import GenericFakeChatModel
        from langchain_core.tools import tool

        @tool
        def echo(text: str) -> str:
            """Echo text uppercased."""
            return text.upper()

        class FakeToolModel(GenericFakeChatModel):
            def bind_tools(self, tools: Any, **kwargs: Any) -> Self:
                return self

        model = FakeToolModel(
            messages=iter(
                [
                    AIMessage(
                        content="",
                        tool_calls=[
                            {
                                "name": "echo",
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
        agent = create_agent(
            model,
            tools=[echo],
            middleware=[ToolCallIdSanitizingMiddleware()],
        )
        result = agent.invoke({"messages": [{"role": "user", "content": "say hi"}]})
        tool_messages = [m for m in result["messages"] if isinstance(m, ToolMessage)]
        assert len(tool_messages) == 1
        assert tool_messages[0].tool_call_id.startswith("call_")
        assert tool_messages[0].content == "HI"
        assert result["messages"][-1].content == "done"

    @staticmethod
    def _chunk(name, args, cid, index=0) -> AIMessageChunk:
        return AIMessageChunk(
            content="",
            tool_call_chunks=[
                {"name": name, "args": args, "id": cid, "index": index, "type": "tool_call_chunk"},
            ],
        )

    @staticmethod
    def _merged(chunks) -> AIMessageChunk:
        merged = chunks[0]
        for chunk in chunks[1:]:
            merged = merged + chunk
        return merged

    def test_delta_assembly_preserves_id_from_last_chunk(self) -> None:
        merged = self._merged(
            [
                self._chunk("bash", '{"command":', None),
                self._chunk(None, '"echo hi"}', "call_1"),
            ]
        )
        assert merged.tool_calls[0]["id"] == "call_1"
        assert merged.tool_calls[0]["args"] == {"command": "echo hi"}

    def test_delta_assembly_preserves_id_from_middle_chunk(self) -> None:
        merged = self._merged(
            [
                self._chunk("bash", '{"command":', None),
                self._chunk(None, " ", "call_1"),
                self._chunk(None, '"echo hi"}', None),
            ]
        )
        assert merged.tool_calls[0]["id"] == "call_1"

    def test_parallel_interleaved_deltas_keep_per_index_ids(self) -> None:
        merged = self._merged(
            [
                self._chunk("bash", '{"command": "a"}', "call_A", index=0),
                self._chunk("read_file", '{"path": "x"}', None, index=1),
                self._chunk(None, "", None, index=0),
                self._chunk(None, "", None, index=1),
            ]
        )
        assert merged.tool_calls[0]["id"] == "call_A"
        assert merged.tool_calls[1]["id"] is None
        assert merged.tool_calls[1]["name"] == "read_file"

    def test_missing_id_parallel_replay_keeps_pairing(self) -> None:
        from langchain.agents import create_agent
        from langchain_core.language_models.fake_chat_models import GenericFakeChatModel
        from langchain_core.tools import tool

        @tool
        def echo(text: str) -> str:
            """Echo text uppercased."""
            return text.upper()

        class FakeToolModel(GenericFakeChatModel):
            def bind_tools(self, tools: Any, **kwargs: Any) -> Self:
                return self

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
            middleware=[ToolCallIdSanitizingMiddleware()],
        )
        result = agent.invoke({"messages": [{"role": "user", "content": "say hi"}]})
        ai = next(m for m in result["messages"] if isinstance(m, AIMessage))
        tool_messages = [m for m in result["messages"] if isinstance(m, ToolMessage)]
        assert ai.tool_calls[0]["id"] == "call_real"
        generated_id = ai.tool_calls[1]["id"]
        assert isinstance(generated_id, str) and generated_id.startswith("call_")
        assert {m.tool_call_id for m in tool_messages} == {"call_real", generated_id}
        assert [m.content for m in tool_messages] == ["ONE", "TWO"]

    def test_injected_id_tool_replay_with_and_without_sanitizer(self) -> None:
        # Opplan-style tools construct ToolMessage(tool_call_id=<injected id>)
        # themselves (tools/opplan.py); with id=None that construction (or
        # the injection layer) crashes the run. The sanitizer must make the
        # same tool succeed end-to-end.
        import pytest
        from langchain.agents import create_agent
        from langchain_core.language_models.fake_chat_models import GenericFakeChatModel
        from langchain_core.tools import tool

        @tool
        def echo2(text: str, tool_call_id: Annotated[str, InjectedToolCallId]) -> Command:
            """Echo via a Command ToolMessage, like the opplan tools."""
            return Command(
                update={"messages": [ToolMessage(content=text.upper(), tool_call_id=tool_call_id)]}
            )

        class FakeToolModel(GenericFakeChatModel):
            def bind_tools(self, tools: Any, **kwargs: Any) -> Self:
                return self

        def make_model() -> FakeToolModel:
            return FakeToolModel(
                messages=iter(
                    [
                        AIMessage(
                            content="",
                            tool_calls=[
                                {
                                    "name": "echo2",
                                    "args": {"text": "hi"},
                                    "id": None,
                                    "type": "tool_call",
                                },
                            ],
                        ),
                        AIMessage(content="done"),
                    ]
                )
            )

        bare = create_agent(make_model(), tools=[echo2])
        with pytest.raises((ValueError, TypeError, ValidationError)):
            bare.invoke({"messages": [{"role": "user", "content": "hi"}]})

        guarded = create_agent(
            make_model(),
            tools=[echo2],
            middleware=[ToolCallIdSanitizingMiddleware()],
        )
        result = guarded.invoke({"messages": [{"role": "user", "content": "hi"}]})
        tool_messages = [m for m in result["messages"] if isinstance(m, ToolMessage)]
        assert len(tool_messages) == 1
        assert tool_messages[0].tool_call_id.startswith("call_")
        assert tool_messages[0].content == "HI"

    def test_invalid_tool_calls_left_untouched(self) -> None:
        # Invalid (unparseable) calls are not executed; synthesizing ids
        # for them is the upstream patcher's domain, not the sanitizer's.
        msg = AIMessage(
            content="",
            invalid_tool_calls=[
                {
                    "name": "bash",
                    "args": "{bad",
                    "id": None,
                    "error": "...",
                    "type": "invalid_tool_call",
                }
            ],
        )
        sanitized, changed = sanitize_tool_call_ids([msg])
        assert changed is False
        assert sanitized[0] is msg
