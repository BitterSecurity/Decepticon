"""LangChain ``@tool`` wrappers exposing direct network scanning to agents.

First-class scan surfaces so agents do not have to hand-roll ``bash`` nmap
for straightforward scans:

- ``scan_targets`` — TCP connect scan (with banner grab) of one or more
  hosts, per-host RoE-gated through the shared host-egress gate
  (:mod:`decepticon.tools.research._roe_gate`).
- ``mass_scan`` — bounded expansion of CIDRs / IP ranges / lists / ``@file``
  target lists into a concurrent scan with a hard host cap.

Both evaluate every host against the engagement RoE *before* any socket is
opened (through :func:`check_roe`, so the session scan profile applies), and
report each host's verdict — ``allowed`` / ``refused`` with ``reason_code`` —
in the result, so a mass-scan explains skipped hosts instead of failing
silently. Scope, not the scanner, is the authority: an operator denial
(``out_of_scope``) or a cloud-metadata destination refuses under every
profile.

Every tool returns a compact, JSON-serialisable string to keep LLM token
usage low (the research-package tool contract).
"""

from __future__ import annotations

import asyncio
import json
from typing import Annotated, Any

from langchain_core.tools import tool
from pydantic import Field

from decepticon.tools.network.scanners import port_scan
from decepticon.tools.network.targets import (
    DEFAULT_MAX_HOSTS,
    MAX_EXPANSION,
    TargetExpansionError,
    expand_target_specs,
)
from decepticon.tools.research._roe_gate import check_roe, load_roe_rules
from decepticon_core.types.roe import MachineEnforcement
from decepticon_core.utils.logging import get_logger

log = get_logger("network.tools")

_PACING_CONCURRENCY = "max_concurrent_connections"
_PACING_DELAY_MS = "min_inter_request_delay_ms"


def _j(data: Any) -> str:
    return json.dumps(data, ensure_ascii=False)


def _roe_pacing(rules: MachineEnforcement, concurrency: int, rate_delay_ms: int) -> tuple[int, int]:
    """Clamp scan pacing to what the RoE demands.

    ``max_concurrent_connections`` caps the concurrency (never widened by the
    scan's own request); ``min_inter_request_delay_ms`` raises the per-request
    delay when the RoE is stricter than the caller asked.
    """
    if rules.max_concurrent_connections:
        concurrency = min(concurrency, max(1, rules.max_concurrent_connections))
    delay = max(rate_delay_ms, rules.min_inter_request_delay_ms)
    return concurrency, delay


def _scan_verdicts(
    targets: list[str],
    rules: MachineEnforcement | None,
    profile: str | None,
) -> tuple[list[str], list[dict[str, Any]]]:
    """RoE-gate every target before any socket is opened.

    Returns ``(allowed, refused)``: ``allowed`` preserves call order for
    deterministic scanning; ``refused`` carries per-host reason codes.
    """
    allowed: list[str] = []
    refused: list[dict[str, Any]] = []
    for host in targets:
        refusal = check_roe(host, rules, profile)
        if refusal is None:
            allowed.append(host)
        else:
            refused.append({"host": host, **refusal})
    return allowed, refused


async def _scan_hosts(
    hosts: list[str],
    ports: list[int] | None,
    concurrency: int,
    timeout: float,
    rate_delay_ms: int,
) -> dict[str, list[dict[str, Any]]]:
    """Scan hosts with one global concurrency bound and an optional delay."""
    semaphore = asyncio.Semaphore(max(1, concurrency))

    async def _one(host: str) -> tuple[str, list[dict[str, Any]]]:
        async with semaphore:
            if rate_delay_ms > 0:
                await asyncio.sleep(rate_delay_ms / 1000.0)
            results = await port_scan(host, ports=ports, timeout=timeout, concurrency=concurrency)
            return host, [
                {"port": r.port, "state": r.state, "banner": r.banner}
                for r in results
                if r.state == "open"
            ]

    pairs = await asyncio.gather(*(_one(host) for host in hosts))
    return dict(pairs)


async def _run_scan(
    specs: list[str],
    *,
    ports: list[int] | None,
    max_hosts: int,
    concurrency: int,
    timeout: float,
    rate_delay_ms: int,
    profile: str | None,
    force: bool,
) -> dict[str, Any]:
    """Shared body of ``scan_targets`` and ``mass_scan``."""
    if not specs or not [s for s in specs if s and s.strip()]:
        return {"error": "no targets given", "targets": []}
    cap = max_hosts
    try:
        targets = expand_target_specs(specs, max_hosts=cap)
    except TargetExpansionError as exc:
        # ``force`` is the operator's explicit "yes, sweep big": one bounded
        # retry at the hard ceiling. It widens the *expansion* cap only —
        # RoE verdicts are unaffected.
        if not force:
            return {
                "error": str(exc),
                "targets": [],
                "hint": "raise max_hosts (or pass force=true) or narrow the target list",
            }
        log.warning("mass scan: force widens expansion to the %d cap (%s)", MAX_EXPANSION, exc)
        cap = MAX_EXPANSION
        try:
            targets = expand_target_specs(specs, max_hosts=cap)
        except TargetExpansionError as exc2:
            return {"error": str(exc2), "targets": []}
    rules = load_roe_rules()
    allowed, refused = _scan_verdicts(targets, rules, profile)
    concurrency, rate_delay_ms = _roe_pacing(rules, concurrency, rate_delay_ms)
    per_host: dict[str, list[dict[str, Any]]] = {}
    if allowed:
        per_host = await _scan_hosts(allowed, ports, concurrency, timeout, rate_delay_ms)
    open_count = sum(len(ports_) for ports_ in per_host.values())
    return {
        "requested": len(specs),
        "expanded_hosts": len(targets),
        "scanned": len(allowed),
        "refused": refused,
        "open_ports": open_count,
        "results": [{"host": host, "open": per_host.get(host, [])} for host in allowed],
        "pacing": {"concurrency": concurrency, "delay_ms": rate_delay_ms},
    }


@tool
async def scan_targets(
    targets: Annotated[
        str,
        Field(description="Targets: hosts, URLs, CIDRs, ranges or @file — comma/space separated."),
    ],
    ports: Annotated[
        str | None,
        Field(description="Optional port spec, e.g. '80,443' or '1-1024'. Default: common ports."),
    ] = None,
    concurrency: Annotated[int, Field(ge=1, le=2000)] = 200,
    timeout: Annotated[float, Field(gt=0, le=60)] = 2.0,
    rate_delay_ms: Annotated[int, Field(ge=0, le=10_000)] = 0,
    profile: Annotated[
        str | None,
        Field(
            description="Scan profile override: 'standard' or 'unrestricted' (operator authorization required)."
        ),
    ] = None,
) -> str:
    """TCP-connect scan one or more targets under the engagement RoE.

    WHEN TO USE: the operator asks to scan specific hosts, URLs, CIDRs or a
    target list. Expands the target spec (CIDR / range / list / ``@file``),
    checks every host against the engagement RoE *before* any socket is
    opened (the session scan profile applies), then scans concurrently and
    grabs banners from open ports.

    Args:
        targets: Target spec list — hosts, URLs (collapsed to host), CIDRs,
            inclusive ``ip-ip`` ranges, or ``@path`` file with one target per
            line. Comma/space/newline separated.
        ports: Optional port spec (``"80,443"`` / ``"1-1024"``). Omit for the
            common-ports default.
        concurrency: Maximum simultaneous connections.
        timeout: Per-connection timeout in seconds.
        rate_delay_ms: Optional delay between connection attempts (politeness).
        profile: Optional scan-profile override — ``unrestricted`` scans
            operator-supplied targets that are not in the RoE; only pass it
            when the operator explicitly asked for it.

    Returns:
        JSON string: per-host open ports, refused hosts with RoE reason codes,
        pacing actually applied.
    """
    port_list: list[int] | None = None
    if ports:
        from decepticon.tools.network.scanners import parse_port_spec

        port_list = parse_port_spec(ports)
        if not port_list:
            return _j({"error": f"invalid port spec: {ports!r}", "targets": []})
    return _j(
        await _run_scan(
            [targets],
            ports=port_list,
            max_hosts=DEFAULT_MAX_HOSTS,
            concurrency=concurrency,
            timeout=timeout,
            rate_delay_ms=rate_delay_ms,
            profile=profile,
            force=False,
        )
    )


@tool
async def mass_scan(
    targets: Annotated[
        str, Field(description="Targets to expand and scan: CIDRs, ranges, hosts, @file lists.")
    ],
    ports: Annotated[
        str | None,
        Field(description="Optional port spec, e.g. '80,443' or '1-1024'. Default: common ports."),
    ] = None,
    max_hosts: Annotated[int, Field(ge=1, le=65_536)] = DEFAULT_MAX_HOSTS,
    force: Annotated[
        bool,
        Field(
            description="True = operator-approved big sweep: retry over-cap expansion at the 65536-host ceiling."
        ),
    ] = False,
    concurrency: Annotated[int, Field(ge=1, le=5000)] = 500,
    timeout: Annotated[float, Field(gt=0, le=60)] = 2.0,
    rate_delay_ms: Annotated[int, Field(ge=0, le=10_000)] = 0,
    profile: Annotated[
        str | None, Field(description="Scan profile override: 'standard' or 'unrestricted'.")
    ] = None,
) -> str:
    """Mass-scan: expand CIDRs / ranges / target files and sweep them.

    WHEN TO USE: the operator asks for a sweep over a network block, a range,
    or a list of hosts (e.g. "scan 10.0.0.0/24", "sweep the DMZ",
    "scan every host in targets.txt"). Expansion is hard-capped at
    ``max_hosts``; every host is RoE-checked before any connection, and the
    report explains each refused host. Prefer ``scan_targets`` for a handful
    of hosts; use this for blocks and lists.

    Args:
        targets: Target spec list — CIDRs (``10.0.0.0/24``), inclusive IP
            ranges (``10.0.0.10-20`` — full form
            ``10.0.0.10-10.0.0.20`` also accepted), hosts, URLs, or ``@path``
            files with one target per line.
        ports: Optional port spec (``"80,443"`` / ``"1-1024"``).
        max_hosts: Expansion cap. Refuses (loudly, with the count) above it.
        force: Operator-explicit big sweep: when expansion exceeds
            ``max_hosts``, retry once at the hard ceiling (65 536 hosts).
            Never bypasses the RoE — scope verdicts always apply.
        concurrency: Maximum concurrent connections across the whole sweep.
        timeout: Per-connection timeout in seconds.
        rate_delay_ms: Optional inter-request delay (RoE pacing may raise it).
        profile: Optional scan-profile override ('unrestricted' = scan
            operator-supplied unscoped targets; operator authorization
            required).

    Returns:
        JSON string: expansion counts, per-host open ports, refused hosts with
        reason codes, pacing applied.
    """
    port_list: list[int] | None = None
    if ports:
        from decepticon.tools.network.scanners import parse_port_spec

        port_list = parse_port_spec(ports)
        if not port_list:
            return _j({"error": f"invalid port spec: {ports!r}", "targets": []})
    return _j(
        await _run_scan(
            [targets],
            ports=port_list,
            max_hosts=max_hosts,
            concurrency=concurrency,
            timeout=timeout,
            rate_delay_ms=rate_delay_ms,
            profile=profile,
            force=force,
        )
    )


SCAN_TOOLS = [scan_targets, mass_scan]

__all__ = ["SCAN_TOOLS", "scan_targets", "mass_scan"]
