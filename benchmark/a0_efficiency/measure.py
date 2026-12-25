#!/usr/bin/env python3
"""Measure the 11-service launcher stack per container. Does not build or pull images."""

from __future__ import annotations

import argparse
import json
import os
import secrets
import shutil
import subprocess
import sys
import time
from collections.abc import Mapping, Sequence
from pathlib import Path
from typing import Any

PROJECT = "decepticon-a0"
PROFILES = ("cli", "openshell")
REQUIRED_SERVICES = tuple(
    "postgres litellm neo4j sandbox langgraph cli openshell-gateway-init "
    "openshell-public-web-image openshell-gateway skillogy time-window-resumer".split()
)
ONE_SHOT_SERVICES = frozenset({"openshell-gateway-init", "openshell-public-web-image"})
IDLE_SERVICES = tuple(s for s in REQUIRED_SERVICES if s not in ONE_SHOT_SERVICES)
SECRET_KEYS = tuple(
    "LITELLM_MASTER_KEY LITELLM_SALT_KEY POSTGRES_PASSWORD NEO4J_PASSWORD "
    "BHCE_POSTGRES_PASSWORD BHCE_NEO4J_PASSWORD BHCE_DEFAULT_ADMIN_PASSWORD "
    "BHCE_JWT_SIGNING_KEY".split()
)
HELPER_IMAGE = "alpine:3.20"
CATALOG_MAX_BYTES = 1 << 20


class MeasureError(RuntimeError):
    """A measurement step failed before a result could be recorded."""


def required_images(image_tag: str) -> tuple[str, ...]:
    tag = f"ghcr.io/bittersecurity/decepticon-{{0}}:{image_tag}"
    names = ("litellm", "sandbox", "langgraph", "cli", "skillogy")
    return (
        "postgres:17-alpine",
        tag.format(names[0]),
        "neo4j:5.26.28-community",
        *(tag.format(name) for name in names[1:4]),
        "quay.io/ai-openshell/gateway:0.1.12",
        "decepticon-public-web:local",
        tag.format(names[4]),
    )


def container_cgroup_path(container_id: str, *, cgroup_root: Path = Path("/sys/fs/cgroup")) -> Path:
    if len(container_id) != 64 or any(c not in "0123456789abcdef" for c in container_id):
        raise MeasureError("container id must be a full lowercase SHA-256")
    path = cgroup_root / "docker" / container_id
    if not (path / "memory.current").is_file() or not (path / "cpu.stat").is_file():
        raise MeasureError(f"cgroup path is missing: {path}")
    return path


def cpu_usage_usec(cpu_stat: str) -> int:
    for line in cpu_stat.splitlines():
        if line.startswith("usage_usec "):
            return int(line.split()[1])
    raise MeasureError("cpu.stat has no usage_usec")


def redact(value: object, secrets_seen: Sequence[str] = ()) -> object:
    secret_set = {item for item in secrets_seen if item}
    if isinstance(value, dict):
        out: dict[str, object] = {}
        for key, item in value.items():
            secret_key = any(m in str(key).upper() for m in ("PASSWORD", "SECRET", "TOKEN", "KEY"))
            out[str(key)] = "<redacted>" if secret_key else redact(item, secrets_seen)
        return out
    if isinstance(value, list):
        return [redact(item, secrets_seen) for item in value]
    if isinstance(value, str):
        for secret in secret_set:
            value = value.replace(secret, "<redacted>")
    return value


def tree_bytes(path: Path, *, helper_image: str = HELPER_IMAGE) -> int:
    try:
        return _sum_blocks(path)
    except PermissionError:
        if not image_present(helper_image):
            raise MeasureError(f"volume {path} is unreadable and {helper_image} is absent")
        script = (
            'find "$1" -exec stat -c "%d %i %b" {} + | '
            "awk '{k=$1\":\"$2; if (!s[k]++) t+=$3} END {print t*512}'"
        )
        cmd = ["docker", "run", "--rm", "--network", "none", "--read-only"]
        cmd += ["-v", f"{path}:{path}:ro", helper_image, "sh", "-c", script, "sh", str(path)]
        return int(run(cmd).stdout.strip())


def _sum_blocks(path: Path) -> int:
    total, seen = 0, set()
    for root, dirs, files in os.walk(path, followlinks=False):
        for name in [*dirs, *files]:
            stat = (Path(root) / name).lstat()
            key = (stat.st_dev, stat.st_ino)
            if key not in seen:
                seen.add(key)
                total += stat.st_blocks * 512
    return total


def image_present(reference: str) -> bool:
    return run(["docker", "image", "inspect", reference], check=False).returncode == 0


def missing_images(image_tag: str) -> list[str]:
    return [ref for ref in required_images(image_tag) if not image_present(ref)]


def run(command: Sequence[str], **kwargs: Any) -> subprocess.CompletedProcess[str]:
    check = bool(kwargs.pop("check", True))
    completed = subprocess.run(list(command), check=False, capture_output=True, text=True, **kwargs)
    if check and completed.returncode != 0:
        detail = completed.stderr.strip() or completed.stdout.strip() or str(completed.returncode)
        raise MeasureError(f"{command[0]} failed: {detail}")
    return completed


def write_secret_env(path: Path) -> dict[str, str]:
    values = {key: secrets.token_hex(24) for key in SECRET_KEYS}
    values["LITELLM_MASTER_KEY"] = "sk-" + secrets.token_hex(24)
    values["LITELLM_SALT_KEY"] = "sk-" + secrets.token_hex(24)
    path.write_text("".join(f"{k}={v}\n" for k, v in values.items()), encoding="utf-8")
    os.chmod(path, 0o600)
    return values


def render_openshell(run_dir: Path) -> tuple[Path, Path]:
    data_dir = run_dir / "openshell"
    data_dir.mkdir(parents=True, exist_ok=True)
    text = (run_dir / "source-gateway.docker.toml").read_text(encoding="utf-8")
    text = text.replace("/var/lib/openshell", str(data_dir)).replace(
        "allow_unauthenticated_users = false", "allow_unauthenticated_users = true"
    )
    toml_path = run_dir / "openshell-gateway.toml"
    toml_path.write_text(text, encoding="utf-8")
    os.chmod(toml_path, 0o600)
    return data_dir, toml_path


def reset_memory_peak(cgroup: Path) -> None:
    peak = cgroup / "memory.peak"
    try:
        peak.write_text("0\n", encoding="utf-8")
    except OSError:
        done = subprocess.run(
            ["sudo", "-n", "tee", str(peak)],
            input="0\n",
            text=True,
            capture_output=True,
            check=False,
        )
        if done.returncode != 0:
            raise MeasureError(f"cannot reset memory.peak at {peak}")


def compose_base(source_root: Path, env_file: Path) -> list[str]:
    cmd = ["docker", "compose", "-p", PROJECT, "--env-file", str(env_file)]
    for profile in PROFILES:
        cmd.extend(["--profile", profile])
    return [*cmd, "-f", str(source_root / "docker-compose.yml")]


def inspect_service(
    service: str, env: Mapping[str, str], source_root: Path, env_file: Path
) -> dict[str, object]:
    listed = run(
        [*compose_base(source_root, env_file), "ps", "-aq", service], env=env, cwd=source_root
    )
    container_id = listed.stdout.strip().splitlines()[0] if listed.stdout.strip() else ""
    if not container_id:
        raise MeasureError(f"service {service} has no container")
    payload = json.loads(run(["docker", "inspect", container_id], env=env).stdout)[0]
    state = payload.get("State") or {}
    return {
        "service": service,
        "container_id": str(payload["Id"]),
        "restart_count": int(payload.get("RestartCount") or 0),
        "status": state.get("Status"),
        "exit_code": state.get("ExitCode"),
        "health": (state.get("Health") or {}).get("Status"),
        "started_at": state.get("StartedAt"),
    }


def probe_cli(source_root: Path, env: Mapping[str, str], env_file: Path) -> dict[str, object]:
    script = (source_root / "clients/launcher/internal/compose/cli_readiness.js").read_text(
        encoding="utf-8"
    )
    cmd = [*compose_base(source_root, env_file), "exec", "-T", "cli", "node", "-e"]
    out = run(
        [*cmd, script, "5000", str(CATALOG_MAX_BYTES)], env=dict(env), cwd=source_root, timeout=15
    )
    catalog = json.loads(out.stdout)
    if not any(item.get("graph_id") == "decepticon" for item in catalog):
        raise MeasureError("decepticon assistant is not registered")
    return {"ok": True, "graph_id": "decepticon", "assistant_count": len(catalog)}


def sample_idle(
    containers: Mapping[str, Mapping[str, object]], idle_seconds: float
) -> list[dict[str, object]]:
    paths = {s: container_cgroup_path(str(info["container_id"])) for s, info in containers.items()}
    before = {s: cpu_usage_usec((p / "cpu.stat").read_text()) for s, p in paths.items()}
    time.sleep(idle_seconds)
    rows = []
    for service, path in paths.items():
        rows.append(
            {
                "service": service,
                "cgroup_path": str(path),
                "idle_seconds": idle_seconds,
                "memory_current_bytes": int((path / "memory.current").read_text()),
                "memory_peak_bytes": int((path / "memory.peak").read_text()),
                "cpu_usage_usec_delta": cpu_usage_usec((path / "cpu.stat").read_text())
                - before[service],
            }
        )
    return rows


def self_check() -> None:
    if "ghcr.io/bittersecurity/decepticon-cli:dev" not in required_images("dev"):
        raise MeasureError("self-check image tag failed")
    if ONE_SHOT_SERVICES & set(IDLE_SERVICES) or cpu_usage_usec("usage_usec 12\n") != 12:
        raise MeasureError("self-check idle or cpu parser failed")
    if redact({"POSTGRES_PASSWORD": "secret", "service": "postgres"}, ["secret"]) != {
        "POSTGRES_PASSWORD": "<redacted>",
        "service": "postgres",
    }:
        raise MeasureError("redaction failed")
    sample = Path("/tmp/a0-self-check-tree")
    shutil.rmtree(sample, ignore_errors=True)
    sample.mkdir()
    (sample / "blob").write_bytes(b"abcd")
    if tree_bytes(sample) <= 0:
        raise MeasureError("tree_bytes failed")
    shutil.rmtree(sample)


def measure(args: argparse.Namespace) -> int:
    source_root, output = Path(args.source_root).resolve(), Path(args.output).resolve()
    if output.exists():
        raise MeasureError(f"output already exists: {output}")
    missing = missing_images(args.image_tag)
    if missing:
        raise MeasureError(
            "missing images, and this command does not build or pull: " + ", ".join(missing)
        )
    output.mkdir(parents=True)
    env_file, home = output / "compose.env", output / "decepticon-home"
    secret_values = write_secret_env(env_file)
    home.mkdir()
    shutil.copy2(
        source_root / "containers/openshell/gateway.docker.toml",
        output / "source-gateway.docker.toml",
    )
    data_dir, toml_path = render_openshell(output)
    env = os.environ.copy()
    env.update(
        {
            "DECEPTICON_VERSION": args.image_tag,
            "DECEPTICON_HOME": str(home),
            "DECEPTICON_TELEMETRY": "off",
            "DO_NOT_TRACK": "1",
            "DECEPTICON_OPENSHELL_ALLOW_UNAUTHENTICATED": "1",
            "DECEPTICON_OPENSHELL_ENDPOINT": "openshell-gateway:8080",
            "DECEPTICON_COMPUTE_ENGINE": "docker",
            "OPENSHELL_DATA_DIR": str(data_dir),
            "OPENSHELL_GATEWAY_TOML": str(toml_path),
            "OPENSHELL_COMPUTE_SOCK": "/var/run/docker.sock",
            "COMPOSE_PROJECT_NAME": PROJECT,
        }
    )
    for line in env_file.read_text(encoding="utf-8").splitlines():
        key, _, value = line.partition("=")
        env[key] = value
    started = time.monotonic()
    try:
        up = [*compose_base(source_root, env_file), "up", "-d", "--no-build", "--wait"]
        run([*up, "--wait-timeout", "600"], env=env, cwd=source_root, timeout=660)
        readiness = probe_cli(source_root, env, env_file)
        services = {s: inspect_service(s, env, source_root, env_file) for s in REQUIRED_SERVICES}
        for service in ONE_SHOT_SERVICES:
            info = services[service]
            if info["status"] != "exited" or info["exit_code"] != 0:
                raise MeasureError(f"one-shot {service} did not exit 0")
        idle = {s: services[s] for s in IDLE_SERVICES}
        for info in idle.values():
            reset_memory_peak(container_cgroup_path(str(info["container_id"])))
        time.sleep(args.stabilize_seconds)
        disk = []
        for service, info in services.items():
            payload = json.loads(
                run(["docker", "inspect", "--size", str(info["container_id"])], env=env).stdout
            )[0]
            disk.append(
                {
                    "service": service,
                    "size_rw_bytes": payload.get("SizeRw"),
                    "size_rootfs_bytes": payload.get("SizeRootFs"),
                }
            )
        result = {
            "schema": "decepticon.a0-per-container/v1",
            "project": PROJECT,
            "image_tag": args.image_tag,
            "stabilize_seconds": args.stabilize_seconds,
            "idle_seconds": args.idle_seconds,
            "startup_elapsed_seconds": round(time.monotonic() - started, 3),
            "readiness": readiness,
            "services": list(services.values()),
            "idle": sample_idle(idle, args.idle_seconds),
            "disk": disk,
            "notes": [
                "Per-container rows are not summed into the Stage 0 outer-cgroup total.",
                "One-shot services have no idle sample.",
            ],
        }
        (output / "result.json").write_text(
            json.dumps(redact(result, list(secret_values.values())), indent=2) + "\n",
            encoding="utf-8",
        )
        return 0
    finally:
        down = [*compose_base(source_root, env_file), "down", "--volumes", "--remove-orphans"]
        run(down, check=False, env=env, cwd=source_root, timeout=180)
        env_file.unlink(missing_ok=True)
        (output / "source-gateway.docker.toml").unlink(missing_ok=True)


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source-root")
    parser.add_argument("--output")
    parser.add_argument("--image-tag", default="dev")
    parser.add_argument("--stabilize-seconds", type=float, default=30)
    parser.add_argument("--idle-seconds", type=float, default=60)
    parser.add_argument("--self-check", action="store_true")
    parser.add_argument("--preflight", action="store_true")
    args = parser.parse_args(argv)
    try:
        if args.self_check:
            self_check()
            print("self-check passed")
            return 0
        if not args.source_root:
            raise MeasureError("--source-root is required")
        if args.preflight:
            missing = missing_images(args.image_tag)
            print(json.dumps({"missing_images": missing, "image_tag": args.image_tag}))
            return 1 if missing else 0
        if not args.output:
            raise MeasureError("--output is required")
        return measure(args)
    except MeasureError as exc:
        print(str(exc), file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
