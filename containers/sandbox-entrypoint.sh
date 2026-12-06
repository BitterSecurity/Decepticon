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
    exec python3 -m decepticon_sandbox.server
fi

exec "$@"
