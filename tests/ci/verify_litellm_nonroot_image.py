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
        "decepticon-prisma --version >/dev/null; "
        "find /opt/decepticon-prisma -name 'schema-engine-*' -type f -exec '{}' --version ';'",
    )
    assert "schema-engine-cli" in version, "Prisma schema engine did not execute"

    with tempfile.TemporaryDirectory(prefix="decepticon-litellm-credential-") as tmp:
        credential = Path(tmp) / "auth.json"
        credential.write_text('{"fixture": true}\n')
        credential.chmod(0o600)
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
            f"type=bind,source={Path.cwd() / 'config/litellm.yaml'},target=/app/config.yaml,readonly",
            "--entrypoint",
            "sh",
            image,
            "-ec",
            "python -c 'from pathlib import Path; "
            'assert Path("/run/decepticon/codex.auth.json").read_text() '
            '== "{\\"fixture\\": true}\\n"\'; '
            'python -c \'import sys; sys.path.insert(0, "/app"); '
            "from litellm_dynamic_config import write_dynamic_config; "
            'write_dynamic_config("/app/config.yaml", '
            '"/tmp/decepticon-litellm/config.generated.yaml")\'; '
            "stat -c '%a %u' /tmp/decepticon-litellm/config.generated.yaml",
        )
        assert observed.splitlines()[-1] == f"600 {os.getuid()}"

    print("non-root image, Prisma, healthcheck, credentials, dynamic config: PASS")


if __name__ == "__main__":
    if len(sys.argv) != 2:
        raise SystemExit("usage: verify_litellm_nonroot_image.py IMAGE")
    main(sys.argv[1])
