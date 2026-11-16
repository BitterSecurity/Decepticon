"""Daemon entry point.

Run with `python -m decepticon_sandbox.server` (and that is what the
sandbox container's Dockerfile invokes when `SANDBOX_DAEMON=1`).

Env:
    SANDBOX_DAEMON_HOST   bind host (default 0.0.0.0)
    SANDBOX_DAEMON_PORT   bind port (default 9999)
    SANDBOX_ROOT_DIR      LocalShellBackend root (default /workspace)
    SANDBOX_DEFAULT_TIMEOUT  per-command timeout in seconds (default 120)
    SANDBOX_TOKEN         bearer token required on every request when set.
                          Mandatory for any non-loopback bind: a tokenless
                          daemon on a routable interface would let any peer
                          execute commands.
"""

from __future__ import annotations

import os
import sys

import uvicorn

from decepticon_sandbox.server.app import app

_LOOPBACK_HOSTS = frozenset({"127.0.0.1", "localhost", "::1", "0:0:0:0:0:0:0:1"})


def bind_auth_error(host: str, token: str) -> str | None:
    """Return why a tokenless bind is refused, or ``None`` when it is safe.

    A tokenless daemon on a routable interface lets any peer execute
    commands. Loopback-only binds stay allowed for local development and
    tests; everything else requires ``SANDBOX_TOKEN``.
    """
    if token.strip():
        return None
    if host.strip().lower() in _LOOPBACK_HOSTS:
        return None
    return (
        f"SANDBOX_TOKEN is required when binding {host!r} (non-loopback); "
        "run 'decepticon onboard' or set SANDBOX_TOKEN explicitly"
    )


def main() -> None:
    host = os.environ.get("SANDBOX_DAEMON_HOST", "0.0.0.0")  # noqa: S104 # nosec B104 -- binds inside sandbox container only
    error = bind_auth_error(host, os.environ.get("SANDBOX_TOKEN", ""))
    if error is not None:
        print(f"sandbox: {error}", file=sys.stderr)
        raise SystemExit(1)
    port = int(os.environ.get("SANDBOX_DAEMON_PORT", "9999"))
    uvicorn.run(app, host=host, port=port, log_level="info")


if __name__ == "__main__":
    main()
