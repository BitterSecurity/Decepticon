"""Retained legacy import shims for the core/framework/SDK split.

The planned 2.0.0 removal did not occur. New integrations should import core
contracts directly. Per-file re-export modules warn on deprecated attribute
access, not normal framework boot. Explicit registration requests a migration
summary; DECEPTICON_NO_COMPAT suppresses only that summary.
"""

from __future__ import annotations

import os
import warnings

_REGISTERED: bool = False

_LEGACY_PATH_NOTES: tuple[tuple[str, str], ...] = (
    ("decepticon.core.schemas", "decepticon_core.types.engagement"),
    ("decepticon.llm.models", "decepticon_core.types.llm"),
    ("decepticon.tools.research.graph", "decepticon_core.types.kg"),
    ("decepticon.plugin_loader", "decepticon_core.plugin_loader"),
    ("decepticon.core.config", "decepticon_core.utils.config"),
    ("decepticon.core.logging", "decepticon_core.utils.logging"),
    (
        "decepticon.agents.middleware_slots",
        "decepticon_core.contracts.slots (enum/SLOTS_PER_ROLE only)",
    ),
)


def register_legacy_imports() -> None:
    """Request the retained Phase 1 migration summary explicitly.

    Legacy re-export modules are always available without registration.
    Normal framework boot does not request this summary; actual legacy
    attribute access still emits its own deprecation warning.

    Emits a single ``DeprecationWarning`` per process listing the
    legacy → canonical path mapping. ``DECEPTICON_NO_COMPAT=1`` opts out
    of this summary only. Repeated calls are idempotent.
    """
    global _REGISTERED
    if _REGISTERED:
        return
    if os.environ.get("DECEPTICON_NO_COMPAT", "").strip().lower() in {"1", "true", "yes"}:
        _REGISTERED = True
        return

    lines = ["Decepticon Phase 1 compat shims active. Prefer the following canonical paths:"]
    for legacy, canonical in _LEGACY_PATH_NOTES:
        lines.append(f"  - {legacy}  ->  {canonical}")
    warnings.warn(
        "\n".join(lines),
        DeprecationWarning,
        stacklevel=2,
    )
    _REGISTERED = True


__all__ = ["register_legacy_imports"]
