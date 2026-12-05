"""OpenShell policy for public web tools, separate from engagement execution."""

from __future__ import annotations

import hashlib
import ipaddress
import json
from dataclasses import dataclass


@dataclass(frozen=True)
class CompiledWebPolicy:
    policy: dict
    canonical_hash: str


# Exclude non-public IPv4 space, including documentation, carrier NAT and the
# 198.18/15 addresses OpenShell uses for policy DNS inside the sandbox.
_BLOCKED_IPV4 = (
    "0.0.0.0/8",
    "10.0.0.0/8",
    "100.64.0.0/10",
    "127.0.0.0/8",
    "169.254.0.0/16",
    "172.16.0.0/12",
    "192.0.0.0/24",
    "192.0.2.0/24",
    "192.88.99.0/24",
    "192.168.0.0/16",
    "198.18.0.0/15",
    "198.51.100.0/24",
    "203.0.113.0/24",
    "224.0.0.0/4",
    "240.0.0.0/4",
)


def public_ipv4_cidrs() -> tuple[str, ...]:
    """Return a deterministic public IPv4 allowlist for hostless endpoints."""
    allowed = [ipaddress.IPv4Network("0.0.0.0/0")]
    for denied_text in _BLOCKED_IPV4:
        denied = ipaddress.IPv4Network(denied_text)
        remaining = []
        for network in allowed:
            if denied.subnet_of(network):
                remaining.extend(network.address_exclude(denied))
            elif not network.subnet_of(denied):
                remaining.append(network)
        allowed = remaining
    return tuple(str(network) for network in sorted(allowed, key=lambda n: int(n.network_address)))


def compile_public_web_policy() -> CompiledWebPolicy:
    """Allow read-only HTTP(S) to public IPv4 addresses from the web sandbox."""
    policy = {
        "version": 1,
        "filesystem_policy": {
            "include_workdir": True,
            "read_write": ["/dev/ptmx", "/dev/tty", "/dev/pts"],
        },
        "network_policies": {
            "public_web": {
                "name": "public-web-read",
                "endpoints": [
                    {
                        "allowed_ips": list(public_ipv4_cidrs()),
                        "ports": [80, 443],
                        "protocol": "rest",
                        "enforcement": "enforce",
                        "access": "read-only",
                    }
                ],
                "binaries": [
                    {"path": "/usr/bin/python3.*"},
                    {"path": "/usr/local/bin/yt-dlp"},
                    {"path": "/usr/bin/node"},
                    {"path": "/usr/bin/chromium"},
                    {"path": "/usr/lib/chromium/chromium"},
                ],
            }
        },
    }
    canonical = json.dumps(policy, sort_keys=True, separators=(",", ":")).encode()
    return CompiledWebPolicy(policy=policy, canonical_hash=hashlib.sha256(canonical).hexdigest())
