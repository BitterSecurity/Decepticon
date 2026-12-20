from __future__ import annotations

import hashlib
import json
import os
import platform as platform_module
import pty
import select
import shutil
import signal
import subprocess
import threading
import time
import uuid
from dataclasses import dataclass
from datetime import UTC, datetime, timedelta
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any, Protocol

from benchmark.product_runtime.cli import SourceRevision, validate_source_revision
from benchmark.product_runtime.engine import (
    NestedDockerEngine,
    NestedEngineControl,
    NestedEngineIdentity,
)
from benchmark.product_runtime.lifecycle import (
    HostProcessControl,
    IsolatedDaemonLifecycle,
    LocalDockerStackEngine,
    StackEngine,
    StackIdentity,
    StackLifecycle,
)
from benchmark.product_runtime.runner import (
    BaselineDriverError,
    DriverEvidence,
    DriverPreflight,
    TrialRequest,
)


def canonical_request_sha256(request: dict[str, Any]) -> str:
    encoded = json.dumps(
        request,
        ensure_ascii=False,
        separators=(",", ":"),
        sort_keys=True,
    ).encode()
    return hashlib.sha256(encoded).hexdigest()


@dataclass(frozen=True)
class ReplayStep:
    request_sha256: str
    response: dict[str, Any]


class StrictReplayServer:
    def __init__(self, steps: list[ReplayStep]) -> None:
        self._steps = tuple(steps)
        self._cursor = 0
        self._lock = threading.Lock()
        self._httpd: ThreadingHTTPServer | None = None
        self._thread: threading.Thread | None = None
        self.requests: list[dict[str, Any]] = []

    @property
    def consumed_steps(self) -> int:
        return self._cursor

    @property
    def base_url(self) -> str:
        if self._httpd is None:
            raise RuntimeError("replay server is not running")
        return f"http://127.0.0.1:{self._httpd.server_port}/v1"

    def start(self) -> None:
        if self._httpd is not None:
            raise RuntimeError("replay server already started")
        fixture = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, format: str, *args: object) -> None:
                return None

            def _send(self, status: int, payload: dict[str, Any]) -> None:
                encoded = json.dumps(payload, sort_keys=True).encode()
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(encoded)))
                self.end_headers()
                self.wfile.write(encoded)

            def do_GET(self) -> None:
                if self.path == "/v1/models":
                    self._send(
                        200,
                        {
                            "object": "list",
                            "data": [{"id": "stage0", "object": "model"}],
                        },
                    )
                    return
                self._send(404, {"error": {"message": "endpoint_not_allowed"}})

            def do_POST(self) -> None:
                if self.path != "/v1/chat/completions":
                    self._send(404, {"error": {"message": "endpoint_not_allowed"}})
                    return
                try:
                    length = int(self.headers.get("Content-Length", ""))
                    request = json.loads(self.rfile.read(length))
                    if not isinstance(request, dict):
                        raise ValueError("request must be an object")
                except (ValueError, json.JSONDecodeError):
                    self._send(400, {"error": {"message": "invalid_json"}})
                    return
                digest = canonical_request_sha256(request)
                with fixture._lock:
                    fixture.requests.append({"request_sha256": digest, "request": request})
                    if fixture._cursor >= len(fixture._steps):
                        self._send(409, {"error": {"message": "replay_exhausted"}})
                        return
                    step = fixture._steps[fixture._cursor]
                    if digest != step.request_sha256:
                        self._send(
                            409,
                            {
                                "error": {
                                    "message": "replay_request_mismatch",
                                    "observed_sha256": digest,
                                }
                            },
                        )
                        return
                    fixture._cursor += 1
                    response = step.response
                self._send(200, response)

        self._httpd = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self._thread = threading.Thread(target=self._httpd.serve_forever, daemon=True)
        self._thread.start()

    def assert_consumed(self) -> None:
        if self._cursor != len(self._steps):
            raise BaselineDriverError(
                f"replay did not consume every predeclared step: {self._cursor}/{len(self._steps)}"
            )

    def close(self) -> None:
        if self._httpd is None:
            return
        self._httpd.shutdown()
        self._httpd.server_close()
        if self._thread is not None:
            self._thread.join(timeout=5)
        self._httpd = None
        self._thread = None


class ProductSystem(Protocol):
    def source_revision(self, source_root: Path, grounding: str) -> SourceRevision: ...

    def source_dirty(self, source_root: Path) -> bool: ...

    def run(
        self,
        command: list[str],
        *,
        cwd: Path,
        env: dict[str, str] | None = None,
    ) -> str: ...

    def which(self, executable: str) -> str | None: ...

    def cgroup_controllers(self) -> tuple[str, ...]: ...

    def platform(self) -> tuple[str, str, str]: ...


class LocalProductSystem:
    def source_revision(self, source_root: Path, grounding: str) -> SourceRevision:
        return validate_source_revision(source_root, grounding)

    def source_dirty(self, source_root: Path) -> bool:
        return bool(
            self.run(
                ["git", "status", "--porcelain=v1"],
                cwd=source_root,
            )
        )

    def run(
        self,
        command: list[str],
        *,
        cwd: Path,
        env: dict[str, str] | None = None,
    ) -> str:
        completed = subprocess.run(
            command,
            cwd=cwd,
            env=env,
            check=True,
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        return completed.stdout.strip()

    def which(self, executable: str) -> str | None:
        return shutil.which(executable)

    def cgroup_controllers(self) -> tuple[str, ...]:
        path = Path("/sys/fs/cgroup/cgroup.controllers")
        if not path.is_file():
            return ()
        return tuple(path.read_text(encoding="utf-8").split())

    def platform(self) -> tuple[str, str, str]:
        return (
            platform_module.system(),
            platform_module.release(),
            platform_module.machine(),
        )


def _launcher_pty_command(
    launcher: Path,
    arguments: list[str],
    env: dict[str, str],
    *,
    timeout: float = 20,
    diagnostic: Path | None = None,
) -> str:
    master, slave = pty.openpty()
    process = subprocess.Popen(
        [str(launcher), *arguments],
        stdin=slave,
        stdout=slave,
        stderr=slave,
        env=env,
        close_fds=True,
        start_new_session=True,
    )
    os.close(slave)
    output = bytearray()
    deadline = time.monotonic() + timeout
    timed_out = False
    try:
        while process.poll() is None:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                os.killpg(process.pid, signal.SIGKILL)
                timed_out = True
                break
            readable, _, _ = select.select([master], [], [], min(remaining, 0.1))
            if readable:
                try:
                    output.extend(os.read(master, 65536))
                except OSError:
                    break
        while True:
            readable, _, _ = select.select([master], [], [], 0)
            if not readable:
                break
            try:
                chunk = os.read(master, 65536)
            except OSError:
                break
            if not chunk:
                break
            output.extend(chunk)
    finally:
        os.close(master)
        if process.poll() is None:
            os.killpg(process.pid, signal.SIGKILL)
        process.wait()
    decoded = output.decode(errors="replace")
    if diagnostic is not None:
        diagnostic.write_text(decoded, encoding="utf-8")
    if timed_out:
        raise BaselineDriverError(
            f"launcher PTY command timed out: {arguments[0]}; diagnostics preserved"
        )
    if process.returncode != 0:
        raise BaselineDriverError(
            f"launcher PTY command exited {process.returncode}: {arguments[0]}"
        )
    return decoded


class ProductTrialDriver:
    """Real, fail-closed host adapter for the Stage-0 product workload.

    The landed slice qualifies source/host inputs, owns an isolated daemon and
    Compose stack by immutable identity, then drives real serve/attach commands.
    It intentionally fails closed before a receipt until public product oracles
    and complete metric capture are implemented.
    """

    def __init__(
        self,
        *,
        source_root: Path,
        launcher: Path,
        system: ProductSystem | None = None,
        stack_engine: StackEngine | None = None,
        nested_engine: NestedEngineControl | None = None,
        process_control: HostProcessControl | None = None,
        diagnostic: bool = False,
    ) -> None:
        self.source_root = source_root.resolve(strict=True)
        self.launcher = launcher.resolve(strict=True)
        self.system = system or LocalProductSystem()
        self.stack_engine = stack_engine
        self.nested_engine = nested_engine or NestedDockerEngine()
        self.process_control = process_control
        self.diagnostic = diagnostic
        self._preflight: DriverPreflight | None = None

    def preflight(self) -> DriverPreflight:
        if not self.launcher.is_file() or not os.access(self.launcher, os.X_OK):
            raise BaselineDriverError("supplied launcher is not an executable file")
        implementation_path = (
            self.source_root / "benchmark/product_runtime/implementations/python-langgraph.v1.json"
        )
        implementation = json.loads(implementation_path.read_text(encoding="utf-8"))
        grounding = str(implementation["source_commit"])
        revision = self.system.source_revision(self.source_root, grounding)
        dirty = self.system.source_dirty(self.source_root)
        if dirty and not self.diagnostic:
            raise BaselineDriverError("qualifying baseline capture requires a clean source tree")
        controllers = self.system.cgroup_controllers()
        if not {"cpu", "memory", "pids"}.issubset(controllers):
            raise BaselineDriverError("cgroup-v2 cpu, memory, and pids controllers are required")
        docker = self.system.which("docker")
        systemd_run = self.system.which("systemd-run")
        if docker is None or systemd_run is None:
            raise BaselineDriverError("docker and systemd-run are required")
        self.system.run(
            [docker, "version", "--format", "{{.Server.Version}}"],
            cwd=self.source_root,
        )
        self.system.run([docker, "compose", "version", "--short"], cwd=self.source_root)
        self.system.platform()
        self._preflight = DriverPreflight(
            grounding_commit=revision.grounding_commit,
            actual_commit=revision.actual_commit,
            source_dirty=dirty,
            source_delta_paths=revision.changed_paths,
        )
        return self._preflight

    def _prepare_install(self, request: TrialRequest, replay: StrictReplayServer) -> Path:
        home = request.task_root / "decepticon-home"
        home.mkdir(mode=0o700)
        compose_file = home / "docker-compose.yml"
        env_example = home / ".env.example"
        shutil.copy2(self.source_root / "docker-compose.yml", compose_file)
        shutil.copy2(self.source_root / ".env.example", env_example)
        for directory in ("config", "containers"):
            target = home / directory
            shutil.copytree(self.source_root / directory, target, symlinks=False)
            for path in sorted(target.rglob("*"), reverse=True):
                os.chmod(path, 0o500 if path.is_dir() else 0o400)
            os.chmod(target, 0o500)
        os.chmod(compose_file, 0o400)
        os.chmod(env_example, 0o400)
        (home / "workspace").mkdir(mode=0o700)
        replay_port = replay.base_url.split(":")[2].split("/")[0]
        env_text = "\n".join(
            [
                "DECEPTICON_AUTH_PRIORITY=custom_openai_api",
                f"CUSTOM_OPENAI_API_BASE=http://host.docker.internal:{replay_port}/v1",
                "CUSTOM_OPENAI_API_KEY=stage0-local-replay-key-00000000",
                "CUSTOM_OPENAI_MODEL=stage0",
                "DECEPTICON_MODEL_OVERRIDE=custom/stage0",
                "DECEPTICON_TELEMETRY=off",
                "LITELLM_MASTER_KEY=sk-stage0-master-0000000000000000",
                "LITELLM_SALT_KEY=sk-stage0-salt-000000000000000000",
                "POSTGRES_PASSWORD=stage0-postgres",
                "NEO4J_PASSWORD=stage0-neo4j",
                "DECEPTICON_STARTUP_TIMEOUT_SECONDS=600",
            ]
        )
        env_file = home / ".env"
        env_file.write_text(env_text + "\n", encoding="utf-8")
        os.chmod(env_file, 0o600)
        return home

    def _prepare_engagement(self, identity: StackIdentity) -> None:
        workspace = identity.home / "workspace" / identity.engagement
        plan = workspace / "plan"
        plan.mkdir(mode=0o700, parents=True)
        started = datetime.now(UTC)
        roe = {
            "engagement_name": identity.engagement,
            "machine_enforcement": {
                "in_scope": ["127.0.0.1"],
                "out_of_scope": ["0.0.0.0/0"],
                "authorized_windows": [
                    {
                        "start": started.isoformat().replace("+00:00", "Z"),
                        "end": (started + timedelta(hours=2)).isoformat().replace("+00:00", "Z"),
                    }
                ],
                "forbidden_destinations": ["169.254.169.254"],
                "allow_cloud_metadata": False,
                "allow_sensitive_tlds": False,
            },
        }
        roe_path = plan / "roe.json"
        roe_path.write_text(json.dumps(roe, indent=2, sort_keys=True) + "\n", encoding="utf-8")
        os.chmod(roe_path, 0o600)

    def _launcher_environment(
        self,
        request: TrialRequest,
        identity: StackIdentity,
        nested_identity: NestedEngineIdentity,
    ) -> dict[str, str]:
        host_home = request.task_root / "host-home"
        host_home.mkdir(mode=0o700, exist_ok=True)
        return {
            **os.environ,
            "HOME": str(host_home),
            "DECEPTICON_HOME": str(identity.home),
            "DECEPTICON_STACK_NAME": identity.stack_name,
            "DECEPTICON_COMPOSE_PROJECT": identity.project,
            "DECEPTICON_STAGE0_RUN_ID": identity.run_id,
            "DECEPTICON_VERSION": "dev",
            "AUTO_UPDATE": "false",
            "DOCKER_HOST": nested_identity.endpoint,
        }

    def _serve(
        self,
        identity: StackIdentity,
        child_env: dict[str, str],
        diagnostic: Path,
    ) -> None:
        command = [
            str(self.launcher),
            "serve",
            "--engagement",
            identity.engagement,
            "--no-update",
        ]
        try:
            completed = subprocess.run(
                command,
                env=child_env,
                text=True,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                timeout=900,
            )
        except subprocess.TimeoutExpired as exc:
            (diagnostic / "serve-timeout.log").write_text(
                f"stdout:\n{exc.stdout or ''}\nstderr:\n{exc.stderr or ''}\n",
                encoding="utf-8",
            )
            raise BaselineDriverError("launcher serve timed out after 900 seconds") from exc
        (diagnostic / "serve.stdout.log").write_text(completed.stdout, encoding="utf-8")
        (diagnostic / "serve.stderr.log").write_text(completed.stderr, encoding="utf-8")
        if completed.returncode != 0:
            raise BaselineDriverError(
                f"launcher serve exited {completed.returncode}; diagnostics preserved"
            )

    def capture(self, request: TrialRequest):
        if self._preflight is None:
            raise BaselineDriverError("driver preflight must run before capture")
        diagnostic = request.task_root / "diagnostic"
        diagnostic.mkdir(mode=0o700)
        nested_identity = self.nested_engine.start(request.task_root, run_id=request.attempt_id)
        replay = StrictReplayServer([])
        try:
            replay.start()
            home = self._prepare_install(request, replay)
            docker = self.system.which("docker")
            if docker is None:
                raise BaselineDriverError("docker disappeared after preflight")
            token = uuid.uuid4().hex
            identity = StackIdentity(
                run_id=f"stage0-{token[:16]}",
                stack_name=f"stage0-{token[:8]}",
                project=f"decepticon-stage0-{token[:8]}",
                engagement=f"stage0-target-{token[:8]}",
                home=home,
                compose_files=(home / "docker-compose.yml",),
                env_file=home / ".env",
                expected_services=tuple(request.implementation.required_services),
            )
            child_env = self._launcher_environment(request, identity, nested_identity)
            command = [
                docker,
                "compose",
                "-p",
                identity.project,
                "-f",
                str(home / "docker-compose.yml"),
                "--env-file",
                str(home / ".env"),
                "--profile",
                "cli",
                "--profile",
                "openshell",
                "config",
                "--services",
            ]
            services = tuple(
                line
                for line in self.system.run(command, cwd=home, env=child_env).splitlines()
                if line
            )
            expected_services = set(request.implementation.required_services)
            if set(services) != expected_services or len(services) != len(expected_services):
                raise BaselineDriverError(
                    "rendered Compose closure differs from the frozen 11-service boundary: "
                    f"expected {sorted(expected_services)}, got {sorted(services)}"
                )
            self._prepare_engagement(identity)
            help_output = _launcher_pty_command(self.launcher, ["--help"], child_env)
            (diagnostic / "launcher-help.log").write_text(help_output, encoding="utf-8")
            preflight_path = diagnostic / "preflight.json"
            preflight_path.write_text(
                json.dumps(
                    {
                        "attempt_id": request.attempt_id,
                        "rendered_services": sorted(services),
                        "replay_base_url": replay.base_url,
                        "product_started": False,
                        "stack_identity": identity.model_dump(mode="json"),
                        "blocker": None,
                    },
                    indent=2,
                    sort_keys=True,
                )
                + "\n",
                encoding="utf-8",
            )
            stack_engine = self.stack_engine or LocalDockerStackEngine(
                docker, endpoint=nested_identity.endpoint
            )
            lifecycle = StackLifecycle(identity, stack_engine)
            daemon = IsolatedDaemonLifecycle(identity, self.launcher, self.process_control)
            cleanup_complete = False
            blocker: str | None = None
            try:
                lifecycle.arm()
                daemon.arm()

                def startup() -> None:
                    try:
                        self._serve(identity, child_env, diagnostic)
                        attach_output = _launcher_pty_command(
                            self.launcher,
                            [
                                "attach",
                                identity.engagement,
                                "--no-update",
                                "--no-alt-screen",
                            ],
                            child_env,
                            timeout=30,
                            diagnostic=diagnostic / "attach.log",
                        )
                        (diagnostic / "attach.log").write_text(attach_output, encoding="utf-8")
                        raise BaselineDriverError(
                            "PRODUCT_ORACLES_NOT_IMPLEMENTED: launcher serve/attach completed; "
                            "public API and metric oracles are the next TDD unit"
                        )
                    finally:
                        daemon.cleanup()

                lifecycle.execute(startup)
                cleanup_complete = True
            except BaseException as exc:
                blocker = f"{type(exc).__name__}: {exc}"
                raise
            finally:
                cleanup_complete = cleanup_complete or lifecycle.cleaned
                preflight_payload = json.loads(preflight_path.read_text(encoding="utf-8"))
                preflight_payload["blocker"] = blocker
                preflight_path.write_text(
                    json.dumps(preflight_payload, indent=2, sort_keys=True) + "\n",
                    encoding="utf-8",
                )
                (diagnostic / "lifecycle.json").write_text(
                    json.dumps(
                        {
                            "identity": identity.model_dump(mode="json"),
                            "cleanup_complete": cleanup_complete,
                            "blocker": blocker,
                            "daemon_cleanup_complete": daemon.cleaned,
                            "daemon_owned_process": (
                                daemon.owned_process.model_dump(mode="json")
                                if daemon.owned_process is not None
                                else None
                            ),
                            "owned_resources": [
                                resource.model_dump(mode="json")
                                for resource in lifecycle.owned_resources
                            ],
                            "shared_start_mode": "clients/launcher/cmd/start.go:runStartMode",
                        },
                        indent=2,
                        sort_keys=True,
                    )
                    + "\n",
                    encoding="utf-8",
                )
        finally:
            replay.close()
            self.nested_engine.stop(nested_identity)
        raise BaselineDriverError("product lifecycle returned without an attempt record")

    def evidence(self) -> DriverEvidence:
        raise BaselineDriverError("no qualifying evidence exists before live scenario support")
