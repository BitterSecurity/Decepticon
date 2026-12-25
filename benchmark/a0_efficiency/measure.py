#!/usr/bin/env python3
"""Measure the launcher default 11-service stack, one container at a time.

This command does not build or pull images. It records per-container cgroup
samples. It does not sum those rows into the Stage 0 outer-cgroup total.
"""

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

PROJECT = "decepticon-a0"
PROFILES = ("cli", "openshell")
REQUIRED_SERVICES = (
    "postgres",
    "litellm",
    "neo4j",
    "sandbox",
    "langgraph",
    "cli",
    "openshell-gateway-init",
    "openshell-public-web-image",
    "openshell-gateway",
    "skillogy",
    "time-window-resumer",
)
ONE_SHOT_SERVICES = frozenset({"openshell-gateway-init", "openshell-public-web-image"})
IDLE_SERVICES = tuple(s for s in REQUIRED_SERVICES if s not in ONE_SHOT_SERVICES)
SECRET_KEYS = (
    "LITELLM_MASTER_KEY",
    "LITELLM_SALT_KEY",
    "POSTGRES_PASSWORD",
    "NEO4J_PASSWORD",
    "BHCE_POSTGRES_PASSWORD",
    "BHCE_NEO4J_PASSWORD",
    "BHCE_DEFAULT_ADMIN_PASSWORD",
    "BHCE_JWT_SIGNING_KEY",
)
HELPER_IMAGE = "alpine:3.20"
CATALOG_MAX_BYTES = 1 << 20


class MeasureError(RuntimeError):
    """A measurement step failed before a result could be recorded."""


def required_images(image_tag: str) -> tuple[str, ...]:
    return (
        "postgres:17-alpine",
        f"ghcr.io/bittersecurity/decepticon-litellm:{image_tag}",
        "neo4j:5.26.28-community",
        f"ghcr.io/bittersecurity/decepticon-sandbox:{image_tag}",
        f"ghcr.io/bittersecurity/decepticon-langgraph:{image_tag}",
        f"ghcr.io/bittersecurity/decepticon-cli:{image_tag}",
        "quay.io/ai-openshell/gateway:0.1.12",
        "decepticon-public-web:local",
        f"ghcr.io/bittersecurity/decepticon-skillogy:{image_tag}",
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
        cleaned: dict[str, object] = {}
        for key, item in value.items():
            upper = str(key).upper()
            if any(marker in upper for marker in ("PASSWORD", "SECRET", "TOKEN", "KEY")):
                cleaned[str(key)] = "<redacted>"
            else:
                cleaned[str(key)] = redact(item, secrets_seen)
        return cleaned
    if isinstance(value, list):
        return [redact(item, secrets_seen) for item in value]
    if isinstance(value, str):
        text = value
        for secret in secret_set:
            text = text.replace(secret, "<redacted>")
        return text
    return value


def tree_bytes(path: Path, *, helper_image: str = HELPER_IMAGE) -> int:
    try:
        return _walk_blocks(path)
    except PermissionError:
        return _helper_blocks(path, helper_image)


def _walk_blocks(path: Path) -> int:
    total = 0
    seen: set[tuple[int, int]] = set()
    for root, dirs, files in os.walk(path, followlinks=False):
        for name in [*dirs, *files]:
            stat = (Path(root) / name).lstat()
            key = (stat.st_dev, stat.st_ino)
            if key not in seen:
                seen.add(key)
                total += stat.st_blocks * 512
    return total


def _helper_blocks(path: Path, helper_image: str) -> int:
    if not image_present(helper_image):
        raise MeasureError(f"volume {path} is unreadable and helper image {helper_image} is absent")
    script = (
        'find "$1" -exec stat -c "%d %i %b" {} + | '
        "awk '{k=$1\":\"$2; if (!seen[k]++) t+=$3} END {print t*512}'"
    )
    completed = run(
        [
            "docker",
            "run",
            "--rm",
            "--network",
            "none",
            "--read-only",
            "-v",
            f"{path}:{path}:ro",
            helper_image,
            "sh",
            "-c",
            script,
            "sh",
            str(path),
        ]
    )
    return int(completed.stdout.strip())


def image_present(reference: str) -> bool:
    return run(["docker", "image", "inspect", reference], check=False).returncode == 0


def missing_images(image_tag: str) -> list[str]:
    return [ref for ref in required_images(image_tag) if not image_present(ref)]


def run(
    command: Sequence[str],
    *,
    check: bool = True,
    env: Mapping[str, str] | None = None,
    timeout: float | None = None,
    cwd: Path | None = None,
) -> subprocess.CompletedProcess[str]:
    completed = subprocess.run(
        list(command),
        check=False,
        capture_output=True,
        text=True,
        env=None if env is None else dict(env),
        timeout=timeout,
        cwd=None if cwd is None else str(cwd),
    )
    if check and completed.returncode != 0:
        detail = completed.stderr.strip() or completed.stdout.strip() or str(completed.returncode)
        raise MeasureError(f"{command[0]} failed: {detail}")
    return completed


def write_secret_env(path: Path) -> dict[str, str]:
    values = {key: secrets.token_hex(24) for key in SECRET_KEYS}
    values["LITELLM_MASTER_KEY"] = "sk-" + secrets.token_hex(24)
    values["LITELLM_SALT_KEY"] = "sk-" + secrets.token_hex(24)
    path.write_text("".join(f"{key}={value}\n" for key, value in values.items()), encoding="utf-8")
    os.chmod(path, 0o600)
    return values


def render_openshell(run_dir: Path) -> tuple[Path, Path]:
    data_dir = run_dir / "openshell"
    data_dir.mkdir(parents=True, exist_ok=True)
    template = (run_dir / "source-gateway.docker.toml").read_text(encoding="utf-8")
    rendered = template.replace("/var/lib/openshell", str(data_dir)).replace(
        "allow_unauthenticated_users = false",
        "allow_unauthenticated_users = true",
    )
    toml_path = run_dir / "openshell-gateway.toml"
    toml_path.write_text(rendered, encoding="utf-8")
    os.chmod(toml_path, 0o600)
    return data_dir, toml_path


def reset_memory_peak(cgroup: Path) -> None:
    peak = cgroup / "memory.peak"
    try:
        peak.write_text("0\n", encoding="utf-8")
        return
    except OSError:
        completed = subprocess.run(
            ["sudo", "-n", "tee", str(peak)],
            input="0\n",
            text=True,
            capture_output=True,
            check=False,
        )
        if completed.returncode != 0:
            raise MeasureError(f"cannot reset memory.peak at {peak}")


def compose_env(
    *,
    env_file: Path,
    data_dir: Path,
    toml_path: Path,
    image_tag: str,
    home: Path,
) -> dict[str, str]:
    env = os.environ.copy()
    env.update(
        {
            "DECEPTICON_VERSION": image_tag,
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
    return env


def compose_base(source_root: Path, env_file: Path) -> list[str]:
    command = ["docker", "compose", "-p", PROJECT, "--env-file", str(env_file)]
    for profile in PROFILES:
        command.extend(["--profile", profile])
    command.extend(["-f", str(source_root / "docker-compose.yml")])
    return command


def inspect_service(
    service: str,
    env: Mapping[str, str],
    source_root: Path,
    env_file: Path,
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
    completed = run(
        [
            *compose_base(source_root, env_file),
            "exec",
            "-T",
            "cli",
            "node",
            "-e",
            script,
            "5000",
            str(CATALOG_MAX_BYTES),
        ],
        env=env,
        cwd=source_root,
        timeout=15,
    )
    catalog = json.loads(completed.stdout)
    if not any(item.get("graph_id") == "decepticon" for item in catalog):
        raise MeasureError("decepticon assistant is not registered")
    return {"ok": True, "graph_id": "decepticon", "assistant_count": len(catalog)}


def sample_idle(
    containers: Mapping[str, Mapping[str, object]], idle_seconds: float
) -> list[dict[str, object]]:
    paths = {
        service: container_cgroup_path(str(info["container_id"]))
        for service, info in containers.items()
    }
    before = {
        service: cpu_usage_usec((path / "cpu.stat").read_text()) for service, path in paths.items()
    }
    time.sleep(idle_seconds)
    rows: list[dict[str, object]] = []
    for service, path in paths.items():
        rows.append(
            {
                "service": service,
                "cgroup_path": str(path),
                "memory_current_bytes": int((path / "memory.current").read_text().strip()),
                "memory_peak_bytes": int((path / "memory.peak").read_text().strip()),
                "cpu_usage_usec_delta": cpu_usage_usec((path / "cpu.stat").read_text())
                - before[service],
                "idle_seconds": idle_seconds,
            }
        )
    return rows


def self_check() -> None:
    if "ghcr.io/bittersecurity/decepticon-cli:dev" not in required_images("dev"):
        raise MeasureError("self-check image tag failed")
    if ONE_SHOT_SERVICES & set(IDLE_SERVICES):
        raise MeasureError("one-shot services leaked into the idle set")
    if cpu_usage_usec("usage_usec 12\nuser_usec 1\n") != 12:
        raise MeasureError("cpu.stat parser failed")
    redacted = redact({"POSTGRES_PASSWORD": "secret", "service": "postgres"}, ["secret"])
    if redacted != {"POSTGRES_PASSWORD": "<redacted>", "service": "postgres"}:
        raise MeasureError("redaction failed")
    sample = Path("/tmp/a0-self-check-tree")
    if sample.exists():
        shutil.rmtree(sample)
    sample.mkdir()
    (sample / "blob").write_bytes(b"abcd")
    if tree_bytes(sample) <= 0:
        raise MeasureError("tree_bytes failed")
    shutil.rmtree(sample)


def measure(args: argparse.Namespace) -> int:
    source_root = Path(args.source_root).resolve()
    output = Path(args.output).resolve()
    if output.exists():
        raise MeasureError(f"output already exists: {output}")
    missing = missing_images(args.image_tag)
    if missing:
        raise MeasureError(
            "missing images, and this command does not build or pull: " + ", ".join(missing)
        )
    output.mkdir(parents=True)
    env_file = output / "compose.env"
    secret_values = write_secret_env(env_file)
    home = output / "decepticon-home"
    home.mkdir()
    shutil.copy2(
        source_root / "containers/openshell/gateway.docker.toml",
        output / "source-gateway.docker.toml",
    )
    data_dir, toml_path = render_openshell(output)
    env = compose_env(
        env_file=env_file,
        data_dir=data_dir,
        toml_path=toml_path,
        image_tag=args.image_tag,
        home=home,
    )
    started = time.monotonic()
    try:
        run(
            [
                *compose_base(source_root, env_file),
                "up",
                "-d",
                "--no-build",
                "--wait",
                "--wait-timeout",
                "600",
            ],
            env=env,
            cwd=source_root,
            timeout=660,
        )
        readiness = probe_cli(source_root, env, env_file)
        services = {
            service: inspect_service(service, env, source_root, env_file)
            for service in REQUIRED_SERVICES
        }
        for service in ONE_SHOT_SERVICES:
            info = services[service]
            if info["status"] != "exited" or info["exit_code"] != 0:
                raise MeasureError(f"one-shot {service} did not exit 0")
        idle_containers = {service: services[service] for service in IDLE_SERVICES}
        for info in idle_containers.values():
            reset_memory_peak(container_cgroup_path(str(info["container_id"])))
        time.sleep(args.stabilize_seconds)
        idle_rows = sample_idle(idle_containers, args.idle_seconds)
        disk_rows = []
        for service, info in services.items():
            payload = json.loads(
                run(["docker", "inspect", "--size", str(info["container_id"])], env=env).stdout
            )[0]
            disk_rows.append(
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
            "idle": idle_rows,
            "disk": disk_rows,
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
        run(
            [*compose_base(source_root, env_file), "down", "--volumes", "--remove-orphans"],
            check=False,
            env=env,
            cwd=source_root,
            timeout=180,
        )
        if env_file.exists():
            env_file.unlink()
        copied = output / "source-gateway.docker.toml"
        if copied.exists():
            copied.unlink()


def parse_args(argv: Sequence[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source-root")
    parser.add_argument("--output")
    parser.add_argument("--image-tag", default="dev")
    parser.add_argument("--stabilize-seconds", type=float, default=30)
    parser.add_argument("--idle-seconds", type=float, default=60)
    parser.add_argument("--self-check", action="store_true")
    parser.add_argument("--preflight", action="store_true")
    return parser.parse_args(argv)


def main(argv: Sequence[str] | None = None) -> int:
    args = parse_args(argv)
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
