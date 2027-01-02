"""Non-sensitive client metadata for telemetry, without consent or identity access."""

from __future__ import annotations

import platform
import re

_OS_FAMILIES = frozenset({"linux", "darwin", "windows"})
_SYS_MAP = {"Linux": "linux", "Darwin": "darwin", "Windows": "windows"}
_UNSTAMPED_VERSIONS = {"", "0.0.0", "dev", "latest"}
_DEV0_VERSION = re.compile(r"^(\d+\.\d+\.\d+)\.dev0$")


def os_family(env: dict[str, str]) -> str:
    """Host OS family for the telemetry envelope.

    The agent usually runs inside a Linux container, so ``platform.system()``
    reports ``Linux`` even on macOS/Windows hosts. The launcher writes the
    real family into ``DECEPTICON_HOST_OS``; only the three documented
    tokens are accepted. Anything else falls back to the process OS mapped
    onto the same allow-list (unknown → ``linux``), so a surprising value
    can never fail the gateway's strict ``os`` enum.
    """
    raw = (env.get("DECEPTICON_HOST_OS") or "").strip().lower()
    if raw in _OS_FAMILIES:
        return raw
    return _SYS_MAP.get(platform.system(), "linux")


def arch() -> str:
    """CPU architecture as a gateway-safe slug (e.g. ``x86_64``, ``arm64``).

    Returned verbatim only if it matches the gateway's ``arch`` slug pattern;
    otherwise empty so a surprising ``platform.machine()`` value can never fail
    the gateway's strict schema and drop the whole batch.
    """
    raw = (platform.machine() or "").lower()
    return raw if re.fullmatch(r"[a-z0-9][a-z0-9._-]{0,63}", raw) else ""


def normalize_version(raw: str | None) -> str:
    """Return a stamped version, or "" for unstamped/channel aliases.

    Source checkouts carry ``<latest-final>.dev0`` in package metadata
    (PEP 440 form of ``<latest-final>-dev``); Compose image tags may say
    ``latest`` and old builds may still send the bare ``0.0.0`` sentinel.
    Normalize all of those to the identifiable dev cohort instead of
    letting a sentinel masquerade as a release version (#2098).
    """
    value = (raw or "").strip().removeprefix("v")
    if value.lower() in _UNSTAMPED_VERSIONS:
        return ""
    return _DEV0_VERSION.sub(r"\1-dev", value)
