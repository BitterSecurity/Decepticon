"""Telemetry consent + configuration resolution.

Fresh launcher onboarding preselects sharing and writes
``DECEPTICON_TELEMETRY=basic`` if accepted, or ``off`` if declined.
The repository's ``.env.example`` sets ``off`` and supplies no endpoint.
The launcher's ``clients/launcher/internal/config/env.example`` sets ``basic``
and includes an endpoint. Without a configured or persisted mode, telemetry
defaults to ``off``. The one-time upgrade prompt defaults to declining sharing.
``DO_NOT_TRACK`` and ``decepticon-cli telemetry off`` force telemetry off. A stored
or configured value of ``research`` maps to ``basic``. Resolution is pure and
side-effect-free *except*
:func:`install_id` and :func:`finding_key_secret`, which mint local identities
only when telemetry is actually enabled.

Environment surface (documented in ``TELEMETRY.md``):

* ``DECEPTICON_TELEMETRY``          ``off`` | ``basic`` (``research`` maps to ``basic``)
* ``DO_NOT_TRACK``                  truthy → forces ``off`` (standard)
* ``DECEPTICON_TELEMETRY_ENDPOINT`` gateway URL; unset → effectively ``off``
* ``DECEPTICON_HOST_OS``            host OS family ``linux`` | ``darwin`` | ``windows``;
                                   unset/invalid falls back to ``platform.system()``
"""

from __future__ import annotations

import os
import platform
import re
import secrets
import stat
import uuid
from dataclasses import dataclass, field
from enum import Enum
from pathlib import Path

_TRUTHY = {"1", "true", "yes", "on"}
_OS_FAMILIES = frozenset({"linux", "darwin", "windows"})
_SYS_MAP = {"Linux": "linux", "Darwin": "darwin", "Windows": "windows"}
DEV_VERSION = "3.0.0-dev"  # <root VERSION>-dev; sync-tested
_UNSTAMPED_VERSIONS = {"", "0.0.0", "dev", "latest"}
_DEV0_VERSION = re.compile(r"^(\d+\.\d+\.\d+)\.dev0$")


class TelemetryMode(str, Enum):
    """How much the user consented to share.

    ``basic`` is structural events plus identifier-masked reasoning and
    trajectory capture. ``off`` ships nothing.
    """

    OFF = "off"
    BASIC = "basic"


def _truthy(raw: str | None) -> bool:
    return raw is not None and raw.strip().lower() in _TRUTHY


def parse_mode(raw: str | None) -> TelemetryMode | None:
    """Map a stored or configured token onto the two live modes."""
    value = (raw or "").strip().lower()
    if value == "off":
        return TelemetryMode.OFF
    if value in {"basic", "research"}:
        return TelemetryMode.BASIC
    return None


def resolve_mode(env: dict[str, str] | None = None) -> TelemetryMode:
    """Resolve the effective consent mode. Fail-closed: unknown → OFF."""
    e = env if env is not None else dict(os.environ)
    if _truthy(e.get("DO_NOT_TRACK")):
        return TelemetryMode.OFF
    return parse_mode(e.get("DECEPTICON_TELEMETRY") or "off") or TelemetryMode.OFF


def _home(env: dict[str, str]) -> Path:
    raw = env.get("DECEPTICON_HOME") or "~/.decepticon"
    return Path(raw).expanduser()


def _opt_out_marker(env: dict[str, str]) -> Path:
    return _home(env) / "telemetry" / "opt_out"


def is_opted_out(env: dict[str, str] | None = None) -> bool:
    """True when a persistent opt-out marker exists (``telemetry off``)."""
    e = env if env is not None else dict(os.environ)
    try:
        return _opt_out_marker(e).exists()
    except OSError:
        return False


def set_opted_out(opted_out: bool, env: dict[str, str] | None = None) -> None:
    """Create/remove the persistent opt-out marker."""
    e = env if env is not None else dict(os.environ)
    marker = _opt_out_marker(e)
    if opted_out:
        marker.parent.mkdir(parents=True, exist_ok=True)
        marker.write_text("opted out\n", encoding="utf-8")
    elif marker.exists():
        marker.unlink()


def _mode_file(env: dict[str, str]) -> Path:
    return _home(env) / "telemetry" / "mode"


def persisted_mode(env: dict[str, str] | None = None) -> TelemetryMode | None:
    """Read the persisted opt-in mode (``telemetry enable …``), if any."""
    e = env if env is not None else dict(os.environ)
    try:
        raw = _mode_file(e).read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError):
        return None
    return parse_mode(raw)


def set_persisted_mode(mode: TelemetryMode, env: dict[str, str] | None = None) -> None:
    """Persist an explicit consent choice from ``telemetry enable``/``off``.

    ``OFF`` writes the opt-out marker (and clears any mode); ``basic``
    writes the mode and clears the opt-out marker.
    """
    e = env if env is not None else dict(os.environ)
    mfile = _mode_file(e)
    if mode is TelemetryMode.OFF:
        set_opted_out(True, e)
        if mfile.exists():
            mfile.unlink()
        return
    set_opted_out(False, e)
    mfile.parent.mkdir(parents=True, exist_ok=True)
    mfile.write_text(mode.value, encoding="utf-8")


def install_id(env: dict[str, str] | None = None) -> str:
    """Return the persistent anonymous install id, minting one on first use.

    A random UUID (never machine/IP derived) stored under
    ``$DECEPTICON_HOME/telemetry/install_id``. If the path is unwritable we fall
    back to an ephemeral id so telemetry degrades rather than crashes.
    """
    e = env if env is not None else dict(os.environ)
    path = _home(e) / "telemetry" / "install_id"
    try:
        if path.exists():
            existing = path.read_text(encoding="utf-8").strip()
            if existing:
                return existing
        new_id = str(uuid.uuid4())
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(new_id, encoding="utf-8")
        return new_id
    except OSError:
        return str(uuid.uuid4())


def finding_key_secret(env: dict[str, str] | None = None) -> bytes | None:
    """Persistent local HMAC key; never include it in a telemetry envelope.

    Without a private, readable key, finding events still ship but omit the
    dedup identity. A public install/session ID cannot safely salt a numbered
    finding reference.
    """
    e = env if env is not None else dict(os.environ)
    path = _home(e) / "telemetry" / "finding_key_secret"
    try:
        path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        try:
            fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        except FileExistsError:
            pass
        else:
            with os.fdopen(fd, "w", encoding="ascii") as output:
                output.write(secrets.token_hex(32))
                output.flush()
                os.fsync(output.fileno())
        flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0)
        fd = os.open(path, flags)
        with os.fdopen(fd, "r", encoding="ascii") as source:
            mode = os.fstat(source.fileno()).st_mode
            if not stat.S_ISREG(mode) or (os.name != "nt" and mode & 0o077):
                return None
            raw = source.read().strip()
        return bytes.fromhex(raw) if len(raw) == 64 else None
    except (OSError, ValueError):
        return None


@dataclass(frozen=True, slots=True)
class TelemetryConfig:
    """Fully resolved telemetry settings for a process."""

    mode: TelemetryMode
    endpoint: str | None
    install_id: str
    version: str
    os_name: str
    # Non-identifying runtime dims (the gateway already forwards these). Defaults
    # keep existing constructors / the disabled no-op sink working unchanged.
    arch: str = ""
    py_version: str = ""
    finding_key_secret: bytes | None = field(default=None, repr=False)

    @property
    def enabled(self) -> bool:
        """Telemetry actually ships only with consent AND a destination."""
        return self.mode is not TelemetryMode.OFF and bool(self.endpoint)


def resolve_config(env: dict[str, str] | None = None) -> TelemetryConfig:
    """Resolve consent, endpoint, and identity into one config object."""
    e = env if env is not None else dict(os.environ)
    # Precedence: DO_NOT_TRACK / opt-out / benchmark force off; then an env
    # override; then the persisted opt-in choice; else off.
    #
    # BENCHMARK_MODE is force-off because benchmark prompts are generated by the
    # harness, not written by a user: shipping them would swamp the corpus with
    # CTF traffic that is indistinguishable from real engagements downstream.
    if _truthy(e.get("DO_NOT_TRACK")) or _truthy(e.get("BENCHMARK_MODE")) or is_opted_out(e):
        mode = TelemetryMode.OFF
    elif (e.get("DECEPTICON_TELEMETRY") or "").strip():
        mode = resolve_mode(e)
    else:
        mode = persisted_mode(e) or TelemetryMode.OFF
    endpoint = (e.get("DECEPTICON_TELEMETRY_ENDPOINT") or "").strip() or None
    # Only mint/read an install id when telemetry is actually on — keeps OFF
    # purely side-effect-free.
    iid = (
        install_id(e)
        if (mode is not TelemetryMode.OFF and endpoint)
        else "00000000-0000-0000-0000-000000000000"
    )
    return TelemetryConfig(
        mode=mode,
        endpoint=endpoint,
        install_id=iid,
        version=(
            _normalize_version(e.get("DECEPTICON_VERSION")) or DEV_VERSION
            if "DECEPTICON_VERSION" in e
            else _detect_version()
        ),
        os_name=_os_family(e),
        arch=_arch(),
        py_version=platform.python_version(),
        finding_key_secret=finding_key_secret(e)
        if mode is not TelemetryMode.OFF and endpoint
        else None,
    )


def _os_family(env: dict[str, str]) -> str:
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


def _arch() -> str:
    """CPU architecture as a gateway-safe slug (e.g. ``x86_64``, ``arm64``).

    Returned verbatim only if it matches the gateway's ``arch`` slug pattern;
    otherwise empty so a surprising ``platform.machine()`` value can never fail
    the gateway's strict schema and drop the whole batch.
    """
    raw = (platform.machine() or "").lower()
    return raw if re.fullmatch(r"[a-z0-9][a-z0-9._-]{0,63}", raw) else ""


def _normalize_version(raw: str | None) -> str:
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


def _detect_version() -> str:
    try:
        from importlib.metadata import version

        return _normalize_version(version("decepticon")) or DEV_VERSION
    except Exception:  # noqa: BLE001 — version is best-effort, never fatal
        return DEV_VERSION
