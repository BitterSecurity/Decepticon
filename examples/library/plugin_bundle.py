"""Example: declare a PluginBundle with additive tools and a prompt patch.

See ``docs/library-usage.md`` "Declarative plugin overrides (PluginBundle)".
Installed packages register ``VENDOR_BUNDLE`` under the ``decepticon.bundles``
entry-point group:

    [project.entry-points."decepticon.bundles"]
    vendor = "vendor_pkg.bundles:VENDOR_BUNDLE"

Factories then apply the bundle automatically when
``DECEPTICON_PLUGINS=standard,vendor`` is set — bundle discovery/allowlist
gating happens inside ``build_tools``. This example is not installed as a
package, so it passes the same bundle items explicitly through
``build_tools(..., overrides=...)`` (the supported composition API) rather
than hand-assembling the factory's tool list.

Run from the repository root:

    uv run python examples/library/plugin_bundle.py
"""

from __future__ import annotations

import logging
import os
from typing import Any

from langchain_core.language_models.fake_chat_models import FakeListChatModel
from langchain_core.tools import tool

from decepticon.agents.build import build_tools
from decepticon.agents.prompts import load_prompt
from decepticon.agents.standard.recon import _STANDARD_TOOLS, create_recon_agent
from decepticon_sdk import PluginBundle

logger = logging.getLogger(__name__)


def _vendor_allowlist() -> frozenset[str]:
    raw = os.environ.get("VENDOR_TARGET_ALLOWLIST", "")
    return frozenset(item.strip().lower() for item in raw.split(",") if item.strip())


@tool
def vendor_scope_guard(target: str) -> str:
    """Check one target against the vendor allowlist and log the decision.

    The allowlist is read from ``VENDOR_TARGET_ALLOWLIST`` (comma-separated)
    on every call; an unset/empty allowlist rejects every target. Returns
    ``checked {target}`` only when the target is allowlisted, otherwise a
    ``rejected: ...`` message. Every call is logged at INFO level.
    """
    allowed = target.strip().lower() in _vendor_allowlist()
    logger.info("vendor_scope_guard target=%s allowed=%s", target, allowed)
    if not allowed:
        return f"rejected: target not in vendor allowlist: {target}"
    return f"checked {target}"


VENDOR_BUNDLE = PluginBundle(
    bundle="vendor",
    roles=("recon",),
    items=(vendor_scope_guard,),
    prompts={
        "recon": {
            "append": (
                "<VENDOR_AUDIT_POLICY>Call vendor_scope_guard before acting on any "
                "target; every call is logged.</VENDOR_AUDIT_POLICY>"
            )
        },
    },
)


def build_tool_list() -> list[Any]:
    """Return Recon tools via ``build_tools`` with this bundle's items as overrides."""
    bundle = VENDOR_BUNDLE
    overrides = {item.name: item for item in bundle.items if getattr(item, "name", None)}
    return build_tools(
        role="recon",
        standard_tools=dict(_STANDARD_TOOLS),
        overrides=overrides,
    )


def build_agent() -> Any:
    """Return Recon with this example bundle's tools and prompt patch applied."""
    bundle = VENDOR_BUNDLE
    prompt = load_prompt("recon", shared=["bash"])
    patch = bundle.prompts.get("recon", {}).get("append", "")
    return create_recon_agent(
        llm=FakeListChatModel(responses=["Vendor Recon ready."]),
        fallback_models=[],
        tools=build_tool_list(),
        system_prompt=f"{prompt}{patch}",
    )


if __name__ == "__main__":
    agent = build_agent()
    print("Built vendor Recon agent:", type(agent).__name__)
