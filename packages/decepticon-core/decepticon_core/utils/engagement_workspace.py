"""Where an engagement lives: the one mapping from engagement name to run-state path.

The runtime reads an engagement's files from the run-state ``workspace_path``
(``config.configurable`` / graph state) and nowhere else: the machine-RoE load,
OpenShell admission, filesystem scoping and the tools all take
``Path(workspace_path)``. A surface that *creates* an engagement (MCP
``start_engagement``, ``decepticon-cli scan``) therefore has to do two things with
one value: materialize ``plan/roe.json`` at ``Path(workspace_path)`` and dispatch
the run with that same ``workspace_path`` string. Creators run inside the
runtime's filesystem namespace (the LangGraph or CLI container), the same one the
runtime reads from, so no path translation exists or is needed.

One contract, identical for every surface. A surface that runs engagements (the
CLI and TUI via ``decepticon start``/``attach``, Desktop and host clients via
``decepticon serve``, MCP, ``decepticon-cli scan``, and any future one):

1. binds one engagement's directory to ``/workspace``, and
2. declares that engagement's name in ``DECEPTICON_RUNTIME_ENGAGEMENT``.

Given a declared name, ``/workspace`` is that engagement, so its ``workspace_path`` is
``/workspace`` and no other engagement exists in the stack. The only stack that
declares nothing is raw ``docker compose up`` for development, where ``/workspace``
is the root that holds every engagement and the path is ``/workspace/<name>``.

Nothing in this module, in the creation path (``provision_engagement``) or in the
tools that read the workspace knows which surface it serves, and there is no
per-surface branch. A new surface plugs in by satisfying the two lines above.
"""

from __future__ import annotations

import contextlib
import contextvars
import os
from collections.abc import Iterator
from pathlib import Path

from decepticon_core.utils.engagement_scope import is_valid_engagement_label

#: The runtime-namespace mount that every compose service shares.
RUNTIME_ROOT = "/workspace"

#: Launcher-owned process binding: the one engagement ``/workspace`` is bound to.
BOUND_ENGAGEMENT_ENV = "DECEPTICON_RUNTIME_ENGAGEMENT"


class EngagementBindingError(ValueError):
    """The engagement cannot be placed in this stack's workspace."""


class RunWorkspaceUnbound(RuntimeError):
    """A tool asked for the run workspace outside an engagement-bound tool call."""


def resolve_workspace_path(engagement_name: str) -> str:
    """Return the run-state ``workspace_path`` for ``engagement_name`` in this stack.

    Fails closed when the engagement cannot live here: a stack bound to another
    engagement, or a process that does not share the runtime's ``/workspace``.
    """
    if not is_valid_engagement_label(engagement_name):
        raise ValueError(
            f"invalid engagement name {engagement_name!r}; must match "
            "[A-Za-z0-9][A-Za-z0-9._-]{0,127} (no path separators or '..')"
        )
    bound = os.environ.get(BOUND_ENGAGEMENT_ENV, "")
    if bound:
        if not is_valid_engagement_label(bound):
            raise ValueError("Invalid launcher runtime engagement")
        if engagement_name != bound:
            raise EngagementBindingError(
                f"this stack is bound to engagement {bound!r}; it cannot create or read "
                f"{engagement_name!r}. Start the other engagement with `decepticon start`, "
                "or use a stack that is not bound to a single engagement."
            )
    if not Path(RUNTIME_ROOT).is_dir():
        raise EngagementBindingError(
            f"{RUNTIME_ROOT} is not available in this process. Create engagements from "
            "inside the Decepticon runtime (`decepticon mcp serve`, the cli container), "
            "where the workspace mount is the one the run reads."
        )
    return RUNTIME_ROOT if bound else f"{RUNTIME_ROOT}/{engagement_name}"


def is_workspace_of(engagement_name: str, workspace_path: str) -> bool:
    """True when ``workspace_path`` is a path the contract allows for ``engagement_name``."""
    return workspace_path in (RUNTIME_ROOT, f"{RUNTIME_ROOT}/{engagement_name}")


_run_workspace: contextvars.ContextVar[str | None] = contextvars.ContextVar(
    "decepticon_run_workspace", default=None
)


@contextlib.contextmanager
def bind_run_workspace(workspace_path: str) -> Iterator[None]:
    """Make the run-state ``workspace_path`` readable by tools for one tool call."""
    token = _run_workspace.set(workspace_path)
    try:
        yield
    finally:
        _run_workspace.reset(token)


def current_run_workspace() -> Path:
    """The workspace of the tool call in progress, from run state.

    ``EngagementContextMiddleware`` binds it around every tool call. There is no
    environment or default fallback: a tool that needs the workspace outside a
    bound call has no engagement to act on.
    """
    workspace = _run_workspace.get()
    if not workspace:
        raise RunWorkspaceUnbound(
            "no engagement workspace is bound to this tool call; the run state carries "
            "workspace_path and EngagementContextMiddleware binds it per call"
        )
    return Path(workspace)
