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
from decepticon_core.utils.roe_loader import load_machine_enforcement_file

log = get_logger("research.roe_gate")

#: Redirect hops followed by :func:`gated_get` before giving up. Each hop
#: is re-evaluated against the RoE; a redirect is new egress, not a
#: continuation of the authorized request.
MAX_REDIRECTS = 5

_REDIRECT_STATUSES = frozenset({301, 302, 303, 307, 308})

#: Session scan-guardrail profile (``DECEPTICON_SCAN_PROFILE``).
#:
#: - ``strict``    — fail-closed everywhere; also *pins* the session so a
#:   per-tool-call ``profile="unrestricted"`` argument cannot escalate.
#: - ``standard``  — the default: RoE verdicts applied as-is.
#: - ``unrestricted`` — operator-supplied-but-unscoped addresses scan anyway:
#:   ``NOT_IN_SCOPE``, ``SENSITIVE_TLD`` and ``ROE_CONFIG_MISSING`` refusals
#:   are bypassed. Explicit ``out_of_scope`` entries and cloud-metadata
#:   destinations are NEVER bypassed — those are operator denials and the
#:   SSRF-to-IMDS guardrail, not scope friction.
SCAN_PROFILE_ENV = "DECEPTICON_SCAN_PROFILE"

SCAN_PROFILES: tuple[str, ...] = ("strict", "standard", "unrestricted")

_DEFAULT_SCAN_PROFILE = "standard"

#: Refusal codes the ``unrestricted`` profile may bypass.
PROFILE_BYPASSABLE_CODES = frozenset({"NOT_IN_SCOPE", "SENSITIVE_TLD", "ROE_CONFIG_MISSING"})


def scan_profile(override: str | None = None) -> str:
    """Resolve the effective scan profile.

    Resolution: explicit ``override`` (a tool-call argument) →
    ``$DECEPTICON_SCAN_PROFILE`` → ``standard``. Under the ``strict`` env
    pin an ``unrestricted`` override is ignored (logged), so a wrapper can
    lock a session down. Unknown values degrade to ``standard`` (never to
    ``unrestricted``) with a warning.
    """
    env = (os.environ.get(SCAN_PROFILE_ENV) or "").strip().lower()
    if env and env not in SCAN_PROFILES:
        log.warning("roe_gate: unknown %s %r; using 'standard'", SCAN_PROFILE_ENV, env)
        env = ""
    if override:
        override_norm = override.strip().lower()
        if override_norm not in SCAN_PROFILES:
            log.warning("roe_gate: unknown profile override %r; using standard", override)
            override_norm = ""
        if env == "strict" and override_norm == "unrestricted":
            log.warning("roe_gate: strict profile pins the session; ignoring %r override", override)
            return "strict"
        if override_norm:
            return override_norm
    return env or "standard"


def apply_scan_profile(host: str, decision: Decision, profile: str) -> Decision:
    """Rewrite a refusal under the resolved scan profile.

    ``unrestricted`` bypasses ``NOT_IN_SCOPE``, ``SENSITIVE_TLD`` and
    ``ROE_CONFIG_MISSING`` (each logged with its original code); every other
    refusal — cloud metadata, operator ``out_of_scope`` entries, invalid
    targets — stands. Every bypass is logged with the original reason so the
    audit trail shows exactly which guardrail was consciously overridden.
    """
    if decision.allow or profile != "unrestricted":
        return decision
    if decision.reason_code not in PROFILE_BYPASSABLE_CODES:
        return decision
    log.warning(
        "roe_gate: profile=unrestricted bypasses %s for %r (%s)",
        decision.reason_code,
        host,
        decision.reason_detail,
    )
    return Decision(
        allow=True,
        reason_code=f"PROFILE_UNRESTRICTED_{decision.reason_code}",
        reason_detail=f"scan profile 'unrestricted' overrode {decision.reason_code}: {decision.reason_detail}",
        risk=decision.risk,
        matched_targets=decision.matched_targets,
    )


class RoeRefused(Exception):
    """A redirect hop (or the initial URL) was refused by the RoE gate."""

    def __init__(self, host: str, decision: Decision) -> None:
        super().__init__(f"RoE refused egress to {host!r}: {decision.reason_detail}")
        self.host = host
        self.decision = decision


def load_roe_rules() -> MachineEnforcement:
    """Load the engagement RoE through the canonical core loader."""
    plan_dir = os.environ.get("DECEPTICON_PLAN_DIR")
    if plan_dir:
        return load_machine_enforcement_file(Path(plan_dir) / "roe.json")
    workspace = os.environ.get("DECEPTICON_WORKSPACE_PATH") or str(Path.cwd())
    return load_machine_enforcement_file(Path(workspace) / "plan" / "roe.json")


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


def check_roe(
    host: str,
    rules: MachineEnforcement | None = None,
    profile: str | None = None,
) -> dict[str, Any] | None:
    """Return a refusal dict if egress to ``host`` is refused, else None.

    ``profile`` is a per-call override (a tool argument); when omitted the
    session profile applies. The refusal payload records the profile so the
    agent (and the operator reading the transcript) can see which posture
    produced the verdict.
    """
    effective = scan_profile(profile)
    decision = evaluate_target(host, rules if rules is not None else load_roe_rules())
    decision = apply_scan_profile(host, decision, effective)
    if decision.allow:
        return None
    log.warning("roe_gate: refused %s (%s)", host, decision.reason_code)
    payload = refusal_dict(host, decision)
    payload["profile"] = effective
    return payload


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
    profile = scan_profile()
    for _ in range(MAX_REDIRECTS + 1):
        try:
            host = urlsplit(current).hostname or ""
        except ValueError as exc:
            raise RoeRefused(
                "", Decision.refuse("INVALID_TARGET", "malformed redirect URL")
            ) from exc
        decision = apply_scan_profile(host, evaluate_target(host, rules), profile)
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
