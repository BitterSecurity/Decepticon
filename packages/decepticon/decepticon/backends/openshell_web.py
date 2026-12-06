"""Run public web tools in a separate, policy-verified OpenShell sandbox."""

from __future__ import annotations

import threading
from pathlib import Path
from typing import Sequence

from decepticon.backends.http_transport import SandboxError
from decepticon.backends.openshell_local import (
    _attach_or_create,
    _client,
    _generation_token,
    _openshell_workspace,
    _verified_runtime,
)
from decepticon.backends.public_web_policy import compile_public_web_policy
from decepticon.middleware.policy_compiler import sandbox_binding_digest, sandbox_name

_create_lock = threading.Lock()
_ENGINE_COMMAND = ("/usr/bin/python3", "-I", "-m", "decepticon_sandbox.web")


def execute_public_web(argv: Sequence[str], *, workspace_path: str, timeout: int) -> str:
    """Execute a fixed web CLI command without giving the agent a shell."""
    compiled = compile_public_web_policy()
    workspace_path = str(Path(workspace_path).resolve())
    name = sandbox_name(
        workspace_path, compiled.canonical_hash, approval_hash=compiled.canonical_hash
    )
    binding = sandbox_binding_digest(
        workspace_path, compiled.canonical_hash, approval_hash=compiled.canonical_hash
    )
    workspace = _openshell_workspace()

    with _client() as client:
        with _create_lock:
            ref = _attach_or_create(client, name, workspace, compiled, binding_digest=binding)
        session = client.get_session(name, workspace=workspace)
        if session.id != ref.id:
            raise SandboxError("OpenShell web sandbox changed before execution")
        result = session.exec(
            [*_ENGINE_COMMAND, *argv],
            env={
                "DECEPTICON_MANAGED_SESSION": "1",
                "DECEPTICON_OPEN_WEB_SESSION": "1",
                "DECEPTICON_WORKSPACE_PATH": "",
                "INSANE_LEARN": "0",
            },
            timeout_seconds=timeout,
            no_login_shell=True,
        )
        after = _verified_runtime(client, name, workspace, compiled, binding_digest=binding)
        if after.id != ref.id or _generation_token(after) != _generation_token(ref):
            raise SandboxError("OpenShell web sandbox changed during execution")
        return result.stdout + result.stderr
