from __future__ import annotations

import json
import os
import secrets
import shutil
import subprocess
import time
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

from benchmark.product_runtime.containers import (
    A0_SERVICE_ALIASES,
    LONG_RUNNING_IDLE_SERVICES,
    ONE_SHOT_SERVICES,
    STAGE0_REQUIRED_SERVICES,
    ContainerMeasurementError,
    NestedContainerCgroupProbe,
    environment_probe,
    inspect_container_disk,
    inspect_container_state,
    inspect_image,
    list_project_containers,
    run_docker,
    sample_idle_window,
    wait_for_service_ready,
    write_csv,
    write_json,
)
from benchmark.product_runtime.contracts import load_implementation

DEFAULT_IMPLEMENTATION = Path(
    "benchmark/product_runtime/implementations/python-langgraph.v1.json"
)

DEFERRED_CONDITIONS: tuple[dict[str, str], ...] = (
    {
        "id": "existing_data_read",
        "reason": "Stage 0 existing-data read uses the live CLI/API path after idle",
    },
    {
        "id": "representative_task",
        "reason": "requires a model endpoint or replay fixture plus API credentials",
    },
    {
        "id": "interrupt_resume",
        "reason": "requires the representative-task CLI/API workload",
    },
    {
        "id": "mcp_resumer_smoke",
        "reason": "requires a started product API and MCP stdio session",
    },
    {
        "id": "qualifying_five_trial_baseline",
        "reason": "official Stage 0 baseline includes model-backed replay phases",
    },
)


def _utc_now() -> str:
    return datetime.now(UTC).strftime("%Y-%m-%dT%H:%M:%SZ")


def _ephemeral_install_secrets() -> dict[str, str]:
    return {
        "LITELLM_MASTER_KEY": "sk-" + secrets.token_hex(32),
        "LITELLM_SALT_KEY": "sk-" + secrets.token_hex(32),
        "POSTGRES_PASSWORD": secrets.token_hex(24),
        "NEO4J_PASSWORD": secrets.token_hex(32),
        "BHCE_POSTGRES_PASSWORD": secrets.token_hex(24),
        "BHCE_NEO4J_PASSWORD": secrets.token_hex(32),
        "BHCE_DEFAULT_ADMIN_PASSWORD": "Bhce-" + secrets.token_hex(16) + "-9!",
        "BHCE_JWT_SIGNING_KEY": secrets.token_hex(32),
    }


def _compose_env(
    *,
    source_root: Path,
    home: Path,
    secrets_map: dict[str, str],
    version: str,
) -> dict[str, str]:
    env = dict(os.environ)
    env.update(secrets_map)
    env.update(
        {
            "DECEPTICON_HOME": str(home),
            "DECEPTICON_VERSION": version,
            "DECEPTICON_ENGAGEMENT_WORKSPACE": str(home / "workspace"),
            # Gateway JWT paths are baked into gateway.docker.toml as
            # /var/lib/openshell/tls/jwt/*. Keep the bind mount on that path.
            "OPENSHELL_DATA_DIR": "/var/lib/openshell",
            "COMPOSE_PROJECT_NAME": env.get("COMPOSE_PROJECT_NAME", "decepticon-a0"),
        }
    )
    # Intentionally omit provider API keys. Idle/startup measurement must not
    # contact a model endpoint.
    for key in list(env):
        if key.endswith("_API_KEY") or key in {"OPENAI_API_KEY", "ANTHROPIC_API_KEY"}:
            env.pop(key, None)
    env["PWD"] = str(source_root)
    return env


def _write_runtime_env_file(path: Path, values: dict[str, str]) -> None:
    lines = [f"{key}={value}" for key, value in values.items()]
    path.write_text("\n".join(lines) + "\n", encoding="utf-8")
    path.chmod(0o600)


def _compose_base(
    *,
    source_root: Path,
    project: str,
    env_file: Path,
    include_cli: bool = True,
) -> list[str]:
    command = [
        "compose",
        "-p",
        project,
        "-f",
        str(source_root / "docker-compose.yml"),
        "--env-file",
        str(env_file),
        "--profile",
        "openshell",
    ]
    if include_cli:
        command.extend(["--profile", "cli"])
    return command


def _image_references(implementation_path: Path) -> list[str]:
    implementation = load_implementation(implementation_path)
    references = [
        item.runtime_reference
        for item in implementation.install_set
        if item.kind == "image" and item.runtime_reference
    ]
    extras = [
        "postgres:17-alpine",
        "neo4j:5.26.28-community",
        "quay.io/ai-openshell/gateway:0.1.12",
        "decepticon-public-web:local",
        "ghcr.io/bittersecurity/decepticon-litellm:latest",
        "ghcr.io/bittersecurity/decepticon-langgraph:latest",
        "ghcr.io/bittersecurity/decepticon-cli:latest",
        "ghcr.io/bittersecurity/decepticon-sandbox:latest",
        "ghcr.io/bittersecurity/decepticon-skillogy:latest",
    ]
    ordered: list[str] = []
    for reference in [*references, *extras]:
        if reference not in ordered:
            ordered.append(reference)
    return ordered


def collect_image_inventory(references: list[str]) -> list[dict[str, Any]]:
    records = [inspect_image(reference).model_dump(mode="json") for reference in references]
    return records


def _ensure_public_web_image(source_root: Path, env: dict[str, str], compose: list[str]) -> dict[str, Any]:
    present = inspect_image("decepticon-public-web:local")
    if present.status == "present":
        return {"built": False, "status": "present", "image_id": present.image_id}
    completed = run_docker(
        [*compose, "build", "openshell-public-web-image"],
        timeout=600,
        check=False,
        env=env,
    )
    rebuilt = inspect_image("decepticon-public-web:local")
    return {
        "built": True,
        "status": rebuilt.status,
        "returncode": completed.returncode,
        "stderr_tail": "\n".join(completed.stderr.splitlines()[-20:]),
        "image_id": rebuilt.image_id or None,
    }


def _prepare_home(home: Path) -> None:
    if home.exists():
        raise ContainerMeasurementError(f"measurement home already exists: {home}")
    home.mkdir(parents=True, mode=0o700)
    (home / "workspace").mkdir(mode=0o700)
    (home / "telemetry").mkdir(mode=0o700)
    mkdir = shutil.which("mkdir") or "mkdir"
    created = subprocess.run(
        ["sudo", "-n", mkdir, "-p", "/var/lib/openshell/tls"],
        capture_output=True,
        text=True,
        check=False,
    )
    if created.returncode != 0:
        Path("/var/lib/openshell/tls").mkdir(parents=True, exist_ok=True)


def _service_ready(service: str, row: dict[str, Any]) -> bool:
    if service in ONE_SHOT_SERVICES:
        return row.get("status") in {"exited", "running"}
    health = row.get("health")
    status = str(row.get("status") or "")
    return health == "healthy" or (health is None and status == "running")


def _observe_ready_and_peaks(
    *,
    project: str,
    compose_started_ns: int,
    ready_elapsed_ns: dict[str, int],
    peak_snapshots: dict[str, Any],
) -> dict[str, dict[str, Any]]:
    containers = list_project_containers(project)
    services = _service_map(containers)
    now_elapsed = time.monotonic_ns() - compose_started_ns
    for service, row in services.items():
        if service not in ready_elapsed_ns and _service_ready(service, row):
            ready_elapsed_ns[service] = now_elapsed
        if not row.get("running"):
            continue
        try:
            snapshot = NestedContainerCgroupProbe(container_id=str(row["id"])).snapshot()
        except ContainerMeasurementError:
            continue
        previous = peak_snapshots.get(service)
        payload = {
            "status": "valid",
            **snapshot.model_dump(mode="json"),
        }
        if previous is None or int(payload["memory_peak_bytes"]) >= int(
            previous.get("memory_peak_bytes") or 0
        ):
            peak_snapshots[service] = payload
    return services


def _redact_text(text: str) -> str:
    redacted = text
    for marker in ("PASSWORD", "SECRET", "TOKEN", "KEY", "CREDENTIAL"):
        redacted = "\n".join(
            (
                f"{line.split('=', 1)[0]}=<redacted>"
                if marker in line.split("=", 1)[0].upper() and "=" in line
                else line
            )
            for line in redacted.splitlines()
        )
    return redacted[-4000:]


def _service_map(containers: list[dict[str, Any]]) -> dict[str, dict[str, Any]]:
    mapped: dict[str, dict[str, Any]] = {}
    for row in containers:
        service = str(row.get("service") or "")
        if not service:
            continue
        previous = mapped.get(service)
        if previous is None or (row.get("running") and not previous.get("running")):
            mapped[service] = row
    return mapped


def _startup_for_services(
    services: dict[str, dict[str, Any]],
    *,
    timeout_seconds: float,
    compose_started_ns: int,
    ready_elapsed_ns: dict[str, int] | None = None,
) -> list[dict[str, Any]]:
    observed = ready_elapsed_ns or {}
    records: list[dict[str, Any]] = []
    for service in STAGE0_REQUIRED_SERVICES:
        row = services.get(service)
        if row is None:
            records.append(
                {
                    "service": service,
                    "alias": next(
                        (alias for alias, target in A0_SERVICE_ALIASES.items() if target == service),
                        service,
                    ),
                    "status": "missing",
                    "reason": "compose project has no container for this service",
                }
            )
            continue
        container_id = str(row["id"])
        if service in ONE_SHOT_SERVICES:
            state = inspect_container_state(container_id)
            status = "exited" if state.get("status") == "exited" else (
                "ready" if state.get("running") or state.get("status") == "exited" else "started"
            )
            records.append(
                {
                    "service": service,
                    "alias": next(
                        (alias for alias, target in A0_SERVICE_ALIASES.items() if target == service),
                        service,
                    ),
                    "container_id": container_id,
                    "started_at": state.get("started_at"),
                    "health": state.get("health"),
                    "state": state.get("status"),
                    "exit_code": state.get("exit_code"),
                    "status": "ready" if state.get("exit_code") in {0, None} and state.get("status") in {"exited", "running"} else status,
                    "startup_elapsed_ns": observed.get(
                        service, time.monotonic_ns() - compose_started_ns
                    ),
                    "reason": None
                    if state.get("exit_code") in {0, None}
                    else f"one-shot exited with {state.get('exit_code')}",
                }
            )
            continue
        state = inspect_container_state(container_id)
        health = state.get("health")
        current = str(state.get("status") or "")
        if health == "healthy" or (health is None and current == "running"):
            status = "ready"
            reason = None
        elif current in {"exited", "dead"}:
            status = "exited"
            reason = f"container exited with {state.get('exit_code')}"
        elif timeout_seconds > 0:
            waited = wait_for_service_ready(container_id, timeout_seconds=timeout_seconds)
            payload = waited.model_dump(mode="json")
            payload["alias"] = next(
                (alias for alias, target in A0_SERVICE_ALIASES.items() if target == service),
                service,
            )
            payload["service"] = service
            payload["startup_elapsed_ns"] = observed.get(
                service, time.monotonic_ns() - compose_started_ns
            )
            records.append(payload)
            continue
        else:
            status = "timeout"
            reason = "service was not ready when startup was recorded"
        records.append(
            {
                "service": service,
                "alias": next(
                    (alias for alias, target in A0_SERVICE_ALIASES.items() if target == service),
                    service,
                ),
                "container_id": container_id,
                "started_at": state.get("started_at"),
                "health": health,
                "state": state.get("status"),
                "status": status,
                "reason": reason,
                "startup_elapsed_ns": observed.get(
                    service, time.monotonic_ns() - compose_started_ns
                ),
            }
        )
    return records


def _snapshot_running(
    services: dict[str, dict[str, Any]],
) -> tuple[dict[str, NestedContainerCgroupProbe], dict[str, Any]]:
    probes: dict[str, NestedContainerCgroupProbe] = {}
    snapshots: dict[str, Any] = {}
    for service, row in services.items():
        if not row.get("running"):
            snapshots[service] = {
                "status": "not_running",
                "container_id": row.get("id"),
                "state": row.get("status"),
            }
            continue
        try:
            probe = NestedContainerCgroupProbe(container_id=str(row["id"]))
            snapshot = probe.snapshot()
        except ContainerMeasurementError as exc:
            snapshots[service] = {
                "status": "cgroup_unavailable",
                "container_id": row.get("id"),
                "reason": str(exc),
            }
            continue
        probes[service] = probe
        snapshots[service] = {
            "status": "valid",
            **snapshot.model_dump(mode="json"),
        }
    return probes, snapshots


def _outer_docker_cgroup_snapshot() -> dict[str, Any]:
    root = Path("/sys/fs/cgroup/docker")
    if not root.is_dir():
        return {"status": "unavailable", "reason": "/sys/fs/cgroup/docker is missing"}
    try:
        cpu_text = (root / "cpu.stat").read_text(encoding="utf-8")
        usage = None
        for line in cpu_text.splitlines():
            fields = line.split()
            if len(fields) == 2 and fields[0] == "usage_usec":
                usage = int(fields[1])
        memory_current = int((root / "memory.current").read_text(encoding="utf-8").strip())
        peak_path = root / "memory.peak"
        memory_peak = (
            int(peak_path.read_text(encoding="utf-8").strip()) if peak_path.is_file() else None
        )
    except (OSError, ValueError) as exc:
        return {"status": "unavailable", "reason": str(exc)}
    return {
        "status": "valid",
        "cgroup_path": "/docker",
        "cpu_usec": usage,
        "memory_current_bytes": memory_current,
        "memory_peak_bytes": memory_peak,
        "note": (
            "Parent /docker cgroup aggregate. Stage 0 whole-product ownership "
            "still uses the outer DIND engine scope; this parent is supplementary."
        ),
    }


def render_report(summary: dict[str, Any]) -> str:
    lines = [
        "# Stage 0 A0 per-container baseline",
        "",
        f"- Captured at: `{summary.get('captured_at')}`",
        f"- Source commit: `{summary.get('source_commit')}`",
        f"- Branch: `{summary.get('branch')}`",
        "- Product: current Python/LangGraph Compose stack",
        "- Whole-product Stage 0 path: preserved (outer cgroup measurement unchanged)",
        "",
        "## Conditions",
        "",
        "Measured (no model API keys):",
        "",
        "- install/image disk bytes per image (`docker image inspect` Size plus layer-hash inventory)",
        "- per-container allocated disk (`docker inspect --size`)",
        "- service startup time to healthy/running",
        "- idle RSS (last `memory.current` sample after the idle window)",
        "- idle CPU (`cpu.stat` `usage_usec` delta)",
        "- per-container `memory.peak` from container start through idle",
        "",
        "Deferred (model-key or representative-task dependent):",
        "",
    ]
    for item in summary.get("deferred", []):
        lines.append(f"- `{item['id']}`: {item['reason']}")
    lines.extend(["", "## Environment", ""])
    environment = summary.get("environment", {})
    for key in (
        "docker_server",
        "docker_compose",
        "cgroup_driver",
        "cgroup_v2",
        "docker_cgroup_root_present",
        "docker_error",
    ):
        lines.append(f"- {key}: `{environment.get(key)}`")
    limitations = summary.get("limitations") or []
    if limitations:
        lines.extend(["", "Limitations:", ""])
        for item in limitations:
            lines.append(f"- {item}")
    lines.extend(
        [
            "",
            "## Per-container numbers",
            "",
            "| Service | Image disk (bytes) | Startup (s) | Idle RSS (bytes) | Idle CPU (s) | memory.peak (bytes) | Status |",
            "|---|---:|---:|---:|---:|---:|---|",
        ]
    )
    for row in summary.get("table", []):
        lines.append(
            "| {service} | {image} | {startup} | {rss} | {cpu} | {peak} | {status} |".format(
                service=row.get("service"),
                image=_fmt(row.get("image_size_bytes")),
                startup=_fmt(row.get("startup_seconds"), digits=3),
                rss=_fmt(row.get("idle_rss_bytes")),
                cpu=_fmt(row.get("idle_cpu_seconds"), digits=3),
                peak=_fmt(row.get("memory_peak_bytes")),
                status=row.get("status"),
            )
        )
    lines.extend(
        [
            "",
            "## Raw artifacts",
            "",
        ]
    )
    for path in summary.get("artifacts", []):
        lines.append(f"- `{path}`")
    lines.append("")
    return "\n".join(lines)


def _fmt(value: object, *, digits: int | None = None) -> str:
    if value is None:
        return "deferred/unavailable"
    if isinstance(value, float) and digits is not None:
        return f"{value:.{digits}f}"
    return str(value)


def run_container_baseline(
    *,
    source_root: Path,
    output: Path,
    implementation_path: Path | None = None,
    idle_seconds: float = 60,
    stabilize_seconds: float = 30,
    sample_interval_ms: int = 1000,
    startup_timeout_seconds: float = 600,
    version: str = "latest",
    start_stack: bool = True,
    project: str = "decepticon-a0",
) -> dict[str, Any]:
    source_root = source_root.resolve(strict=True)
    output = output.resolve()
    if output.exists():
        raise ContainerMeasurementError(f"output directory already exists: {output}")
    output.mkdir(parents=True, mode=0o700)
    implementation_path = (
        implementation_path or (source_root / DEFAULT_IMPLEMENTATION)
    ).resolve(strict=True)

    captured_at = _utc_now()
    source_commit = subprocess.run(
        ["git", "rev-parse", "HEAD"],
        cwd=source_root,
        check=True,
        capture_output=True,
        text=True,
    ).stdout.strip()
    branch = subprocess.run(
        ["git", "rev-parse", "--abbrev-ref", "HEAD"],
        cwd=source_root,
        check=True,
        capture_output=True,
        text=True,
    ).stdout.strip()

    environment = environment_probe()
    write_json(output / "environment.json", environment)
    limitations: list[str] = []
    if environment.get("docker_error"):
        limitations.append(f"Docker unavailable: {environment['docker_error']}")
    if not environment.get("cgroup_v2"):
        limitations.append("cgroup v2 controllers are unavailable")

    references = _image_references(implementation_path)
    images = collect_image_inventory(references) if not environment.get("docker_error") else []
    write_json(output / "images.json", images)
    write_csv(
        output / "images.csv",
        [
            {
                "reference": row["reference"],
                "image_id": row["image_id"],
                "size_bytes": row["size_bytes"],
                "virtual_size_bytes": row.get("virtual_size_bytes"),
                "layer_count": len(row.get("layer_digests") or []),
                "inspect_sha256": row["inspect_sha256"],
                "status": row["status"],
            }
            for row in images
        ],
        [
            "reference",
            "image_id",
            "size_bytes",
            "virtual_size_bytes",
            "layer_count",
            "inspect_sha256",
            "status",
        ],
    )
    write_json(
        output / "image-layer-inventory.json",
        [
            {
                "reference": row["reference"],
                "image_id": row["image_id"],
                "layer_digests": row.get("layer_digests") or [],
                "inspect_sha256": row["inspect_sha256"],
                "status": row["status"],
            }
            for row in images
        ],
    )

    summary: dict[str, Any] = {
        "schema": "decepticon.product-runtime-a0-container-baseline/v1",
        "captured_at": captured_at,
        "source_commit": source_commit,
        "branch": branch,
        "environment": environment,
        "measured_conditions": [
            "image_disk_bytes",
            "container_allocated_disk",
            "service_startup_time",
            "idle_rss",
            "idle_cpu",
            "startup_to_idle_memory_peak",
        ],
        "deferred": list(DEFERRED_CONDITIONS),
        "images": images,
        "limitations": limitations,
        "stack_started": False,
        "artifacts": [
            str(output / "environment.json"),
            str(output / "images.json"),
            str(output / "images.csv"),
            str(output / "image-layer-inventory.json"),
        ],
    }

    if environment.get("docker_error") or not start_stack:
        if not start_stack:
            limitations.append("stack start was skipped by request")
        summary["limitations"] = limitations
        summary["table"] = _table_from_partial(images, [], [], {})
        write_json(output / "summary.json", summary)
        report = render_report(summary)
        (output / "REPORT.md").write_text(report, encoding="utf-8")
        return summary

    home = output / "runtime-home"
    _prepare_home(home)
    secrets_map = _ephemeral_install_secrets()
    env = _compose_env(
        source_root=source_root, home=home, secrets_map=secrets_map, version=version
    )
    env_file = home / ".env"
    _write_runtime_env_file(
        env_file,
        {
            **secrets_map,
            "DECEPTICON_HOME": str(home),
            "DECEPTICON_VERSION": version,
            "DECEPTICON_ENGAGEMENT_WORKSPACE": str(home / "workspace"),
            "OPENSHELL_DATA_DIR": "/var/lib/openshell",
        },
    )
    compose = _compose_base(
        source_root=source_root, project=project, env_file=env_file, include_cli=False
    )
    compose_with_cli = _compose_base(
        source_root=source_root, project=project, env_file=env_file, include_cli=True
    )
    public_web = _ensure_public_web_image(source_root, env, compose)
    write_json(output / "public-web-build.json", public_web)
    images = collect_image_inventory(_image_references(implementation_path))
    write_json(output / "images.json", images)
    write_csv(
        output / "images.csv",
        [
            {
                "reference": row["reference"],
                "image_id": row["image_id"],
                "size_bytes": row["size_bytes"],
                "virtual_size_bytes": row.get("virtual_size_bytes"),
                "layer_count": len(row.get("layer_digests") or []),
                "inspect_sha256": row["inspect_sha256"],
                "status": row["status"],
            }
            for row in images
        ],
        [
            "reference",
            "image_id",
            "size_bytes",
            "virtual_size_bytes",
            "layer_count",
            "inspect_sha256",
            "status",
        ],
    )
    write_json(
        output / "image-layer-inventory.json",
        [
            {
                "reference": row["reference"],
                "image_id": row["image_id"],
                "layer_digests": row.get("layer_digests") or [],
                "inspect_sha256": row["inspect_sha256"],
                "status": row["status"],
            }
            for row in images
        ],
    )

    compose_started_ns = time.monotonic_ns()
    ready_elapsed_ns: dict[str, int] = {}
    peak_snapshots: dict[str, Any] = {}
    try:
        # Compose `up` waits on depends_on health and can abort during Postgres
        # first-boot init, when the temporary server stops before the real one
        # starts. Start independent services first, poll Docker health, then
        # start dependents. `--no-deps` keeps that ordering under this harness.
        up_stages = [
            [
                "postgres",
                "neo4j",
                "openshell-gateway-init",
                "openshell-public-web-image",
            ],
            ["litellm", "sandbox", "openshell-gateway"],
            ["langgraph", "skillogy", "time-window-resumer"],
        ]
        up_results: list[dict[str, Any]] = []
        up_returncode = 0
        for stage in up_stages:
            started = run_docker(
                [*compose, "up", "-d", "--no-build", "--no-deps", *stage],
                timeout=startup_timeout_seconds + 30,
                check=False,
                env=env,
            )
            up_results.append(
                {
                    "services": stage,
                    "returncode": started.returncode,
                    "stderr_tail": _redact_text("\n".join(started.stderr.splitlines()[-20:])),
                }
            )
            if started.returncode != 0:
                up_returncode = started.returncode
            stage_deadline = time.monotonic() + startup_timeout_seconds
            while time.monotonic() < stage_deadline:
                current = _observe_ready_and_peaks(
                    project=project,
                    compose_started_ns=compose_started_ns,
                    ready_elapsed_ns=ready_elapsed_ns,
                    peak_snapshots=peak_snapshots,
                )
                blocked = False
                for service in stage:
                    row = current.get(service)
                    if row is None or not _service_ready(service, row):
                        blocked = True
                        break
                if not blocked:
                    break
                time.sleep(1)
        write_json(
            output / "compose-up.json",
            {
                "returncode": up_returncode,
                "stages": up_results,
                "elapsed_ns": time.monotonic_ns() - compose_started_ns,
            },
        )
        if up_returncode != 0:
            limitations.append(
                "compose up returned a nonzero status; "
                "partial per-container samples were still collected where cgroups existed"
            )

        deadline = time.monotonic() + startup_timeout_seconds
        pending: list[str] = []
        while time.monotonic() < deadline:
            services = _observe_ready_and_peaks(
                project=project,
                compose_started_ns=compose_started_ns,
                ready_elapsed_ns=ready_elapsed_ns,
                peak_snapshots=peak_snapshots,
            )
            pending = []
            for service in STAGE0_REQUIRED_SERVICES:
                if service == "cli":
                    continue
                row = services.get(service)
                if row is None or not _service_ready(service, row):
                    pending.append(service)
            if not pending:
                break
            time.sleep(1)
        else:
            limitations.append(
                "one or more services were not ready before the startup timeout: "
                + ", ".join(pending)
            )

        cli_up = run_docker(
            [*compose_with_cli, "up", "-d", "--no-build", "--no-deps", "cli"],
            timeout=120,
            check=False,
            env=env,
        )
        write_json(
            output / "cli-up.json",
            {
                "returncode": cli_up.returncode,
                "stdout_tail": _redact_text("\n".join(cli_up.stdout.splitlines()[-20:])),
                "stderr_tail": _redact_text("\n".join(cli_up.stderr.splitlines()[-20:])),
            },
        )
        cli_deadline = time.monotonic() + 60
        while time.monotonic() < cli_deadline:
            services = _observe_ready_and_peaks(
                project=project,
                compose_started_ns=compose_started_ns,
                ready_elapsed_ns=ready_elapsed_ns,
                peak_snapshots=peak_snapshots,
            )
            cli_row = services.get("cli")
            if cli_row is not None and _service_ready("cli", cli_row):
                break
            time.sleep(1)

        containers = list_project_containers(project)
        write_json(
            output / "containers.json",
            [
                {key: value for key, value in row.items() if key != "pid"}
                for row in containers
            ],
        )
        services = _service_map(containers)
        startup = _startup_for_services(
            services,
            timeout_seconds=30,
            compose_started_ns=compose_started_ns,
            ready_elapsed_ns=ready_elapsed_ns,
        )
        write_json(output / "startup.json", startup)
        failed_logs: dict[str, str] = {}
        for row in startup:
            if row.get("status") in {"ready"}:
                continue
            container_id = row.get("container_id")
            if not container_id:
                continue
            logs = run_docker(
                ["logs", "--tail", "80", str(container_id)],
                timeout=30,
                check=False,
            )
            failed_logs[str(row.get("service"))] = _redact_text(logs.stdout + logs.stderr)
        if failed_logs:
            write_json(output / "failed-service-logs.json", failed_logs)

        disk_rows = []
        for service, row in services.items():
            disk_rows.append(
                inspect_container_disk(str(row["id"]), service=service).model_dump(mode="json")
            )
        write_json(output / "container-disk.json", disk_rows)
        write_csv(
            output / "container-disk.csv",
            disk_rows,
            [
                "service",
                "container_id",
                "image_id",
                "image_reference",
                "size_rw_bytes",
                "size_rootfs_bytes",
                "status",
                "reason",
            ],
        )

        startup_snapshots_probes, startup_snapshots = _snapshot_running(services)
        for service, snapshot in peak_snapshots.items():
            current = startup_snapshots.get(service)
            if current is None or current.get("status") != "valid":
                startup_snapshots[service] = snapshot
            elif int(snapshot.get("memory_peak_bytes") or 0) > int(
                current.get("memory_peak_bytes") or 0
            ):
                startup_snapshots[service] = {
                    **current,
                    "memory_peak_bytes": snapshot["memory_peak_bytes"],
                }
        write_json(
            output / "startup-to-idle-peaks.json",
            {
                "note": "memory.peak is the kernel peak since each container cgroup was created",
                "containers": startup_snapshots,
                "docker_parent": _outer_docker_cgroup_snapshot(),
            },
        )

        time.sleep(stabilize_seconds)
        idle_probes = {
            service: probe
            for service, probe in startup_snapshots_probes.items()
            if service in LONG_RUNNING_IDLE_SERVICES
        }
        idle: dict[str, Any]
        if idle_probes:
            idle = sample_idle_window(
                idle_probes,
                idle_seconds=idle_seconds,
                sample_interval_ms=sample_interval_ms,
            )
        else:
            idle = {
                "idle_seconds": idle_seconds,
                "sample_interval_ms": sample_interval_ms,
                "samples": [],
                "containers": {},
                "reason": "no long-running container cgroups were readable",
            }
            limitations.append("idle RSS/CPU could not be sampled from nested container cgroups")
        write_json(output / "idle.json", {key: value for key, value in idle.items() if key != "samples"})
        with (output / "idle-samples.jsonl").open("w", encoding="utf-8") as handle:
            for sample in idle.get("samples", []):
                handle.write(json.dumps(sample, sort_keys=True) + "\n")

        table = _table_from_partial(images, startup, disk_rows, idle.get("containers") or {})
        for row in table:
            peak = (startup_snapshots.get(row["service"]) or {}).get("memory_peak_bytes")
            idle_peak = row.get("memory_peak_bytes")
            if peak is not None and (idle_peak is None or int(peak) > int(idle_peak)):
                row["memory_peak_bytes"] = peak
        summary.update(
            {
                "stack_started": True,
                "compose_project": project,
                "compose_up_returncode": up_returncode,
                "startup": startup,
                "container_disk": disk_rows,
                "idle": idle.get("containers"),
                "startup_to_idle_peaks": startup_snapshots,
                "docker_parent_cgroup": _outer_docker_cgroup_snapshot(),
                "table": table,
                "limitations": limitations,
                "images": images,
            }
        )
        summary["artifacts"].extend(
            [
                str(output / "compose-up.json"),
                str(output / "containers.json"),
                str(output / "startup.json"),
                str(output / "container-disk.json"),
                str(output / "container-disk.csv"),
                str(output / "startup-to-idle-peaks.json"),
                str(output / "idle.json"),
                str(output / "idle-samples.jsonl"),
                str(output / "summary.json"),
                str(output / "REPORT.md"),
            ]
        )
        write_json(output / "summary.json", summary)
        (output / "REPORT.md").write_text(render_report(summary), encoding="utf-8")
        return summary
    finally:
        down = run_docker(
            [*compose_with_cli, "down", "--volumes", "--remove-orphans"],
            timeout=180,
            check=False,
            env=env,
        )
        write_json(
            output / "compose-down.json",
            {
                "returncode": down.returncode,
                "stderr_tail": _redact_text("\n".join(down.stderr.splitlines()[-20:])),
            },
        )
        # Runtime home contains ephemeral install secrets. Keep the directory but
        # overwrite the env file so committed evidence cannot include credentials.
        if env_file.exists():
            env_file.write_text("# redacted after measurement\n", encoding="utf-8")


def _image_size_for_service(images: list[dict[str, Any]], service: str, disk_rows: list[dict[str, Any]]) -> int | None:
    disk = next((row for row in disk_rows if row.get("service") == service), None)
    if disk and disk.get("image_reference"):
        match = next(
            (
                row
                for row in images
                if row.get("status") == "present"
                and (
                    row.get("reference") == disk.get("image_reference")
                    or disk.get("image_reference") in (row.get("repo_tags") or [])
                    or row.get("image_id") == disk.get("image_id")
                )
            ),
            None,
        )
        if match:
            return int(match["size_bytes"])
        inspected = inspect_image(str(disk["image_reference"]))
        if inspected.status == "present":
            return inspected.size_bytes
    aliases = {
        "postgres": "postgres:17-alpine",
        "neo4j": "neo4j:5.26.28-community",
        "openshell-gateway": "quay.io/ai-openshell/gateway:0.1.12",
        "openshell-gateway-init": "quay.io/ai-openshell/gateway:0.1.12",
        "openshell-public-web-image": "decepticon-public-web:local",
        "litellm": "ghcr.io/bittersecurity/decepticon-litellm:latest",
        "langgraph": "ghcr.io/bittersecurity/decepticon-langgraph:latest",
        "time-window-resumer": "ghcr.io/bittersecurity/decepticon-langgraph:latest",
        "cli": "ghcr.io/bittersecurity/decepticon-cli:latest",
        "sandbox": "ghcr.io/bittersecurity/decepticon-sandbox:latest",
        "skillogy": "ghcr.io/bittersecurity/decepticon-skillogy:latest",
    }
    reference = aliases.get(service)
    if reference:
        match = next((row for row in images if row.get("reference") == reference and row.get("status") == "present"), None)
        if match:
            return int(match["size_bytes"])
    return None


def _table_from_partial(
    images: list[dict[str, Any]],
    startup: list[dict[str, Any]],
    disk_rows: list[dict[str, Any]],
    idle: dict[str, Any],
) -> list[dict[str, Any]]:
    table: list[dict[str, Any]] = []
    startup_map = {row.get("service"): row for row in startup}
    for service in STAGE0_REQUIRED_SERVICES:
        start = startup_map.get(service) or {}
        idle_row = idle.get(service) or {}
        startup_ns = start.get("startup_elapsed_ns")
        table.append(
            {
                "service": service,
                "alias": start.get("alias")
                or next(
                    (alias for alias, target in A0_SERVICE_ALIASES.items() if target == service),
                    service,
                ),
                "image_size_bytes": _image_size_for_service(images, service, disk_rows),
                "startup_seconds": None if startup_ns is None else startup_ns / 1_000_000_000,
                "idle_rss_bytes": idle_row.get("idle_memory_current_bytes")
                if idle_row.get("idle_memory_current_bytes") is not None
                else (
                    (idle_row.get("idle_rss_bytes") or {}).get("value")
                    if isinstance(idle_row.get("idle_rss_bytes"), dict)
                    else None
                ),
                "idle_cpu_seconds": idle_row.get("idle_cpu_seconds"),
                "memory_peak_bytes": idle_row.get("memory_peak_bytes"),
                "status": start.get("status") or idle_row.get("status") or "unmeasured",
            }
        )
    return table
