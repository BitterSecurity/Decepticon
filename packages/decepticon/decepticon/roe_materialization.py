"""Creation-time RoE materialization shared by every engagement surface.

MCP ``start_engagement`` and the ``decepticon-cli scan`` path both create
engagements with structured targets, so both must write the same enforced
``plan/roe.json`` from the creation data — otherwise the guardrail depends on
*how* the engagement was started (audit-only drift). This module is imported
by both, so it must stay free of the ``mcp`` extra.
"""

from __future__ import annotations

import json
import logging
import os
import stat
import tempfile
from pathlib import Path

from decepticon.passive_discovery import Fetcher, expand_targets
from decepticon_core.types.roe import build_engagement_roe, split_scope_targets
from decepticon_core.utils.engagement_workspace import resolve_workspace_path

log = logging.getLogger(__name__)


def provision_engagement(
    engagement_name: str,
    targets: list[str],
    out_of_scope: list[str] | None = None,
    *,
    fetch: Fetcher | None = None,
) -> str:
    """The one creation path: resolve the workspace, write the RoE there, return its path.

    Every surface that creates an engagement (MCP ``start_engagement``,
    ``decepticon-cli scan``, any future one) calls this and then dispatches the run
    with the returned ``workspace_path``. The path comes from the same resolver the
    runtime's binding contract defines, so no surface chooses its own and none can
    materialize at one path while dispatching with another. A name the stack cannot
    hold raises ``EngagementBindingError`` before any file is written.
    """
    workspace_path = resolve_workspace_path(engagement_name)
    materialize_engagement_roe(
        engagement_name, targets, out_of_scope, workspace_path=workspace_path, fetch=fetch
    )
    return workspace_path


def materialize_engagement_roe(
    engagement_name: str,
    targets: list[str],
    out_of_scope: list[str] | None = None,
    *,
    workspace_path: str,
    fetch: Fetcher | None = None,
) -> None:
    """Generate the engagement's enforced ``plan/roe.json`` from creation data.

    ``workspace_path`` is the run-state value the run will be dispatched with
    (``decepticon_core.utils.engagement_workspace.resolve_workspace_path``). The
    RoE is written at exactly the path the runtime reads, so creation and
    enforcement cannot disagree about where the engagement lives.

    The creation inputs *are* the scope. Targets (URLs, hosts, CIDRs, globs,
    git remotes) compile to ``ScopeRule`` entries via ``build_engagement_roe``,
    which raises when none can be derived — the caller surfaces that and never
    starts a run (fail-closed). There are no filesystem-path targets: a
    Decepticon engagement scopes network assets, and in-engagement code
    analysis happens on source the operation itself obtains. Hostname and
    ``*.``-glob targets are passively enriched with Certificate-Transparency
    subdomains (crt.sh, bounded and root-filtered, best-effort — discovery
    failure degrades to the operator-provided targets and never blocks
    creation). An already-present ``plan/roe.json`` is never overwritten — a
    reviewed authorization wins.
    """
    fragments = split_scope_targets(targets)
    network = expand_targets(fragments, fetch=fetch)
    roe = build_engagement_roe(engagement_name, network, out_of_scope or [])
    plan = Path(workspace_path) / "plan"
    plan.mkdir(parents=True, exist_ok=True)
    if not stat.S_ISDIR(os.lstat(plan).st_mode):
        raise ValueError("plan path must be a real directory.")
    destination = plan / "roe.json"
    if destination.is_symlink():
        raise ValueError("plan/roe.json must not be a symlink.")
    if destination.exists():
        if not destination.is_file():
            raise ValueError("plan/roe.json must be a regular file.")
        # Creation may reuse an existing scope only when it already matches
        # host-owned trusted bytes. It must not promote workspace-only data.
        from decepticon_core.utils.trusted_state import read_roe_bytes, trusted_state_enabled

        if trusted_state_enabled():
            read_roe_bytes(workspace_path)
            return
        return
    payload = json.dumps(roe, indent=2, ensure_ascii=False).encode("utf-8")
    from decepticon_core.utils.trusted_state import publish_trusted_roe

    # Publish host authority before the sandbox-writable workspace copy. If
    # the trusted mount is read-only or unavailable, leave no stranded scope
    # file that would block an operator retry. A matching trusted copy makes
    # a later workspace write retry safe.
    publish_trusted_roe(workspace_path, payload)
    staged_path: Path | None = None
    try:
        with tempfile.NamedTemporaryFile(dir=plan, prefix=".roe-", delete=False) as staged:
            staged_path = Path(staged.name)
            staged.write(payload)
            staged.flush()
            os.fsync(staged.fileno())
        os.link(staged_path, destination)
    finally:
        if staged_path is not None:
            staged_path.unlink(missing_ok=True)
