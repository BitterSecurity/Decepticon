#!/bin/bash
# Preserve legacy host workspace permissions only for the root-run service.
if [ "$(id -u)" -eq 0 ]; then
    chmod -R 777 /workspace 2>/dev/null || true
    umask 0000
else
    export HOME=/workspace
    umask 0022
fi

# HTTP daemon mode (default ON). The container runs the FastAPI sandbox
# server on ``localhost:9999`` for every deployment target — dev,
# local-docker, GCE Spot VMs, and Cloud Run multi-container. The agent
# process (HTTPSandbox in decepticon/backends/http_sandbox.py) talks to
# it over HTTP. The previous default of ``0`` (tail -f keep-alive) is
# kept as an opt-out for legacy ``docker exec`` workflows: set
# ``SANDBOX_DAEMON=0`` to disable the daemon.
if [ "${SANDBOX_DAEMON:-1}" = "1" ]; then
    # The daemon executes arbitrary commands for every agent tool call. Without
    # a bearer token, any peer on sandbox-net (C2 workload, target container)
    # could reach port 9999 and run commands. Refuse to start rather than
    # silently accepting unauthenticated execution.
    if [ -z "${SANDBOX_TOKEN:-}" ]; then
        echo "sandbox: SANDBOX_TOKEN is required (run 'decepticon onboard' or the" >&2
        echo "sandbox: migration at first 'decepticon start' to generate it)." >&2
        exit 1
    fi
    exec python3 -m decepticon_sandbox.server
fi

exec "$@"
