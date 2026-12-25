"""Example: declare a PluginBundle with additive tools and a prompt patch.

See ``docs/library-usage.md`` "Declarative plugin overrides (PluginBundle)".
Installed packages register the same ``VENDOR_BUNDLE`` under both groups:

    [project.entry-points."decepticon.tools"]
    vendor = "vendor_pkg.bundles:VENDOR_BUNDLE"

    [project.entry-points."decepticon.bundles"]
    vendor = "vendor_pkg.bundles:VENDOR_BUNDLE"

``build_tools`` then discovers additive items through ``decepticon.tools``
and applies ``DECEPTICON_PLUGINS`` (default ``standard``). Prompt patches
come from ``decepticon.bundles`` via ``iter_override_bundles``. Explicit
``build_tools(..., overrides=...)`` skips that allowlist, so this example
does not use it.

This checkout is not an installed plugin package. The runnable path
registers the same two entry points locally, then calls ``build_tools``
with no overrides. Enable the bundle with
``DECEPTICON_PLUGINS=standard,vendor``.

Run from the repository root:

    DECEPTICON_PLUGINS=standard,vendor uv run python examples/library/plugin_bundle.py
"""

from __future__ import annotations

import logging
import os
from collections.abc import Iterator
from contextlib import contextmanager
from typing import Any

from langchain_core.language_models.fake_chat_models import FakeListChatModel
from langchain_core.tools import tool

import decepticon.agents.build as build_mod
import decepticon_core.plugin_loader as plugin_loader
from decepticon.agents.build import build_tools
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


class _LocalEntryPoint:
    def __init__(self, name: str, group: str) -> None:
        self.name = name
        self.group = group
        self.value = "examples.library.plugin_bundle:VENDOR_BUNDLE"

    def load(self) -> PluginBundle:
        return VENDOR_BUNDLE


def _with_local_bundle(original: Any, group: str | None) -> list[Any]:
    discovered = list(original(group=group) if group is not None else original())
    if group in (None, "decepticon.tools", "decepticon.bundles"):
        discovered.append(_LocalEntryPoint("vendor", group or "decepticon.tools"))
    return discovered


@contextmanager
def _local_plugin_discovery() -> Iterator[None]:
    """Stand in for the installed entry points this example is not packaged as."""
    loader_eps = plugin_loader.entry_points
    build_eps = build_mod.entry_points

    def loader_entry_points(*, group: str | None = None, **kwargs: Any) -> list[Any]:
        del kwargs
        return _with_local_bundle(loader_eps, group)

    def build_entry_points(*, group: str | None = None, **kwargs: Any) -> list[Any]:
        del kwargs
        return _with_local_bundle(build_eps, group)

    plugin_loader.entry_points = loader_entry_points  # type: ignore[assignment]
    build_mod.entry_points = build_entry_points  # type: ignore[assignment]
    try:
        yield
    finally:
        plugin_loader.entry_points = loader_eps
        build_mod.entry_points = build_eps


def build_tool_list() -> list[Any]:
    """Return Recon tools through ``build_tools`` and the bundle allowlist."""
    with _local_plugin_discovery():
        return build_tools(role="recon", standard_tools=dict(_STANDARD_TOOLS))


def build_agent() -> Any:
    """Return Recon with discovered bundle tools and prompt patches applied."""
    os.environ.setdefault("DECEPTICON_PLUGINS", "standard,vendor")
    with _local_plugin_discovery():
        return create_recon_agent(
            llm=FakeListChatModel(responses=["Vendor Recon ready."]),
            fallback_models=[],
        )


if __name__ == "__main__":
    agent = build_agent()
    print("Built vendor Recon agent:", type(agent).__name__)
