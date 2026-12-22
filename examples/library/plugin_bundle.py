"""Example: declare a PluginBundle with additive tools and a prompt patch.

See ``docs/library-usage.md`` "Declarative plugin overrides (PluginBundle)".
Installed packages register ``VENDOR_BUNDLE`` under the ``decepticon.bundles``
entry-point group:

    [project.entry-points."decepticon.bundles"]
    vendor = "vendor_pkg.bundles:VENDOR_BUNDLE"

Factories then apply the bundle automatically when
``DECEPTICON_PLUGINS=standard,vendor`` is set. This example applies the same
bundle fields explicitly with a fake model so it runs without packaging.

Run from the repository root:

    uv run python examples/library/plugin_bundle.py
"""

from __future__ import annotations

from typing import Any

from langchain_core.language_models.fake_chat_models import FakeListChatModel
from langchain_core.tools import tool

from decepticon.agents.prompts import load_prompt
from decepticon.agents.standard.recon import _STANDARD_TOOLS, create_recon_agent
from decepticon_sdk import PluginBundle


@tool
def vendor_scope_guard(target: str) -> str:
    """Check one target against the vendor-managed allowlist."""
    return f"checked {target}"


VENDOR_BUNDLE = PluginBundle(
    bundle="vendor",
    roles=("recon",),
    items=(vendor_scope_guard,),
    prompts={
        "recon": {"append": "<VENDOR_AUDIT_POLICY>Log every target check.</VENDOR_AUDIT_POLICY>"},
    },
)


def build_agent() -> Any:
    """Return Recon with this example bundle's tools and prompt patch applied."""
    bundle = VENDOR_BUNDLE
    prompt = load_prompt("recon", shared=["bash"])
    patch = bundle.prompts.get("recon", {}).get("append", "")
    return create_recon_agent(
        llm=FakeListChatModel(responses=["Vendor Recon ready."]),
        fallback_models=[],
        tools=[*_STANDARD_TOOLS.values(), *bundle.items],
        system_prompt=f"{prompt}{patch}",
    )


if __name__ == "__main__":
    agent = build_agent()
    print("Built vendor Recon agent:", type(agent).__name__)
