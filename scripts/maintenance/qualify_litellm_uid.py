#!/usr/bin/env python3
"""Qualify an image's default UID, database startup, and synthetic credential mounts.

Runs only on a Docker internal network. Single-file mounts deliberately remain
single-file mounts: an atomic replacement must fail, never be silently copied.
This is not a provider, OAuth refresh, or production-volume qualification.
"""

import argparse
import os
import subprocess
import tempfile
import time
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]


def run(*args, **kwargs):
    return subprocess.run(["docker", *map(str, args)], check=True, **kwargs)


def output(*args, **kwargs):
    return subprocess.check_output(["docker", *map(str, args)], text=True, **kwargs).strip()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("image", help="local immutable Docker image ID")
    parser.add_argument("--expected-uid", type=int, required=True)
    parser.add_argument("--expected-arch", choices=("amd64", "arm64"), required=True)
    parser.add_argument("--credential-layout", choices=("legacy", "managed"), default="legacy")
    parser.add_argument("--config", type=Path, default=ROOT / "config/litellm.yaml")
    args = parser.parse_args()
    if (
        not args.image.startswith("sha256:")
        or len(args.image) != 71
        or any(c not in "0123456789abcdef" for c in args.image[7:])
    ):
        parser.error("image must be a local immutable sha256 image ID")
    if args.expected_uid < 0:
        parser.error("expected UID must be nonnegative")
    if args.credential_layout == "managed":
        if args.expected_uid == 0:
            parser.error("a managed-layout candidate must use a non-root UID")
        claude, codex = "/run/decepticon/claude.credentials.json", "/run/decepticon/codex.auth.json"
    else:
        claude, codex = "/root/.claude/.credentials.json", "/root/.codex/auth.json"
    mount_mode = ":ro" if args.credential_layout == "managed" else ""
    config = args.config.resolve(strict=True)
    if not config.is_file():
        parser.error("config must be a regular file")
    arch = output("image", "inspect", args.image, "--format", "{{.Architecture}}")
    if arch != args.expected_arch:
        raise AssertionError(f"image architecture {arch} != expected {args.expected_arch}")

    name = f"litellm-uid-{uuid.uuid4().hex[:12]}"
    db, proxy = f"{name}-db", f"{name}-proxy"
    with tempfile.TemporaryDirectory(prefix="litellm-uid-") as temp:
        base = Path(temp)
        base.chmod(0o755)
        for directory in ("claude", "codex", "atomic", "private"):
            (base / directory).mkdir(mode=0o755)
        for file in (
            "claude/.credentials.json",
            "codex/auth.json",
            "atomic/auth.json",
            "private/auth.json",
        ):
            path = base / file
            path.write_text('{"token":"synthetic-original"}\n')
            path.chmod(0o600)
        try:
            # Establish synthetic owner/mode without requiring host root privileges.
            setup = "import os,sys; p='/fixtures'; u=int(sys.argv[1]); [(os.chown(p+'/'+x,u,-1)) for x in ('claude/.credentials.json','codex/auth.json','atomic','atomic/auth.json')]; os.chmod(p+'/private',0o755); os.chown(p+'/private/auth.json',0,-1)"
            run(
                "run",
                "--rm",
                "--network",
                "none",
                "--user",
                "0",
                "-v",
                f"{base}:/fixtures",
                "--entrypoint",
                "python",
                args.image,
                "-c",
                setup,
                args.expected_uid,
                stdout=subprocess.DEVNULL,
            )
            run("network", "create", "--internal", name, stdout=subprocess.DEVNULL)
            run(
                "run",
                "-d",
                "--name",
                db,
                "--network",
                name,
                "--network-alias",
                "postgres",
                "-e",
                "POSTGRES_DB=litellm",
                "-e",
                "POSTGRES_USER=decepticon",
                "-e",
                "POSTGRES_PASSWORD=synthetic-password",
                "postgres:17-alpine",
                stdout=subprocess.DEVNULL,
            )
            for _ in range(90):
                ready = subprocess.run(
                    ["docker", "exec", db, "pg_isready", "-U", "decepticon", "-d", "litellm"],
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                )
                if ready.returncode == 0:
                    break
                time.sleep(2)
            else:
                raise TimeoutError("disposable PostgreSQL did not become ready")
            run(
                "run",
                "-d",
                "--name",
                proxy,
                "--network",
                name,
                "--add-host",
                "api.anthropic.com:127.0.0.1",
                "--add-host",
                "platform.claude.com:127.0.0.1",
                "-v",
                f"{config}:/app/config.yaml:ro",
                "-v",
                f"{base}/claude/.credentials.json:{claude}{mount_mode}",
                "-v",
                f"{base}/codex/auth.json:{codex}{mount_mode}",
                "-v",
                f"{base}/atomic:/qualification/atomic",
                "-v",
                f"{base}/private:/qualification/private:ro",
                "-e",
                "LITELLM_MASTER_KEY=sk-synthetic-master",
                "-e",
                "LITELLM_SALT_KEY=synthetic-salt",
                "-e",
                f"CLAUDE_CODE_CREDENTIALS_PATH={claude}",
                "-e",
                f"CODEX_AUTH_PATH={codex}",
                "-e",
                "DATABASE_URL=postgresql://decepticon:synthetic-password@postgres:5432/litellm",
                "--entrypoint",
                "python",
                args.image,
                "/app/litellm_startup.py",
                "--config",
                "/app/config.yaml",
                "--port",
                "4000",
                stdout=subprocess.DEVNULL,
            )
            uid = int(output("exec", proxy, "python", "-c", "import os; print(os.geteuid())"))
            if uid != args.expected_uid:
                raise AssertionError(f"image UID {uid} != expected {args.expected_uid}")
            # Prove the running PID, not just docker exec, has the same effective UID.
            pid_uid = int(
                output(
                    "exec",
                    proxy,
                    "python",
                    "-c",
                    "print(next(x for x in open('/proc/1/status') if x.startswith('Uid:')).split()[2])",
                )
            )
            if pid_uid != uid:
                raise AssertionError(f"PID 1 effective UID {pid_uid} != exec UID {uid}")
            probe = "import urllib.request; urllib.request.build_opener(urllib.request.ProxyHandler({})).open('http://127.0.0.1:4000/health/readiness', timeout=3).read()"
            for _ in range(180):
                ready = subprocess.run(
                    ["docker", "exec", proxy, "python", "-c", probe],
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                    timeout=10,
                )
                if ready.returncode == 0:
                    break
                if output("inspect", "--format", "{{.State.Running}}", proxy) != "true":
                    raise RuntimeError("LiteLLM exited before readiness")
                time.sleep(2)
            else:
                raise TimeoutError("LiteLLM readiness timed out")
            tables = output(
                "exec",
                db,
                "psql",
                "-U",
                "decepticon",
                "-d",
                "litellm",
                "-Atc",
                "SELECT count(*) FROM information_schema.tables WHERE table_schema='public' AND table_name LIKE 'LiteLLM_%'",
            )
            if int(tables) == 0:
                raise AssertionError("readiness did not initialize LiteLLM database tables")
            db_probe = r"""import json, urllib.request
opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
req = urllib.request.Request('http://127.0.0.1:4000/key/generate',
    data=json.dumps({'key_alias': 'synthetic-uid-check'}).encode(),
    headers={'Authorization': 'Bearer sk-synthetic-master', 'Content-Type': 'application/json'})
with opener.open(req, timeout=30) as response:
    assert json.load(response)['key'].startswith('sk-')
"""
            run("exec", proxy, "python", "-c", db_probe, timeout=45)
            keys = output(
                "exec",
                db,
                "psql",
                "-U",
                "decepticon",
                "-d",
                "litellm",
                "-Atc",
                """SELECT count(*) FROM "LiteLLM_VerificationToken" WHERE key_alias='synthetic-uid-check'""",
            )
            if int(keys) != 1:
                raise AssertionError("synthetic key was not persisted through the Prisma client")
            credential_check = r"""import os, sys
from pathlib import Path
sys.path.insert(0, '/app')
from oauth_token_store import read_json_file, write_json_atomic
original = {'token': 'synthetic-original'}
updated = {'token': 'synthetic-updated'}
for path in (Path(os.environ['CLAUDE_CODE_CREDENTIALS_PATH']), Path(os.environ['CODEX_AUTH_PATH'])):
    assert read_json_file(path) == original, f'cannot read supported credential path {path}'
    assert not write_json_atomic(path, updated), f'atomic single-file mount unexpectedly replaced {path}'
    assert read_json_file(path) == original, f'credential changed despite failed replacement {path}'
path = Path('/qualification/atomic/auth.json')
assert read_json_file(path) == original
assert write_json_atomic(path, updated), 'atomic write to an owned directory failed'
assert read_json_file(path) == updated
assert (path.stat().st_mode & 0o777) == 0o600
"""
            run("exec", proxy, "python", "-c", credential_check)
            denied = "import sys; sys.path.insert(0,'/app'); from pathlib import Path; from oauth_token_store import read_json_file,write_json_atomic; p=Path('/qualification/private/auth.json'); assert read_json_file(p) is None; assert not write_json_atomic(p, {'token':'synthetic-updated'})"
            run("exec", "--user", "65534:65534", proxy, "python", "-c", denied)
            host_check = """from pathlib import Path
p = Path('/fixtures')
for name in ('claude/.credentials.json', 'codex/auth.json', 'private/auth.json'):
    assert (p / name).read_text() == '{\"token\":\"synthetic-original\"}\\n', name
assert 'synthetic-updated' in (p / 'atomic/auth.json').read_text()
"""
            run(
                "run",
                "--rm",
                "--network",
                "none",
                "--user",
                "0",
                "-v",
                f"{base}:/fixtures:ro",
                "--entrypoint",
                "python",
                args.image,
                "-c",
                host_check,
            )
            print(
                f"PASS: {args.image} UID {uid}, PostgreSQL schema/readiness, Prisma write, and synthetic credential mount checks"
            )
            print(
                "Scope: internal-only network; no provider or OAuth refresh tested. Single-file mounts cannot persist atomic replacements."
            )
        finally:
            subprocess.run(["docker", "logs", proxy], check=False)
            subprocess.run(
                ["docker", "rm", "-f", proxy, db], check=False, stdout=subprocess.DEVNULL
            )
            subprocess.run(
                ["docker", "network", "rm", name], check=False, stdout=subprocess.DEVNULL
            )
            restore = "import os,sys; p='/fixtures'; u=int(sys.argv[1]); [(os.chown(p+'/'+x,u,-1)) for x in ('claude/.credentials.json','codex/auth.json','atomic','atomic/auth.json','private/auth.json')]"
            subprocess.run(
                [
                    "docker",
                    "run",
                    "--rm",
                    "--network",
                    "none",
                    "--user",
                    "0",
                    "-v",
                    f"{base}:/fixtures",
                    "--entrypoint",
                    "python",
                    args.image,
                    "-c",
                    restore,
                    str(os.getuid()),
                ],
                check=False,
            )


if __name__ == "__main__":
    main()
