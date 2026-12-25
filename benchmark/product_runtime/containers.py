from __future__ import annotations

import csv
import hashlib
import json
import os
import shutil
import subprocess
import time
from collections.abc import Callable, Iterable, Mapping, Sequence
from pathlib import Path
from typing import Any, Literal

from pydantic import BaseModel, ConfigDict, Field

from benchmark.product_runtime.measurement import CgroupProbe, MeasurementError
from benchmark.product_runtime.metrics import MetricValue, counter_delta, elapsed_delta

# Stage 0 frozen 11-service closure from python-langgraph.v1.json, plus the
# user-facing aliases used by the A0 container-level breakdown.
STAGE0_REQUIRED_SERVICES: tuple[str, ...] = (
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

A0_SERVICE_ALIASES: dict[str, str] = {
    "sandbox": "sandbox",
    "litellm": "litellm",
    "cli": "cli",
    "neo4j": "neo4j",
    "langgraph": "langgraph",
    "postgres": "postgres",
    "skillogy": "skillogy",
    "gateway": "openshell-gateway",
    "web": "openshell-public-web-image",
}

LONG_RUNNING_IDLE_SERVICES: frozenset[str] = frozenset(
    {
        "postgres",
        "litellm",
        "neo4j",
        "sandbox",
        "langgraph",
        "cli",
        "skillogy",
        "openshell-gateway",
        "time-window-resumer",
    }
)

ONE_SHOT_SERVICES: frozenset[str] = frozenset(
    {"openshell-gateway-init", "openshell-public-web-image"}
)

SECRET_ENV_MARKERS: tuple[str, ...] = (
    "PASSWORD",
    "SECRET",
    "TOKEN",
    "KEY",
    "CREDENTIAL",
    "AUTH",
)


class ContainerMeasurementError(RuntimeError):
    pass


class ContainerModel(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)


class ContainerCgroupSnapshot(ContainerModel):
    ts_monotonic_ns: int = Field(ge=0)
    cpu_usec: int = Field(ge=0)
    memory_current_bytes: int = Field(ge=0)
    memory_peak_bytes: int = Field(ge=0)
    cgroup_path: str
    container_id: str = Field(pattern=r"^[0-9a-f]{64}$")


class ImageInventoryRecord(ContainerModel):
    reference: str
    image_id: str
    size_bytes: int = Field(ge=0)
    virtual_size_bytes: int | None = Field(default=None, ge=0)
    architecture: str | None = None
    os_name: str | None = None
    created: str | None = None
    repo_tags: tuple[str, ...] = ()
    repo_digests: tuple[str, ...] = ()
    layer_digests: tuple[str, ...] = ()
    inspect_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    status: Literal["present", "missing"] = "present"
    reason: str | None = None


class ContainerDiskRecord(ContainerModel):
    service: str
    container_id: str
    image_id: str | None = None
    image_reference: str | None = None
    size_rw_bytes: int | None = Field(default=None, ge=0)
    size_rootfs_bytes: int | None = Field(default=None, ge=0)
    status: Literal["valid", "unavailable"]
    reason: str | None = None


class ServiceStartupRecord(ContainerModel):
    service: str
    container_id: str | None = None
    started_at: str | None = None
    ready_at_monotonic_ns: int | None = Field(default=None, ge=0)
    startup_elapsed_ns: int | None = Field(default=None, ge=0)
    health: str | None = None
    state: str | None = None
    status: Literal["ready", "started", "exited", "missing", "timeout"]
    reason: str | None = None


def docker_command() -> list[str]:
    docker = shutil.which("docker")
    if docker is None:
        raise ContainerMeasurementError("docker is not installed")
    probe = subprocess.run(
        [docker, "info", "--format", "{{.ServerVersion}}"],
        capture_output=True,
        text=True,
        check=False,
    )
    if probe.returncode == 0 and probe.stdout.strip():
        return [docker]
    sudo = shutil.which("sudo")
    if sudo is None:
        raise ContainerMeasurementError("docker daemon is unavailable")
    probe = subprocess.run(
        [sudo, "-n", docker, "info", "--format", "{{.ServerVersion}}"],
        capture_output=True,
        text=True,
        check=False,
    )
    if probe.returncode == 0 and probe.stdout.strip():
        return [sudo, "-n", docker]
    raise ContainerMeasurementError("docker daemon is unavailable")


def run_docker(
    arguments: Sequence[str],
    *,
    timeout: float = 60,
    check: bool = True,
    env: Mapping[str, str] | None = None,
) -> subprocess.CompletedProcess[str]:
    command = [*docker_command(), *arguments]
    try:
        completed = subprocess.run(
            command,
            capture_output=True,
            text=True,
            timeout=timeout,
            check=False,
            env=None if env is None else dict(env),
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        raise ContainerMeasurementError(f"docker command failed: {arguments[0]}") from exc
    if check and completed.returncode != 0:
        detail = completed.stderr.strip() or completed.stdout.strip() or str(completed.returncode)
        raise ContainerMeasurementError(f"docker {' '.join(arguments[:3])} failed: {detail}")
    return completed


def _full_container_id(value: str) -> str:
    if len(value) != 64 or any(character not in "0123456789abcdef" for character in value):
        raise ContainerMeasurementError("container identity must be a full lowercase SHA256 id")
    return value


def nested_docker_cgroup_candidates(
    container_id: str,
    *,
    cgroup_root: Path = Path("/sys/fs/cgroup"),
    outer_cgroup_path: str | None = None,
) -> list[Path]:
    container_id = _full_container_id(container_id)
    candidates = [
        cgroup_root / "docker" / container_id,
        cgroup_root / "system.slice" / f"docker-{container_id}.scope",
    ]
    if outer_cgroup_path:
        outer = cgroup_root / outer_cgroup_path.removeprefix("/")
        candidates.extend(
            [
                outer / "docker" / container_id,
                outer / "system.slice" / f"docker-{container_id}.scope",
            ]
        )
    unique: list[Path] = []
    seen: set[Path] = set()
    for candidate in candidates:
        if candidate not in seen:
            unique.append(candidate)
            seen.add(candidate)
    return unique


def resolve_container_cgroup(
    container_id: str,
    *,
    cgroup_root: Path = Path("/sys/fs/cgroup"),
    outer_cgroup_path: str | None = None,
) -> Path:
    for path in nested_docker_cgroup_candidates(
        container_id,
        cgroup_root=cgroup_root,
        outer_cgroup_path=outer_cgroup_path,
    ):
        if (
            path.is_dir()
            and (path / "memory.current").is_file()
            and (path / "cpu.stat").is_file()
        ):
            return path
    raise ContainerMeasurementError(f"container cgroup is missing: {container_id}")


def _read_nonnegative_int(path: Path, label: str) -> int:
    try:
        value = int(path.read_text(encoding="utf-8").strip())
    except (OSError, ValueError) as exc:
        raise ContainerMeasurementError(f"{label} is unreadable") from exc
    if value < 0:
        raise ContainerMeasurementError(f"{label} is negative")
    return value


class NestedContainerCgroupProbe:
    """Read one nested Docker container cgroup without replacing the outer probe."""

    def __init__(
        self,
        *,
        container_id: str,
        cgroup_root: Path = Path("/sys/fs/cgroup"),
        outer_cgroup_path: str | None = None,
        cgroup_path: Path | None = None,
    ) -> None:
        self.container_id = _full_container_id(container_id)
        self._cgroup_root = cgroup_root
        self._outer_cgroup_path = outer_cgroup_path
        self._control_root = cgroup_path or resolve_container_cgroup(
            container_id,
            cgroup_root=cgroup_root,
            outer_cgroup_path=outer_cgroup_path,
        )

    @property
    def cgroup_path(self) -> str:
        resolved = self._control_root.resolve(strict=False)
        root = self._cgroup_root.resolve(strict=False)
        try:
            relative = resolved.relative_to(root)
        except ValueError as exc:
            raise ContainerMeasurementError("container cgroup is outside the cgroup root") from exc
        return "/" + relative.as_posix()

    def snapshot(self) -> ContainerCgroupSnapshot:
        if not self._control_root.is_dir():
            raise ContainerMeasurementError(
                f"container cgroup disappeared: {self.container_id}"
            )
        try:
            cpu_usec = CgroupProbe._cpu_usage(
                (self._control_root / "cpu.stat").read_text(encoding="utf-8")
            )
        except (OSError, MeasurementError) as exc:
            raise ContainerMeasurementError(
                f"container cpu.stat is unreadable: {self.container_id}"
            ) from exc
        memory_current = _read_nonnegative_int(
            self._control_root / "memory.current", "memory.current"
        )
        peak_path = self._control_root / "memory.peak"
        memory_peak = (
            _read_nonnegative_int(peak_path, "memory.peak")
            if peak_path.is_file()
            else memory_current
        )
        return ContainerCgroupSnapshot(
            ts_monotonic_ns=time.monotonic_ns(),
            cpu_usec=cpu_usec,
            memory_current_bytes=memory_current,
            memory_peak_bytes=memory_peak,
            cgroup_path=self.cgroup_path,
            container_id=self.container_id,
        )


def list_nested_docker_cgroups(
    *,
    cgroup_root: Path = Path("/sys/fs/cgroup"),
    outer_cgroup_path: str | None = None,
) -> list[tuple[str, Path]]:
    roots = [cgroup_root / "docker"]
    if outer_cgroup_path:
        roots.append(cgroup_root / outer_cgroup_path.removeprefix("/") / "docker")
    found: list[tuple[str, Path]] = []
    seen: set[str] = set()
    for root in roots:
        if not root.is_dir():
            continue
        for child in sorted(root.iterdir()):
            name = child.name
            if (
                child.is_dir()
                and len(name) == 64
                and all(character in "0123456789abcdef" for character in name)
                and name not in seen
            ):
                found.append((name, child))
                seen.add(name)
    return found


def _canonical_json(value: object) -> bytes:
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"), sort_keys=True).encode()


def _redact_inspect(payload: Any) -> Any:
    if isinstance(payload, list):
        return [_redact_inspect(item) for item in payload]
    if not isinstance(payload, dict):
        return payload
    redacted: dict[str, Any] = {}
    for key, value in payload.items():
        upper = str(key).upper()
        if any(marker in upper for marker in SECRET_ENV_MARKERS):
            redacted[str(key)] = "<redacted>"
            continue
        if key in {"Env", "env"} and isinstance(value, list):
            cleaned: list[str] = []
            for item in value:
                text = str(item)
                name = text.split("=", 1)[0].upper()
                if any(marker in name for marker in SECRET_ENV_MARKERS):
                    cleaned.append(f"{text.split('=', 1)[0]}=<redacted>")
                else:
                    cleaned.append(text)
            redacted[str(key)] = cleaned
            continue
        redacted[str(key)] = _redact_inspect(value)
    return redacted


def inspect_image(reference: str) -> ImageInventoryRecord:
    completed = run_docker(["image", "inspect", reference], check=False, timeout=30)
    if completed.returncode != 0:
        return ImageInventoryRecord(
            reference=reference,
            image_id="",
            size_bytes=0,
            inspect_sha256=hashlib.sha256(reference.encode()).hexdigest(),
            status="missing",
            reason=(completed.stderr.strip() or "image inspect failed"),
        )
    try:
        payload = json.loads(completed.stdout)
    except json.JSONDecodeError as exc:
        raise ContainerMeasurementError(f"image inspect is not JSON: {reference}") from exc
    if not isinstance(payload, list) or len(payload) != 1 or not isinstance(payload[0], dict):
        raise ContainerMeasurementError(f"image inspect is ambiguous: {reference}")
    row = payload[0]
    redacted = _redact_inspect(row)
    image_id = str(row.get("Id") or "")
    size = row.get("Size")
    virtual = row.get("VirtualSize")
    if not image_id or not isinstance(size, int) or size < 0:
        raise ContainerMeasurementError(f"image inspect is incomplete: {reference}")
    layers = row.get("RootFS", {}).get("Layers") if isinstance(row.get("RootFS"), dict) else None
    layer_digests = tuple(str(item) for item in layers) if isinstance(layers, list) else ()
    repo_tags = tuple(str(item) for item in row.get("RepoTags") or [] if item)
    repo_digests = tuple(str(item) for item in row.get("RepoDigests") or [] if item)
    return ImageInventoryRecord(
        reference=reference,
        image_id=image_id,
        size_bytes=size,
        virtual_size_bytes=virtual if isinstance(virtual, int) and virtual >= 0 else None,
        architecture=str(row["Architecture"]) if row.get("Architecture") else None,
        os_name=str(row["Os"]) if row.get("Os") else None,
        created=str(row["Created"]) if row.get("Created") else None,
        repo_tags=repo_tags,
        repo_digests=repo_digests,
        layer_digests=layer_digests,
        inspect_sha256=hashlib.sha256(_canonical_json(redacted)).hexdigest(),
        status="present",
    )


def inspect_container_disk(container_id: str, *, service: str) -> ContainerDiskRecord:
    completed = run_docker(
        ["inspect", "--size", container_id],
        check=False,
        timeout=30,
    )
    if completed.returncode != 0:
        return ContainerDiskRecord(
            service=service,
            container_id=container_id,
            status="unavailable",
            reason=completed.stderr.strip() or "container inspect failed",
        )
    payload = json.loads(completed.stdout)
    if not isinstance(payload, list) or len(payload) != 1:
        raise ContainerMeasurementError(f"container inspect is ambiguous: {container_id}")
    row = payload[0]
    size_rw = row.get("SizeRw")
    size_rootfs = row.get("SizeRootFs")
    image_id = str(row.get("Image") or "") or None
    image_reference = None
    config = row.get("Config")
    if isinstance(config, dict) and config.get("Image"):
        image_reference = str(config["Image"])
    return ContainerDiskRecord(
        service=service,
        container_id=str(row.get("Id") or container_id),
        image_id=image_id,
        image_reference=image_reference,
        size_rw_bytes=size_rw if isinstance(size_rw, int) and size_rw >= 0 else None,
        size_rootfs_bytes=size_rootfs if isinstance(size_rootfs, int) and size_rootfs >= 0 else None,
        status="valid"
        if isinstance(size_rw, int) or isinstance(size_rootfs, int)
        else "unavailable",
        reason=None
        if isinstance(size_rw, int) or isinstance(size_rootfs, int)
        else "docker inspect --size omitted SizeRw/SizeRootFs",
    )


def inspect_container_state(container_id: str) -> dict[str, Any]:
    completed = run_docker(["inspect", container_id], timeout=30)
    payload = json.loads(completed.stdout)
    if not isinstance(payload, list) or len(payload) != 1:
        raise ContainerMeasurementError(f"container inspect is ambiguous: {container_id}")
    row = payload[0]
    raw_state = row.get("State")
    state: dict[str, Any] = raw_state if isinstance(raw_state, dict) else {}
    raw_health = state.get("Health")
    health: dict[str, Any] = raw_health if isinstance(raw_health, dict) else {}
    raw_config = row.get("Config")
    config: dict[str, Any] = raw_config if isinstance(raw_config, dict) else {}
    raw_labels = config.get("Labels")
    labels: dict[str, Any] = raw_labels if isinstance(raw_labels, dict) else {}
    return {
        "id": str(row.get("Id") or container_id),
        "name": str(row.get("Name") or "").removeprefix("/"),
        "image": str(row.get("Image") or ""),
        "image_reference": str(config.get("Image") or ""),
        "service": str(labels.get("com.docker.compose.service") or ""),
        "project": str(labels.get("com.docker.compose.project") or ""),
        "status": str(state.get("Status") or ""),
        "running": bool(state.get("Running")),
        "started_at": str(state.get("StartedAt") or "") or None,
        "finished_at": str(state.get("FinishedAt") or "") or None,
        "exit_code": state.get("ExitCode"),
        "health": str(health.get("Status") or "") or None,
        "pid": state.get("Pid"),
    }


def list_project_containers(project: str) -> list[dict[str, Any]]:
    completed = run_docker(
        [
            "ps",
            "-aq",
            "--no-trunc",
            "--filter",
            f"label=com.docker.compose.project={project}",
        ],
        timeout=30,
    )
    containers: list[dict[str, Any]] = []
    for container_id in completed.stdout.splitlines():
        if container_id.strip():
            containers.append(inspect_container_state(container_id.strip()))
    return containers


def wait_for_service_ready(
    container_id: str,
    *,
    timeout_seconds: float,
    poll_seconds: float = 0.5,
    clock: Callable[[], float] = time.monotonic,
    sleeper: Callable[[float], None] = time.sleep,
) -> ServiceStartupRecord:
    started = clock()
    deadline = started + timeout_seconds
    last: dict[str, Any] | None = None
    while clock() <= deadline:
        last = inspect_container_state(container_id)
        health = last.get("health")
        status = str(last.get("status") or "")
        if health == "healthy" or (health is None and status == "running"):
            ready_ns = time.monotonic_ns()
            return ServiceStartupRecord(
                service=str(last.get("service") or ""),
                container_id=str(last.get("id") or container_id),
                started_at=last.get("started_at"),
                ready_at_monotonic_ns=ready_ns,
                startup_elapsed_ns=int((clock() - started) * 1_000_000_000),
                health=health,
                state=status,
                status="ready",
            )
        if status in {"exited", "dead"}:
            return ServiceStartupRecord(
                service=str(last.get("service") or ""),
                container_id=str(last.get("id") or container_id),
                started_at=last.get("started_at"),
                health=health,
                state=status,
                status="exited",
                reason=f"container exited with {last.get('exit_code')}",
            )
        sleeper(poll_seconds)
    return ServiceStartupRecord(
        service=str((last or {}).get("service") or ""),
        container_id=container_id,
        started_at=(last or {}).get("started_at"),
        health=(last or {}).get("health"),
        state=str((last or {}).get("status") or "") or None,
        status="timeout",
        reason=f"service did not become ready within {timeout_seconds:.0f}s",
    )


def sample_idle_window(
    probes: Mapping[str, NestedContainerCgroupProbe],
    *,
    idle_seconds: float,
    sample_interval_ms: int,
    sleeper: Callable[[float], None] = time.sleep,
) -> dict[str, Any]:
    if idle_seconds <= 0:
        raise ContainerMeasurementError("idle window must be positive")
    if sample_interval_ms <= 0:
        raise ContainerMeasurementError("sample interval must be positive")
    start = {service: probe.snapshot() for service, probe in probes.items()}
    samples: list[dict[str, Any]] = []
    deadline = time.monotonic() + idle_seconds
    interval = sample_interval_ms / 1000
    while True:
        now = time.monotonic()
        row = {
            "ts_monotonic_ns": time.monotonic_ns(),
            "containers": {
                service: probe.snapshot().model_dump(mode="json")
                for service, probe in probes.items()
            },
        }
        samples.append(row)
        if now >= deadline:
            break
        sleeper(min(interval, max(0.0, deadline - time.monotonic())))
    end = {service: probe.snapshot() for service, probe in probes.items()}
    per_container: dict[str, Any] = {}
    for service, start_sample in start.items():
        end_sample = end[service]
        cpu = counter_delta(start_sample.cpu_usec, end_sample.cpu_usec, unit="usec")
        elapsed = elapsed_delta(start_sample.ts_monotonic_ns, end_sample.ts_monotonic_ns)
        rss_values = [
            int(sample["containers"][service]["memory_current_bytes"])
            for sample in samples
            if service in sample["containers"]
        ]
        peak_values = [
            int(sample["containers"][service]["memory_peak_bytes"])
            for sample in samples
            if service in sample["containers"]
        ]
        idle_rss = max(rss_values) if rss_values else end_sample.memory_current_bytes
        idle_peak = max([end_sample.memory_peak_bytes, *peak_values])
        per_container[service] = {
            "idle_cpu_usec": cpu.model_dump(mode="json"),
            "idle_cpu_seconds": (
                None if cpu.value is None else float(cpu.value) / 1_000_000
            ),
            "idle_rss_bytes": {
                "status": "valid",
                "unit": "bytes",
                "value": idle_rss,
                "reason_code": None,
            },
            "idle_memory_current_bytes": end_sample.memory_current_bytes,
            "memory_peak_bytes": idle_peak,
            "elapsed_ns": elapsed.model_dump(mode="json"),
            "cgroup_path": end_sample.cgroup_path,
            "container_id": end_sample.container_id,
            "sample_count": len(rss_values),
        }
    return {
        "idle_seconds": idle_seconds,
        "sample_interval_ms": sample_interval_ms,
        "samples": samples,
        "containers": per_container,
    }


def write_json(path: Path, payload: object) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(payload, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def write_csv(path: Path, rows: Iterable[Mapping[str, Any]], fieldnames: Sequence[str]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("w", encoding="utf-8", newline="") as handle:
        writer = csv.DictWriter(handle, fieldnames=list(fieldnames), extrasaction="ignore")
        writer.writeheader()
        for row in rows:
            writer.writerow({key: row.get(key) for key in fieldnames})


def metric_or_unavailable(unit: str, value: int | float | None, reason: str) -> dict[str, Any]:
    if value is None:
        return MetricValue(
            status="invalid", unit=unit, value=None, reason_code=reason
        ).model_dump(mode="json")
    return MetricValue(status="valid", unit=unit, value=value, reason_code=None).model_dump(
        mode="json"
    )


def environment_probe() -> dict[str, Any]:
    controllers_path = Path("/sys/fs/cgroup/cgroup.controllers")
    docker_error: str | None = None
    docker_server: str | None = None
    compose_version: str | None = None
    cgroup_driver: str | None = None
    try:
        docker_server = run_docker(
            ["version", "--format", "{{.Server.Version}}"], timeout=15
        ).stdout.strip()
        compose_version = run_docker(["compose", "version", "--short"], timeout=15).stdout.strip()
        cgroup_driver = run_docker(
            ["info", "--format", "{{.CgroupDriver}}"], timeout=15
        ).stdout.strip()
    except ContainerMeasurementError as exc:
        docker_error = str(exc)
    nested = list_nested_docker_cgroups()
    return {
        "cgroup_v2": controllers_path.is_file(),
        "cgroup_controllers": (
            controllers_path.read_text(encoding="utf-8").split()
            if controllers_path.is_file()
            else []
        ),
        "docker_cgroup_root_present": Path("/sys/fs/cgroup/docker").is_dir(),
        "nested_container_cgroup_count": len(nested),
        "docker_server": docker_server,
        "docker_compose": compose_version,
        "cgroup_driver": cgroup_driver,
        "docker_error": docker_error,
        "uid": os.getuid(),
    }
