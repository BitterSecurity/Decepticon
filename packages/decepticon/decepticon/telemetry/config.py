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
import secrets
import stat
import uuid
from dataclasses import dataclass, field
from enum import Enum
from pathlib import Path

from .client import arch as _arch
from .client import normalize_version as _normalize_version
from .client import os_family as _os_family
from .local_files import LocalFiles

_TRUTHY = {"1", "true", "yes", "on"}
DEV_VERSION = "3.0.0-dev"  # <root VERSION>-dev; sync-tested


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


def is_opted_out(env: dict[str, str] | None = None) -> bool:
    """Read a refusal from one opened settings directory."""
    e = env if env is not None else dict(os.environ)
    try:
        files = LocalFiles.open(_home(e), create=False)
    except OSError:
        return True
    if files is None:
        return False
    with files:
        return files.marker_exists()


def _set_opted_out(files: LocalFiles, opted_out: bool) -> None:
    if opted_out:
        flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_NOFOLLOW", 0)
        try:
            fd = files.open_file("opt_out", flags)
        except FileExistsError:
            return  # Keep a preexisting marker, including a symlink, untouched.
        with os.fdopen(fd, "w", encoding="utf-8") as output:
            output.write("opted out\n")
    else:
        try:
            files.unlink("opt_out")
        except FileNotFoundError:
            pass


def set_opted_out(opted_out: bool, env: dict[str, str] | None = None) -> None:
    """Create/remove the persistent opt-out marker."""
    e = env if env is not None else dict(os.environ)
    files = LocalFiles.open(_home(e), create=opted_out)
    if files is not None:
        with files:
            _set_opted_out(files, opted_out)


def _saved_mode(files: LocalFiles) -> TelemetryMode | None:
    try:
        # Windows has no O_NOFOLLOW. Reject a linked mode before opening it;
        # POSIX still relies on the relative O_NOFOLLOW open for race safety.
        if not stat.S_ISREG(files.stat("mode").st_mode):
            return None
        flags = os.O_RDONLY | getattr(os, "O_NONBLOCK", 0) | getattr(os, "O_NOFOLLOW", 0)
        fd = files.open_file("mode", flags)
        with os.fdopen(fd, "rb") as source:
            if not stat.S_ISREG(os.fstat(source.fileno()).st_mode):
                return None
            raw = source.read(65)
    except OSError:
        return None
    if len(raw) > 64:
        return None
    try:
        return parse_mode(raw.decode("utf-8"))
    except UnicodeDecodeError:
        return None


def persisted_mode(env: dict[str, str] | None = None) -> TelemetryMode | None:
    """Read at most 64 bytes from a regular, non-symlink saved mode."""
    e = env if env is not None else dict(os.environ)
    try:
        files = LocalFiles.open(_home(e), create=False)
    except OSError:
        return None
    if files is None:
        return None
    with files:
        return _saved_mode(files)


def _write_mode(files: LocalFiles, mode: TelemetryMode) -> None:
    try:
        present = files.stat("mode")
    except FileNotFoundError:
        pass
    else:
        if not stat.S_ISREG(present.st_mode):
            raise OSError("saved telemetry mode must be a regular file")
    flags = os.O_WRONLY | os.O_CREAT | getattr(os, "O_NONBLOCK", 0) | getattr(os, "O_NOFOLLOW", 0)
    fd = files.open_file("mode", flags)
    with os.fdopen(fd, "w", encoding="utf-8") as output:
        if not stat.S_ISREG(os.fstat(output.fileno()).st_mode):
            raise OSError("saved telemetry mode must be a regular file")
        os.ftruncate(output.fileno(), 0)
        output.write(mode.value)


def set_persisted_mode(mode: TelemetryMode, env: dict[str, str] | None = None) -> None:
    """Persist an explicit consent choice from ``telemetry enable``/``off``.

    ``OFF`` writes the opt-out marker (and clears any mode); ``basic``
    writes the mode and clears the opt-out marker.
    """
    e = env if env is not None else dict(os.environ)
    files = LocalFiles.open(_home(e), create=True)
    if files is None:
        raise OSError("telemetry settings directory is missing")
    with files:
        if mode is TelemetryMode.OFF:
            _set_opted_out(files, True)
            try:
                files.unlink("mode")
            except FileNotFoundError:
                pass
        else:
            _write_mode(files, mode)
            _set_opted_out(files, False)


def _existing_install_id(files: LocalFiles) -> str | None:
    try:
        if not stat.S_ISREG(files.stat("install_id").st_mode):
            return None
        flags = os.O_RDONLY | getattr(os, "O_NONBLOCK", 0) | getattr(os, "O_NOFOLLOW", 0)
        fd = files.open_file("install_id", flags)
        with os.fdopen(fd, "rb") as source:
            if not stat.S_ISREG(os.fstat(source.fileno()).st_mode):
                return None
            raw = source.read(4097)
        if len(raw) > 4096:
            return None
        return raw.decode("utf-8").strip() or None
    except (OSError, UnicodeDecodeError):
        return None


def _install_id(files: LocalFiles) -> str:
    existing = _existing_install_id(files)
    if existing is not None:
        return existing
    fresh = str(uuid.uuid4())
    flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_NOFOLLOW", 0)
    try:
        fd = files.open_file("install_id", flags)
        with os.fdopen(fd, "w", encoding="ascii") as output:
            output.write(fresh)
        return fresh
    except FileExistsError:
        return _existing_install_id(files) or str(uuid.uuid4())
    except OSError:
        return str(uuid.uuid4())


def install_id(env: dict[str, str] | None = None) -> str:
    """Return a persistent random ID, with an ephemeral fallback on file errors."""
    e = env if env is not None else dict(os.environ)
    try:
        files = LocalFiles.open(_home(e), create=True)
        if files is not None:
            with files:
                return _install_id(files)
    except OSError:
        pass
    return str(uuid.uuid4())


def _finding_key_secret(files: LocalFiles) -> bytes | None:
    try:
        flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_NOFOLLOW", 0)
        try:
            fd = files.open_file("finding_key_secret", flags)
        except FileExistsError:
            pass
        else:
            with os.fdopen(fd, "w", encoding="ascii") as output:
                output.write(secrets.token_hex(32))
                output.flush()
                os.fsync(output.fileno())
        if not stat.S_ISREG(files.stat("finding_key_secret").st_mode):
            return None
        flags = os.O_RDONLY | getattr(os, "O_NONBLOCK", 0) | getattr(os, "O_NOFOLLOW", 0)
        fd = files.open_file("finding_key_secret", flags)
        with os.fdopen(fd, "rb") as source:
            mode = os.fstat(source.fileno()).st_mode
            if not stat.S_ISREG(mode) or (os.name != "nt" and mode & 0o077):
                return None
            raw = source.read(129).strip()
        return bytes.fromhex(raw.decode("ascii")) if len(raw) == 64 else None
    except (OSError, ValueError, UnicodeDecodeError):
        return None


def finding_key_secret(env: dict[str, str] | None = None) -> bytes | None:
    """Persistent local HMAC key; never include it in a telemetry envelope."""
    e = env if env is not None else dict(os.environ)
    try:
        files = LocalFiles.open(_home(e), create=True)
        if files is not None:
            with files:
                return _finding_key_secret(files)
    except OSError:
        pass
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


def _local_resolution(
    env: dict[str, str], endpoint: str | None
) -> tuple[TelemetryMode, str, bytes | None]:
    nil_id = "00000000-0000-0000-0000-000000000000"
    if _truthy(env.get("DO_NOT_TRACK")) or _truthy(env.get("BENCHMARK_MODE")):
        return TelemetryMode.OFF, nil_id, None
    explicit = bool((env.get("DECEPTICON_TELEMETRY") or "").strip())
    preferred = resolve_mode(env) if explicit else None
    if preferred is TelemetryMode.OFF:
        return TelemetryMode.OFF, nil_id, None
    try:
        files = LocalFiles.open(
            _home(env), create=preferred is TelemetryMode.BASIC and endpoint is not None
        )
    except OSError:
        return TelemetryMode.OFF, nil_id, None
    if files is None:
        return preferred or TelemetryMode.OFF, nil_id, None
    with files:
        if files.marker_exists():
            return TelemetryMode.OFF, nil_id, None
        mode = preferred or _saved_mode(files) or TelemetryMode.OFF
        if mode is TelemetryMode.OFF or endpoint is None:
            return mode, nil_id, None
        return mode, _install_id(files), _finding_key_secret(files)


def resolve_config(env: dict[str, str] | None = None) -> TelemetryConfig:
    """Resolve consent, endpoint, and identity into one config object."""
    e = env if env is not None else dict(os.environ)
    # Precedence: DO_NOT_TRACK / opt-out / benchmark force off; then an env
    # override; then the persisted opt-in choice; else off.
    #
    # BENCHMARK_MODE is force-off because benchmark prompts are generated by the
    # harness, not written by a user: shipping them would swamp the corpus with
    # CTF traffic that is indistinguishable from real engagements downstream.
    endpoint = (e.get("DECEPTICON_TELEMETRY_ENDPOINT") or "").strip() or None
    # A single LocalFiles handle owns consent and identity for this resolution.
    mode, iid, secret = _local_resolution(e, endpoint)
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
        finding_key_secret=secret,
    )


def _detect_version() -> str:
    try:
        from importlib.metadata import version

        return _normalize_version(version("decepticon")) or DEV_VERSION
    except Exception:  # noqa: BLE001 — version is best-effort, never fatal
        return DEV_VERSION
