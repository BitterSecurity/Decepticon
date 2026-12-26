"""Example: build the default OSS Recon agent with an offline stub model.

See ``docs/library-usage.md`` path 1 ("Pre-built agents").

Run from the repository root:

    uv run python examples/library/prebuilt_agent.py
"""

from __future__ import annotations

from typing import Any

from langchain_core.language_models.fake_chat_models import FakeListChatModel

from decepticon.agents.build import build_tools
from decepticon.agents.standard.recon import _STANDARD_TOOLS, create_recon_agent


def build_tool_list() -> list[Any]:
    """Return Recon's tool list through the public ``build_tools`` API."""
    return build_tools(role="recon", standard_tools=dict(_STANDARD_TOOLS))


def build_agent() -> Any:
    """Return the default Recon agent wired to a fake model (no API key)."""
    return create_recon_agent(
        llm=FakeListChatModel(responses=["Recon agent ready."]),
        fallback_models=[],
    )


if __name__ == "__main__":
    agent = build_agent()
    print("Built Recon agent:", type(agent).__name__)
