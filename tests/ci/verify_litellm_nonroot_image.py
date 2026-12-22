"""Exercise the built LiteLLM image's non-root runtime contract.

Usage: python tests/ci/verify_litellm_nonroot_image.py IMAGE
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path


def docker(*args: str) -> str:
    result = subprocess.run(["docker", *args], check=True, capture_output=True, text=True)
    return result.stdout.strip()


def main(image: str) -> None:
    config = json.loads(docker("image", "inspect", image))[0]["Config"]
    image_user = str(config.get("User") or "0").split(":", 1)[0]
    assert image_user not in {"0", "root"}, f"image runs as root: {image_user}"
    assert config.get("Healthcheck", {}).get("Test"), "missing image healthcheck"

    identity = docker("run", "--rm", "--entrypoint", "sh", image, "-c", "id -u")
    assert identity != "0", "container process runs as root"
    version = docker(
        "run",
        "--rm",
        "--entrypoint",
        "sh",
        image,
        "-ec",
        'case "$(node -p process.arch)" in '
        "x64) schema=schema-engine-debian-openssl-3.0.x ;; "
        "arm64) schema=schema-engine-linux-arm64-openssl-3.0.x ;; "
        "*) exit 1 ;; esac; "
        "decepticon-prisma --version >/dev/null; "
        '"/opt/decepticon-prisma/node_modules/@prisma/engines/$schema" --version; '
        '"$PRISMA_QUERY_ENGINE_BINARY" --version',
    )
    assert "schema-engine-cli" in version, "Prisma schema engine did not execute"
    assert "query-engine" in version, "Prisma query engine did not execute"

    with tempfile.TemporaryDirectory(prefix="decepticon-litellm-credential-") as tmp:
        credential = Path(tmp) / "auth.json"
        credential.write_text('{"fixture": true}\n')
        credential.chmod(0o600)
        claude_credential = Path(tmp) / "claude.credentials.json"
        claude_credential.write_text('{"claude_fixture": true}\n')
        claude_credential.chmod(0o600)
        host_user = f"{os.getuid()}:{os.getgid()}"
        observed = docker(
            "run",
            "--rm",
            "--user",
            host_user,
            "--env",
            "HOME=/tmp/decepticon-home",
            "--mount",
            f"type=bind,source={credential},target=/run/decepticon/codex.auth.json,readonly",
            "--mount",
            f"type=bind,source={claude_credential},target=/run/decepticon/claude.credentials.json,readonly",
            "--mount",
            f"type=bind,source={Path.cwd() / 'config/litellm.yaml'},target=/app/config.yaml,readonly",
            "--entrypoint",
            "sh",
            image,
            "-ec",
            "python -c 'from pathlib import Path; "
            'assert Path("/run/decepticon/codex.auth.json").read_text() '
            '== "{\\"fixture\\": true}\\n"\'; '
            "python -c 'from pathlib import Path; "
            'assert Path("/run/decepticon/claude.credentials.json").read_text() '
            '== "{\\"claude_fixture\\": true}\\n"\'; '
            'python -c \'import sys; sys.path.insert(0, "/app"); '
            "from litellm_dynamic_config import write_dynamic_config; "
            'write_dynamic_config("/app/config.yaml", '
            '"/tmp/decepticon-litellm/config.generated.yaml")\'; '
            "stat -c '%a %u' /tmp/decepticon-litellm/config.generated.yaml",
        )
        assert observed.splitlines()[-1] == f"600 {os.getuid()}"

        selected = subprocess.run(
            [
                "docker",
                "run",
                "--rm",
                "--user",
                host_user,
                "--env",
                "CODEX_AUTH_PATH=/run/decepticon/codex.auth.json",
                "--env",
                "CLAUDE_CODE_CREDENTIALS_PATH=/run/decepticon/claude.credentials.json",
                "--mount",
                f"type=bind,source={credential},target=/run/decepticon/codex.auth.json,readonly",
                "--mount",
                f"type=bind,source={claude_credential},target=/run/decepticon/claude.credentials.json,readonly",
                "--entrypoint",
                "python",
                image,
                "/app/litellm_startup.py",
                "--help",
            ],
            capture_output=True,
            text=True,
            check=False,
        )
        assert selected.returncode == 0, "selected credential was rejected under its host UID"

        other_uid = 10001 if os.getuid() != 10001 else 65534
        wrong_owner = subprocess.run(
            [
                "docker",
                "run",
                "--rm",
                "--user",
                f"{other_uid}:{other_uid}",
                "--env",
                "CODEX_AUTH_PATH=/run/decepticon/codex.auth.json",
                "--mount",
                f"type=bind,source={credential},target=/run/decepticon/codex.auth.json,readonly",
                "--entrypoint",
                "python",
                image,
                "/app/litellm_startup.py",
                "--help",
            ],
            capture_output=True,
            text=True,
            check=False,
        )
        assert wrong_owner.returncode != 0
        assert "CODEX_AUTH_PATH is unreadable" in wrong_owner.stderr

    unreadable = subprocess.run(
        [
            "docker",
            "run",
            "--rm",
            "--env",
            "CODEX_AUTH_PATH=/run/decepticon/codex.auth.json",
            "--entrypoint",
            "python",
            image,
            "/app/litellm_startup.py",
            "--help",
        ],
        capture_output=True,
        text=True,
        check=False,
    )
    assert unreadable.returncode != 0
    assert "CODEX_AUTH_PATH mount is missing" in unreadable.stderr

    placeholder = subprocess.run(
        [
            "docker",
            "run",
            "--rm",
            "--env",
            "CODEX_AUTH_PATH=/run/decepticon/codex.auth.json",
            "--mount",
            "type=bind,source=/dev/null,target=/run/decepticon/codex.auth.json,readonly",
            "--entrypoint",
            "python",
            image,
            "/app/litellm_startup.py",
            "--help",
        ],
        capture_output=True,
        text=True,
        check=False,
    )
    assert placeholder.returncode == 0, "optional /dev/null credential mount was rejected"

    print("non-root image, Prisma, healthcheck, credentials, dynamic config: PASS")


if __name__ == "__main__":
    if len(sys.argv) != 2:
        raise SystemExit("usage: verify_litellm_nonroot_image.py IMAGE")
    main(sys.argv[1])
