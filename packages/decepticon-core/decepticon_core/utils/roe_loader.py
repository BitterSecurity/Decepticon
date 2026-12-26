"""The one loader for ``plan/roe.json:machine_enforcement``.

Every surface that gates egress on the machine RoE — the OpenShell
admission resolver, the time-window middleware, and the host-side research
tools — reads the block through here, so a missing, unreadable, malformed,
or blockless file means the same thing everywhere: an unconfigured
:class:`MachineEnforcement`, which every evaluator refuses (fail-closed).

Before this module existed, each research tool carried its own loader and
each one invented a permissive fallback for the missing-file case, which
is how the fail-open in issue #1446 happened. Do not add another loader;
extend this one.
"""

from __future__ import annotations

import json
import logging
from pathlib import Path

from decepticon_core.types.roe import MachineEnforcement

log = logging.getLogger(__name__)


def load_machine_enforcement_file(roe_path: Path) -> MachineEnforcement:
    """Read the machine block from an explicit ``roe.json`` path.

    Missing, unreadable, malformed, or blockless files return an
    unconfigured ruleset; this never raises for bad operator input.
    """
    try:
        data = json.loads(roe_path.read_text(encoding="utf-8"))
        return MachineEnforcement.from_document(data)
    except (OSError, ValueError) as exc:
        log.warning("roe: failed to read %s: %s; refusing egress (fail-closed)", roe_path, exc)
        return MachineEnforcement()


def load_machine_enforcement(workspace_path: str | Path | None) -> MachineEnforcement:
    """Read ``<workspace>/plan/roe.json:machine_enforcement``.

    A missing workspace is unconfigured, not permissive.
    """
    if not workspace_path:
        return MachineEnforcement()
    return load_machine_enforcement_file(Path(workspace_path) / "plan" / "roe.json")
