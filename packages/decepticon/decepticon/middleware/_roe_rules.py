"""Load the engagement's machine RoE block.

Network scope is enforced only by the OpenShell sandbox policy compiled from
``plan/roe.json`` (``middleware/policy_compiler.py``); execution time windows by
``TimeWindowMiddleware``. Both read the machine block through the canonical
core loader so missing/malformed RoE is unconfigured (fail-closed) on every
surface, including the host-side research tools.
"""

from __future__ import annotations

from decepticon_core.types.roe import MachineEnforcement
from decepticon_core.utils.roe_loader import (
    load_machine_enforcement as _load_machine_enforcement,
)


def load_machine_enforcement(workspace_path: str | None) -> MachineEnforcement:
    """Read ``<workspace>/plan/roe.json:machine_enforcement``.

    Returns an unconfigured ``MachineEnforcement`` when the file or block
    is missing or unreadable.
    """
    return _load_machine_enforcement(workspace_path)
