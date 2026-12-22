"""Example: factory overrides with explicit kwargs.

See ``docs/library-usage.md`` path 2 ("Factory with explicit overrides").

Soundwave runs in Plan mode and accepts only planning tools
(``ask_user_question``, ``complete_engagement_planning``, skill lookup, and
the plan-scoped filesystem tools). A non-planning vendor tool cannot be
added to Soundwave; put such tools on a specialist factory instead.

Run from the repository root:

    uv run python examples/library/factory_override.py
"""

from __future__ import annotations

from typing import Any

from langchain_core.language_models.fake_chat_models import FakeListChatModel

from decepticon.agents.standard.soundwave import _STANDARD_TOOLS, create_soundwave_agent


def build_agent() -> Any:
    """Return Soundwave with an explicit prompt, tool list, and recursion limit."""
    return create_soundwave_agent(
        llm=FakeListChatModel(responses=["Soundwave ready."]),
        fallback_models=[],
        tools=[*_STANDARD_TOOLS.values()],
        system_prompt="You are Soundwave. Follow the engagement RoE and confirm scope before planning.",
        recursion_limit=300,
    )


if __name__ == "__main__":
    agent = build_agent()
    print("Built Soundwave agent:", type(agent).__name__)
