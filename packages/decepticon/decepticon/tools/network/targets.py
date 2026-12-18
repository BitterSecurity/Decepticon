"""Target-spec grammar for the scan tool surface.

One small, deterministic parser shared by ``scan_targets`` / ``mass_scan``
(and the ``decepticon-cli scan`` mass flags). It accepts everything an
operator naturally types as a scan target:

- hosts and URLs (``10.0.0.5``, ``app.example.com``, ``https://app/``),
- CIDRs (``10.0.0.0/24``),
- inclusive IP ranges (``10.0.0.10-10.0.0.20``),
- embedded lists (``a, b``, newline separated),
- ``@path/to/file`` — one spec per line, ``#`` comments and blanks skipped.

Hosts, not URLs, reach the scanner: URL-ish specs collapse to their hostname
through :func:`decepticon_core.types.roe.normalize_scope_target` — the same
normalization the RoE uses, so there is exactly one target grammar in the
stack. Expansion is deduped and order-preserving, and bounded: CIDRs and
ranges expand only up to ``max_hosts`` (an over-large network raises
:class:`TargetExpansionError` rather than silently scanning the internet).
"""

from __future__ import annotations

import ipaddress
from pathlib import Path
from urllib.parse import urlsplit

from decepticon_core.types.roe import normalize_scope_target, split_scope_targets

#: Upper bound for a single CIDR/range expansion attempt. ``/0`` would be
#: 2**32 addresses; refuse rather than materialize.
MAX_EXPANSION = 65_536

#: Default cap applied by callers that do not supply their own.
DEFAULT_MAX_HOSTS = 256


class TargetExpansionError(ValueError):
    """A target spec expanded to more hosts than the caller allows."""


def _is_ip(spec: str) -> bool:
    try:
        ipaddress.ip_address(spec)
    except ValueError:
        return False
    return True


def _expand_pair(spec: str) -> list[str]:
    """Expand one CIDR or ``ip-ip`` range spec to concrete addresses."""
    if "-" in spec:
        left, _, right = spec.partition("-")
        left, right = left.strip(), right.strip()
        # A plain ``host-host`` string (e.g. "foo-bar.example.com") is not a
        # range: both endpoints must parse as IPs.
        if not _is_ip(left) or not _is_ip(right):
            return [spec]
        start, end = ipaddress.ip_address(left), ipaddress.ip_address(right)
        if start.version != end.version:
            raise TargetExpansionError(f"range {spec!r} mixes IPv4 and IPv6")
        if int(end) < int(start):
            raise TargetExpansionError(f"range {spec!r} ends before it starts")
        count = int(end) - int(start) + 1
        if count > MAX_EXPANSION:
            raise TargetExpansionError(
                f"range {spec!r} covers {count} addresses over the {MAX_EXPANSION} cap"
            )
        return [str(ipaddress.ip_address(int(start) + i)) for i in range(count)]
    try:
        network = ipaddress.ip_network(spec, strict=False)
    except ValueError:
        return [spec]
    if network.num_addresses > MAX_EXPANSION:
        raise TargetExpansionError(
            f"CIDR {spec!r} covers {network.num_addresses} addresses over the {MAX_EXPANSION} cap"
        )
    # hosts() yields every scannable address (a /32 yields itself; a /31
    # yields both endpoints; larger networks exclude network+broadcast).
    return [str(host) for host in network.hosts()]


def _host_of(spec: str) -> str:
    """Collapse a spec to a scan target host (URLs lose their path/scheme)."""
    if "://" in spec or spec.startswith("//"):
        try:
            host = urlsplit(spec).hostname or ""
        except ValueError:
            return ""
        return host.lower().rstrip(".")
    return normalize_scope_target(spec)


def read_target_file(path: str | Path, *, max_lines: int = MAX_EXPANSION) -> list[str]:
    """Read a ``@file`` target list: one spec per line, ``#`` comments allowed."""
    lines: list[str] = []
    for raw in Path(path).read_text(encoding="utf-8").splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        lines.append(line)
        if len(lines) >= max_lines:
            break
    return lines


def expand_target_specs(
    specs: list[str],
    *,
    max_hosts: int = DEFAULT_MAX_HOSTS,
) -> list[str]:
    """Expand a list of target specs to a deduped, order-preserving host list.

    CIDRs and IP ranges expand to concrete addresses (bounded by
    ``max_hosts`` across the *whole* call — a budget, not a per-spec limit);
    everything else collapses to its host form. ``@file`` specs are read and
    expanded in place. Raises :class:`TargetExpansionError` when expansion
    would exceed ``max_hosts`` or a range/CIDR is malformed or over-broad.
    """
    budget = max_hosts if max_hosts and max_hosts > 0 else DEFAULT_MAX_HOSTS
    out: dict[str, None] = {}

    def _add_expanded(item: str) -> None:
        for expanded in _expand_pair(item):
            host = _host_of(expanded)
            if not host:
                continue
            if host not in out:
                if len(out) >= budget:
                    raise TargetExpansionError(
                        f"target expansion exceeds max_hosts={budget}; "
                        "pass a larger --max-hosts or fewer targets"
                    )
                out[host] = None

    for fragment in split_scope_targets([s for s in specs if s]):
        if fragment.startswith("@"):
            for line in read_target_file(fragment[1:]):
                _add_expanded(line)
        else:
            _add_expanded(fragment)
    return list(out)
