"""Exercise the Compose wrapper against a published LiteLLM image.

Usage: python tests/ci/verify_litellm_published_wrapper.py IMAGE
"""

from __future__ import annotations

import os
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
WRAPPER = ROOT / "config" / "litellm_compose_start.py"


def docker(*args: str, check: bool = True) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["docker", *args],
        check=check,
        capture_output=True,
        text=True,
    )


def run_wrapper(
    image: str, *extra: str, env: dict[str, str] | None = None
) -> subprocess.CompletedProcess[str]:
    command = [
        "run",
        "--rm",
        "--user",
        "0:0",
        "--mount",
        f"type=bind,source={WRAPPER},target=/app/litellm_compose_start.py,readonly",
        "--entrypoint",
        "python",
    ]
    for key, value in (env or {}).items():
        command.extend(["--env", f"{key}={value}"])
    command.extend([image, "/app/litellm_compose_start.py", *extra])
    return docker(*command, check=False)


def main(image: str) -> None:
    rejected = run_wrapper(image, env={"DECEPTICON_LITELLM_USER": "0:0"})
    assert rejected.returncode != 0
    assert "non-root numeric UID:GID" in rejected.stderr

    missing_gid = run_wrapper(image, env={"DECEPTICON_LITELLM_USER": "10001"})
    assert missing_gid.returncode != 0

    host_user = f"{os.getuid()}:{os.getgid()}"
    with tempfile.TemporaryDirectory(prefix="decepticon-litellm-wrapper-") as tmp:
        credential = Path(tmp) / "claude.credentials.json"
        credential.write_text('{"fixture": true}\n')
        credential.chmod(0o600)
        unread = docker(
            "run",
            "--rm",
            "--user",
            "0:0",
            "--env",
            "DECEPTICON_LITELLM_USER=10001:10001",
            "--env",
            "HOME=/tmp/decepticon-home",
            "--env",
            "CLAUDE_CODE_CREDENTIALS_PATH=/run/decepticon/claude.credentials.json",
            "--mount",
            f"type=bind,source={WRAPPER},target=/app/litellm_compose_start.py,readonly",
            "--mount",
            f"type=bind,source={credential},target=/run/decepticon/claude.credentials.json,readonly",
            "--entrypoint",
            "python",
            image,
            "/app/litellm_compose_start.py",
            "--help",
            check=False,
        )
        if os.getuid() != 10001:
            assert unread.returncode != 0
            assert "CLAUDE_CODE_CREDENTIALS_PATH is unreadable" in unread.stderr

        readable = docker(
            "run",
            "--rm",
            "--user",
            "0:0",
            "--env",
            f"DECEPTICON_LITELLM_USER={host_user}",
            "--env",
            "HOME=/tmp/decepticon-home",
            "--env",
            "CLAUDE_CODE_CREDENTIALS_PATH=/run/decepticon/claude.credentials.json",
            "--env",
            "CODEX_AUTH_PATH=/run/decepticon/codex.auth.json",
            "--mount",
            f"type=bind,source={WRAPPER},target=/app/litellm_compose_start.py,readonly",
            "--mount",
            f"type=bind,source={credential},target=/run/decepticon/claude.credentials.json,readonly",
            "--mount",
            "type=bind,source=/dev/null,target=/run/decepticon/codex.auth.json,readonly",
            "--entrypoint",
            "python",
            image,
            "-c",
            "import os, runpy, sys; "
            "sys.argv = ['/app/litellm_compose_start.py']; "
            "module = runpy.run_path('/app/litellm_compose_start.py', run_name='wrapper'); "
            "uid, gid = module['parse_runtime_user'](os.environ['DECEPTICON_LITELLM_USER']); "
            "module['open_root_traverse'](uid, gid); "
            "module['drop_privileges'](uid, gid); "
            "module['prepare_home'](); "
            "module['require_readable_credentials'](); "
            "print(os.geteuid(), os.getegid(), oct(os.stat('/root').st_mode & 0o777), "
            "os.access('/run/decepticon/claude.credentials.json', os.R_OK))",
        )
        uid, gid, root_mode, readable_flag = readable.stdout.strip().split()
        assert uid == str(os.getuid())
        assert gid == str(os.getgid())
        assert readable_flag == "True"
        assert root_mode in {"0o711", "0o755", "0o751"}

    print("published wrapper drop, /root traverse, credential fail-closed: PASS")


if __name__ == "__main__":
    if len(sys.argv) != 2:
        raise SystemExit("usage: verify_litellm_published_wrapper.py IMAGE")
    main(sys.argv[1])
