"""Host-only trusted authorization state outside the agent-writable workspace.

``plan/roe.json`` and ``approvals/`` live in the engagement workspace that a
shared-workspace sandbox can write. When trusted state is configured, the
runtime reads the approved RoE from a host-owned directory mounted only into
the runtime containers, and requires the workspace copy to match those exact
bytes. The workspace copy is never authority.

Configuration:

- ``DECEPTICON_TRUSTED_STATE_DIR``: explicit per-engagement trusted directory
  (highest priority; mainly for tests and embedders).
- ``DECEPTICON_TRUSTED_STATE_ROOT``: trusted root; the engagement directory is
  selected by ``DECEPTICON_RUNTIME_ENGAGEMENT`` (bound launcher mode), by the
  ``/workspace/<engagement>`` contract (raw Compose), or by a stable digest of
  a host-side workspace path (library use).

With neither variable set, callers keep the legacy workspace-only behaviour.
The shipped Compose stack and launcher always configure trusted state.
"""

from __future__ import annotations

import hashlib
import os
import re
import stat
import tempfile
from pathlib import Path

TRUSTED_STATE_ROOT_ENV = "DECEPTICON_TRUSTED_STATE_ROOT"
TRUSTED_STATE_DIR_ENV = "DECEPTICON_TRUSTED_STATE_DIR"
BOUND_ENGAGEMENT_ENV = "DECEPTICON_RUNTIME_ENGAGEMENT"
MAX_ROE_BYTES = 1024 * 1024

_ENGAGEMENT_LABEL_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$")


class TrustedStateError(RuntimeError):
    """Trusted authorization state is missing, unreadable, or inconsistent."""


class RoeTooLargeError(TrustedStateError):
    """The RoE exceeds the shared 1 MiB input limit."""


def trusted_state_enabled() -> bool:
    """True when a trusted-state location is configured."""
    return TRUSTED_STATE_ROOT_ENV in os.environ or TRUSTED_STATE_DIR_ENV in os.environ


def _configured_location(key: str) -> str | None:
    value = os.environ.get(key)
    if value is None:
        return None
    value = value.strip()
    if not value or not Path(value).is_absolute():
        raise TrustedStateError(f"{key} must be a nonempty absolute path")
    return value


def _valid_label(value: str) -> bool:
    return bool(_ENGAGEMENT_LABEL_RE.match(value))


def _workspace_key(workspace_path: str) -> str:
    bound = (
        os.environ.get(BOUND_ENGAGEMENT_ENV, "").strip()
        or os.environ.get("DECEPTICON_TRUSTED_ENGAGEMENT", "").strip()
    )
    if bound:
        if not _valid_label(bound):
            raise TrustedStateError("Invalid engagement binding for trusted state")
        return bound
    normalized = str(workspace_path).replace("\\", "/").rstrip("/") or "/"
    if normalized.startswith("/workspace/"):
        name = normalized[len("/workspace/") :]
        if "/" not in name and _valid_label(name):
            return name
        raise TrustedStateError("Workspace is not a valid engagement binding for trusted state")
    if normalized == "/workspace":
        raise TrustedStateError(
            "Trusted state for /workspace requires DECEPTICON_RUNTIME_ENGAGEMENT"
        )
    canonical = os.path.realpath(os.path.abspath(str(workspace_path)))
    host_path = Path(canonical)
    if host_path.parent.name == "workspace" and _valid_label(host_path.name):
        return host_path.name
    return hashlib.sha256(canonical.encode("utf-8")).hexdigest()


def trusted_state_dir(workspace_path: str | None) -> Path | None:
    """Return this engagement's trusted directory, or None when not configured."""
    explicit = _configured_location(TRUSTED_STATE_DIR_ENV)
    root = _configured_location(TRUSTED_STATE_ROOT_ENV)
    if explicit is not None:
        return Path(explicit)
    if root is None:
        return None
    if not workspace_path:
        raise TrustedStateError("Trusted state requires an engagement workspace path")
    return Path(root) / _workspace_key(str(workspace_path))


def trusted_roe_path(workspace_path: str | None) -> Path | None:
    """Return the trusted ``roe.json`` path, or None when not configured."""
    directory = trusted_state_dir(workspace_path)
    return None if directory is None else directory / "roe.json"


def trusted_approvals_dir(workspace_path: str | None) -> Path | None:
    """Return the trusted ``approvals/`` directory, or None when not configured."""
    directory = trusted_state_dir(workspace_path)
    return None if directory is None else directory / "approvals"


def _workspace_roe_path(workspace_path: str | None) -> Path:
    if not workspace_path:
        raise TrustedStateError("RoE requires an engagement workspace path")
    return Path(str(workspace_path)) / "plan" / "roe.json"


def _read_regular_bytes(path: Path) -> bytes:
    flags = os.O_RDONLY | getattr(os, "O_NONBLOCK", 0) | getattr(os, "O_NOFOLLOW", 0)
    descriptor = os.open(path, flags)
    with os.fdopen(descriptor, "rb") as opened:
        info = os.fstat(opened.fileno())
        if not stat.S_ISREG(info.st_mode):
            raise TrustedStateError(f"Refusing non-regular RoE path: {path}")
        if info.st_size > MAX_ROE_BYTES:
            raise RoeTooLargeError("RoE exceeds the 1 MiB limit; reduce plan/roe.json")
        raw = opened.read(MAX_ROE_BYTES + 1)
        if len(raw) > MAX_ROE_BYTES:
            raise RoeTooLargeError("RoE exceeds the 1 MiB limit; reduce plan/roe.json")
        return raw


def read_roe_bytes(workspace_path: str | None) -> bytes:
    """Return the enforced RoE bytes.

    When trusted state is configured, the trusted copy is authority and the
    workspace copy must exist and equal it byte-for-byte; a missing, unreadable
    or modified workspace copy is a hard failure (fail-closed). Without trusted
    state configured this preserves the legacy workspace read.
    """
    if not trusted_state_enabled():
        return _read_regular_bytes(_workspace_roe_path(workspace_path))
    trusted_path = trusted_roe_path(workspace_path)
    if trusted_path is None:
        raise TrustedStateError("Trusted state location is not configured")
    try:
        trusted = _read_regular_bytes(trusted_path)
    except OSError as exc:
        raise TrustedStateError(f"Trusted RoE is missing or unreadable: {trusted_path}") from exc
    try:
        workspace = _read_regular_bytes(_workspace_roe_path(workspace_path))
    except RoeTooLargeError:
        raise
    except (OSError, TrustedStateError) as exc:
        raise TrustedStateError("Workspace plan/roe.json is missing or unreadable") from exc
    if workspace != trusted:
        raise TrustedStateError("Workspace plan/roe.json differs from the trusted approved RoE")
    return trusted


def publish_trusted_roe(
    workspace_path: str,
    payload: bytes,
    *,
    overwrite: bool = False,
) -> None:
    """Create or update the trusted RoE copy from an operator provisioning path.

    No-op when trusted state is not configured. The write is atomic, private,
    and (unless ``overwrite`` is set for draft scope edits) create-only.
    """
    if not trusted_state_enabled():
        return
    if len(payload) > MAX_ROE_BYTES:
        raise RoeTooLargeError("RoE exceeds the 1 MiB limit; reduce plan/roe.json")
    destination = trusted_roe_path(workspace_path)
    if destination is None:
        raise TrustedStateError("Trusted state location is not configured")
    parent = destination.parent
    parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    if destination.is_symlink():
        raise TrustedStateError(f"Refusing symlinked trusted RoE path: {destination}")
    if destination.exists() and not overwrite:
        if _read_regular_bytes(destination) == payload:
            return
        raise TrustedStateError(
            "Trusted RoE already exists with different bytes; refusing to overwrite authorization"
        )
    with tempfile.NamedTemporaryFile(dir=parent, prefix=".roe-", delete=False) as staged:
        staged_path = Path(staged.name)
        try:
            staged.write(payload)
            staged.flush()
            os.fsync(staged.fileno())
            os.chmod(staged_path, 0o600)
        except BaseException:
            staged_path.unlink(missing_ok=True)
            raise
    try:
        if overwrite:
            os.replace(staged_path, destination)
        else:
            try:
                os.link(staged_path, destination)
            except FileExistsError:
                if _read_regular_bytes(destination) != payload:
                    raise TrustedStateError(
                        "Trusted RoE already exists with different bytes; "
                        "refusing to overwrite authorization"
                    ) from None
    finally:
        staged_path.unlink(missing_ok=True)
