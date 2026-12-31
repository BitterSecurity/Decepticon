"""Shared fail-closed RoE gate for host-side research tools.

These tools open TCP/HTTP/DNS connections from the LangGraph host process,
outside the OpenShell network boundary, so this gate is their only scope
enforcement. It exists as one module because the previous shape — a
private ``_load_roe_rules`` copy per tool, each with its own permissive
fallback for a missing ``plan/roe.json`` — is what produced the fail-open
in issue #1446. New host-egress tools must gate through here (or run
inside the sandbox), never through a new loader copy.

Workspace resolution, in order: ``$DECEPTICON_PLAN_DIR/roe.json``,
``$DECEPTICON_WORKSPACE_PATH/plan/roe.json``, then ``./plan/roe.json``
(CLI one-shots run from the engagement workspace). Every failure mode —
missing, unreadable, malformed, blockless, empty ``in_scope`` — refuses
egress with ``ROE_CONFIG_MISSING`` before any socket is opened.
"""

from __future__ import annotations

import os
from pathlib import Path
from typing import Any
from urllib.parse import urljoin, urlsplit

import httpx

from decepticon_core.types.roe import Decision, MachineEnforcement, evaluate_target
from decepticon_core.utils.logging import get_logger
from decepticon_core.utils.roe_loader import load_machine_enforcement
from decepticon_core.utils.trusted_state import trusted_state_enabled

log = get_logger("research.roe_gate")

#: Redirect hops followed by :func:`gated_get` before giving up. Each hop
#: is re-evaluated against the RoE; a redirect is new egress, not a
#: continuation of the authorized request.
MAX_REDIRECTS = 5

_REDIRECT_STATUSES = frozenset({301, 302, 303, 307, 308})


class RoeRefused(Exception):
    """A redirect hop (or the initial URL) was refused by the RoE gate."""

    def __init__(self, host: str, decision: Decision) -> None:
        super().__init__(f"RoE refused egress to {host!r}: {decision.reason_detail}")
        self.host = host
        self.decision = decision


def load_roe_rules() -> MachineEnforcement:
    """Load the engagement RoE through the canonical core loader.

    When trusted state is configured the approved bytes come from the host-only
    trusted directory and the workspace copy must match; otherwise the legacy
    workspace path is read.
    """
    plan_dir = os.environ.get("DECEPTICON_PLAN_DIR")
    workspace = os.environ.get("DECEPTICON_WORKSPACE_PATH")
    if plan_dir:
        workspace = workspace or str(Path(plan_dir).parent)
    if not workspace:
        workspace = "/workspace" if Path("/workspace").is_dir() else str(Path.cwd())
    if trusted_state_enabled():
        return load_machine_enforcement(workspace)
    if plan_dir:
        from decepticon_core.utils.roe_loader import load_machine_enforcement_file

        return load_machine_enforcement_file(Path(plan_dir) / "roe.json")
    return load_machine_enforcement(workspace)


def engagement_roe_configured() -> bool:
    """True when a configured engagement RoE has an in-scope target.

    For host egress that is not target-scoped (live secret validation
    probes issuing-provider APIs, which are never in ``in_scope``): the
    gate is explicit authorized scope. Without it, callers must not
    probe — pattern-match only.
    """
    rules = load_roe_rules()
    return bool(rules.configured and rules.in_scope)


def refusal_dict(host: str, decision: Decision) -> dict[str, Any]:
    """The refusal payload shape the research tools return to agents."""
    return {
        "scope": "refused",
        "reason_code": decision.reason_code,
        "reason_detail": decision.reason_detail,
        "error": f"RoE refused egress to {host!r}: {decision.reason_detail}",
    }


def check_roe(host: str, rules: MachineEnforcement | None = None) -> dict[str, Any] | None:
    """Return a refusal dict if egress to ``host`` is refused, else None."""
    decision = evaluate_target(host, rules if rules is not None else load_roe_rules())
    if decision.allow:
        return None
    log.warning("roe_gate: refused %s (%s)", host, decision.reason_code)
    return refusal_dict(host, decision)


async def gated_get(
    client: httpx.AsyncClient,
    url: str,
    rules: MachineEnforcement,
) -> httpx.Response:
    """GET ``url``, re-evaluating every redirect hop against the RoE.

    The client must not follow redirects itself; this loop follows at
    most :data:`MAX_REDIRECTS` hops manually and raises
    :class:`RoeRefused` before opening a connection to a refused host
    (including hostless redirect targets). Without this, an in-scope
    host could redirect the probe to an out-of-scope or IMDS address and
    the initial check would be the only one that ever ran.
    """
    current = url
    for _ in range(MAX_REDIRECTS + 1):
        try:
            host = urlsplit(current).hostname or ""
        except ValueError as exc:
            raise RoeRefused(
                "", Decision.refuse("INVALID_TARGET", "malformed redirect URL")
            ) from exc
        decision = evaluate_target(host, rules)
        if not decision.allow:
            raise RoeRefused(host, decision)
        resp = await client.get(current, follow_redirects=False)
        location = resp.headers.get("location")
        if resp.status_code not in _REDIRECT_STATUSES or not location:
            return resp
        try:
            current = urljoin(current, location)
        except ValueError as exc:
            raise RoeRefused(
                "", Decision.refuse("INVALID_TARGET", "malformed redirect URL")
            ) from exc
    raise httpx.TooManyRedirects(f"exceeded {MAX_REDIRECTS} redirects for {url!r}")
