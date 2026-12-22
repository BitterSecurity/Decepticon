"""Resource-awareness middleware — the agent knows its step budget.

LangGraph enforces ``recursion_limit`` by raising GraphRecursionError at the
hard cap, which reads to the operator as "Recursion limit of N reached" and
discards the run's momentum. This middleware makes the budget visible to the
MODEL and, past the cap, ENFORCED: near the cap it injects a wrap-up reminder,
and at the cap it strips the tool binding from the model call so the run
terminates with a final answer instead of dying on GraphRecursionError.

Enforcement matters because the advisory notice alone is a suggestion —
models that ignore it (observed on smaller/flash models, issue #1145) keep
tool-calling or re-reporting until LangGraph kills the run and discards
everything collected. Stripping ``tools`` is the graceful sibling of the
runtime cap: the loop ends by the model delivering its result.

The per-turn message count limits model work. LangGraph's managed
``remaining_steps`` independently guards the actual graph superstep cap, which
can advance faster during tool and subagent dispatch. Both paths remove tools
before the runtime discards the run.
"""

from __future__ import annotations

import math
from typing import Annotated, Any, NotRequired

from langchain.agents import AgentState
from langchain.agents.middleware import AgentMiddleware
from langchain.agents.middleware.types import OmitFromInput, OmitFromOutput
from langchain_core.messages import HumanMessage, SystemMessage
from langgraph.config import get_config
from langgraph.managed import RemainingSteps
from typing_extensions import override

# The LangGraph ``recursion_limit`` config must sit ABOVE the step budget:
# at the budget the middleware strips the tool binding, and the model then
# needs a few more supersteps to emit its final answer. If the hard cap
# equals the budget, both fire in the same superstep and the run dies on
# GraphRecursionError before the answer lands (observed live on the
# verification stack at a 2000/2000 budget). The margin is runway for the
# wrap-up, not extra work: tools are already gone.
RECURSION_MARGIN = 50


def _hook_node_counts(graph: Any) -> tuple[int, int]:
    """Count the hook nodes a compiled ``create_agent`` graph adds.

    ``create_agent`` gives every middleware that overrides ``before_model``
    or ``after_model`` a graph node of its own, and likewise for the
    ``before_agent`` / ``after_agent`` pair. Each node is one LangGraph
    superstep, so hook-heavy middleware stacks consume ``recursion_limit``
    far faster than the message-count budget estimate assumes (#1213).

    Returns ``(per_model_call, per_run)`` node counts.
    """
    per_model = 0
    per_run = 0
    for name in graph.nodes:
        hook = name.rpartition(".")[2]
        if hook in ("before_model", "after_model"):
            per_model += 1
        elif hook in ("before_agent", "after_agent"):
            per_run += 1
    return per_model, per_run


def effective_recursion_limit(budget: int, graph: Any = None) -> int:
    """LangGraph recursion_limit for a given step budget (budget + margin).

    ``graph`` is the compiled ``create_agent`` graph the budget applies to.
    When provided, the limit is sized from the graph's actual superstep
    structure instead of the message-count estimate: each model call emits
    at least two messages (the AI message and its tool results) while
    consuming ``2 + per_model`` supersteps — the model and tool nodes plus
    one node per before/after_model hook. The wrap-up runway past the hard
    stop also passes through the after_model hook nodes, so the margin
    covers ``2 * per_model + 1`` for hook-heavy stacks. The cap must sit
    above the supersteps the hard stop needs to reach, or
    GraphRecursionError discards the run first (#1213). Without a graph,
    the margin-only estimate is unchanged.
    """
    if graph is None:
        return budget + RECURSION_MARGIN
    per_model, per_run = _hook_node_counts(graph)
    scaled = math.ceil(budget * (per_model + 2) / 2) + per_run
    return scaled + max(RECURSION_MARGIN, 2 * per_model + 1)


class StepBudgetState(AgentState):
    remaining_steps: Annotated[NotRequired[RemainingSteps], OmitFromInput, OmitFromOutput]


class StepBudgetMiddleware(AgentMiddleware):
    """Inject wrap-up guidance as the run approaches its step budget."""

    state_schema = StepBudgetState

    def __init__(self, *, total_steps: int, warn_at_pct: float = 0.8) -> None:
        super().__init__()
        if total_steps <= 0:
            raise ValueError("total_steps must be positive")
        self._total = total_steps
        self._warn_at = warn_at_pct

    @override
    def wrap_model_call(self, request: Any, handler: Any) -> Any:
        note, hard_stop = self._budget_state(request)
        if note is None:
            return handler(request)
        if hard_stop:
            return handler(self._final_answer_only(request, note))
        return handler(request.override(messages=[*request.messages, SystemMessage(content=note)]))

    @override
    async def awrap_model_call(self, request: Any, handler: Any) -> Any:
        note, hard_stop = self._budget_state(request)
        if note is None:
            return await handler(request)
        if hard_stop:
            return await handler(self._final_answer_only(request, note))
        return await handler(
            request.override(messages=[*request.messages, SystemMessage(content=note)])
        )

    def _final_answer_only(self, request: Any, note: str) -> Any:
        """Strip the tool binding so the next model call cannot continue the
        tool loop and must deliver a final text answer."""
        return request.override(
            messages=[*request.messages, SystemMessage(content=note)],
            tools=[],
            tool_choice="none",
        )

    def _budget_state(self, request: Any) -> tuple[str | None, bool]:
        """Return ``(advisory note, hard stop reached)`` for this model call."""
        messages = getattr(request, "state", {}).get("messages") or []
        # Checkpoints retain earlier turns. Those messages must not exhaust a
        # new operator request before it can do any work. A tool/interrupt
        # continuation adds no HumanMessage, so it keeps the same budget.
        # No message content, model claim or tool result can select the boundary.
        turn_start = next(
            (i for i in range(len(messages) - 1, -1, -1) if isinstance(messages[i], HumanMessage)),
            0,
        )
        steps = len(messages) - turn_start
        if steps >= self._total:
            return (
                f"[step budget] HARD STOP REACHED — {steps} of {self._total} steps. "
                "Do not call any more tools. Return your final answer now with the "
                "findings and uncertainty collected so far.",
                True,
            )
        remaining = getattr(request, "state", {}).get("remaining_steps")
        if isinstance(remaining, int):
            try:
                recursion_limit = int(
                    get_config().get("recursion_limit", effective_recursion_limit(self._total))
                )
            except RuntimeError:
                recursion_limit = effective_recursion_limit(self._total)
            # Match the Quantum guard's 50-step production runway while
            # allowing a small explicit recursion cap to perform some work.
            runway = min(RECURSION_MARGIN, max(4, recursion_limit // 4))
            if remaining <= runway:
                return (
                    f"[step budget] HARD STOP REACHED — graph recursion limit is "
                    f"{remaining} supersteps away. "
                    "Do not call any more tools. Return your final answer now with the "
                    "findings and uncertainty collected so far.",
                    True,
                )
            usable = max(1, recursion_limit - runway)
            warn_at = runway + usable * (1.0 - self._warn_at)
            if remaining <= warn_at:
                return (
                    f"[step budget] {remaining} graph supersteps remain of {recursion_limit} — "
                    "approaching the hard stop. Conclude the current line of work and move "
                    "to delivering your result.",
                    False,
                )
        if steps >= self._total * self._warn_at:
            return (
                f"[step budget] {steps} of {self._total} steps used — approaching the "
                "hard stop. Conclude the current line of work and move to delivering "
                "your result.",
                False,
            )
        return (None, False)
