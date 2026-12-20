from __future__ import annotations

import json
import os
import re
import signal
import subprocess
import time
from collections.abc import Callable
from pathlib import Path
from typing import Literal, Protocol

from pydantic import BaseModel, ConfigDict, Field, field_validator, model_validator


class StackLifecycleError(RuntimeError):
    pass


class LifecycleModel(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)


class StackIdentity(LifecycleModel):
    run_id: str = Field(pattern=r"^stage0-[0-9a-f]{16}$")
    stack_name: str = Field(pattern=r"^stage0-[0-9a-f]{8}$")
    project: str = Field(pattern=r"^decepticon-stage0-[0-9a-f]{8}$")
    engagement: str = Field(pattern=r"^stage0-target-[0-9a-f]{8}$")
    home: Path
    compose_files: tuple[Path, ...]
    env_file: Path
    expected_services: tuple[str, ...]

    @field_validator("home", "env_file")
    @classmethod
    def absolute_path(cls, value: Path) -> Path:
        if not value.is_absolute():
            raise ValueError("stack paths must be absolute")
        return value

    @model_validator(mode="after")
    def isolated_files(self) -> StackIdentity:
        home = self.home.resolve(strict=False)
        if not self.compose_files:
            raise ValueError("at least one Compose file is required")
        for path in (*self.compose_files, self.env_file):
            if not path.is_absolute() or not path.resolve(strict=False).is_relative_to(home):
                raise ValueError("Compose and env files must remain inside the isolated home")
        if not self.expected_services or len(self.expected_services) != len(
            set(self.expected_services)
        ):
            raise ValueError("expected services must be a nonempty unique closure")
        return self


class EngineResource(LifecycleModel):
    kind: Literal["container", "volume", "sandbox"]
    immutable_id: str = Field(pattern=r"^[A-Za-z0-9][A-Za-z0-9_.:-]{0,127}$")
    labels: dict[str, str]


class HostProcessIdentity(LifecycleModel):
    pid: int = Field(gt=1)
    start_ticks: int = Field(gt=0)
    executable: Path
    environment: dict[str, str]

    @field_validator("executable")
    @classmethod
    def absolute_executable(cls, value: Path) -> Path:
        if not value.is_absolute():
            raise ValueError("process executable must be absolute")
        return value


class StackEngine(Protocol):
    def discover(self, identity: StackIdentity) -> list[EngineResource]: ...

    def compose_down(self, identity: StackIdentity) -> None: ...

    def remove_exact(self, resource: EngineResource) -> None: ...


class HostProcessControl(Protocol):
    def snapshot(self, pid: int) -> HostProcessIdentity | None: ...

    def terminate_exact(self, identity: HostProcessIdentity) -> None: ...


class LocalHostProcessControl:
    _ENVIRONMENT_KEYS = (
        "DECEPTICON_HOME",
        "DECEPTICON_STACK_NAME",
        "DECEPTICON_COMPOSE_PROJECT",
        "DECEPTICON_STAGE0_RUN_ID",
    )

    def snapshot(self, pid: int) -> HostProcessIdentity | None:
        process = Path("/proc") / str(pid)
        try:
            stat = (process / "stat").read_text(encoding="utf-8")
            closing_parenthesis = stat.rfind(")")
            if closing_parenthesis < 0:
                raise StackLifecycleError(f"invalid /proc stat for pid {pid}")
            fields_after_name = stat[closing_parenthesis + 2 :].split()
            start_ticks = int(fields_after_name[19])
            executable = (process / "exe").resolve(strict=True)
            entries = (process / "environ").read_bytes().split(b"\0")
        except FileNotFoundError:
            return None
        except (IndexError, OSError, UnicodeDecodeError, ValueError) as exc:
            raise StackLifecycleError(
                f"cannot establish immutable process identity for pid {pid}: {exc}"
            ) from exc
        environment: dict[str, str] = {}
        for entry in entries:
            if b"=" not in entry:
                continue
            encoded_key, encoded_value = entry.split(b"=", 1)
            key = encoded_key.decode(errors="strict")
            if key in self._ENVIRONMENT_KEYS:
                environment[key] = encoded_value.decode(errors="strict")
        return HostProcessIdentity(
            pid=pid,
            start_ticks=start_ticks,
            executable=executable,
            environment=environment,
        )

    def terminate_exact(self, identity: HostProcessIdentity) -> None:
        if self.snapshot(identity.pid) != identity:
            raise StackLifecycleError("daemon process identity changed before termination")
        try:
            os.kill(identity.pid, signal.SIGTERM)
        except ProcessLookupError:
            return
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            if self.snapshot(identity.pid) != identity:
                return
            time.sleep(0.05)
        if self.snapshot(identity.pid) != identity:
            return
        os.kill(identity.pid, signal.SIGKILL)
        deadline = time.monotonic() + 2
        while time.monotonic() < deadline:
            if self.snapshot(identity.pid) != identity:
                return
            time.sleep(0.05)
        raise StackLifecycleError("exact daemon process survived SIGKILL")


class IsolatedDaemonLifecycle:
    """Own the launcher-spawn daemon only through immutable process identity."""

    def __init__(
        self,
        identity: StackIdentity,
        launcher: Path,
        control: HostProcessControl | None = None,
    ) -> None:
        self.identity = identity
        self.launcher = launcher.resolve(strict=True)
        self.control = control or LocalHostProcessControl()
        self._armed = False
        self._cleaned = False
        self.owned_process: HostProcessIdentity | None = None

    @property
    def run_dir(self) -> Path:
        return self.identity.home / "run"

    @property
    def pid_path(self) -> Path:
        return self.run_dir / f"opscontrol.{self.identity.stack_name}.pid"

    @property
    def socket_path(self) -> Path:
        return self.run_dir / f"ops.{self.identity.stack_name}.sock"

    @property
    def cleaned(self) -> bool:
        return self._cleaned

    def arm(self) -> None:
        if self._armed:
            return
        if self.run_dir.is_symlink() or self.pid_path.exists() or self.socket_path.exists():
            raise StackLifecycleError("isolated daemon pid/socket already exists; refusing startup")
        self._armed = True

    def _owns(self, process: HostProcessIdentity) -> bool:
        expected_environment = {
            "DECEPTICON_HOME": str(self.identity.home),
            "DECEPTICON_STACK_NAME": self.identity.stack_name,
            "DECEPTICON_COMPOSE_PROJECT": self.identity.project,
            "DECEPTICON_STAGE0_RUN_ID": self.identity.run_id,
        }
        return (
            process.executable.resolve(strict=False) == self.launcher
            and process.environment == expected_environment
        )

    def cleanup(self) -> None:
        if self._cleaned:
            return
        if not self._armed:
            raise StackLifecycleError("daemon cleanup must be armed before startup")
        if self.run_dir.is_symlink():
            raise StackLifecycleError("isolated daemon run directory became a symlink")
        if not self.pid_path.exists():
            if self.socket_path.exists():
                raise StackLifecycleError(
                    "ambiguous daemon ownership: socket exists without pid identity"
                )
            self._cleaned = True
            return
        try:
            raw_pid = self.pid_path.read_text(encoding="utf-8").strip()
            if not raw_pid.isdecimal():
                raise ValueError("pid is not decimal")
            pid = int(raw_pid)
        except (OSError, ValueError) as exc:
            raise StackLifecycleError(
                f"ambiguous daemon ownership: invalid pid file: {exc}"
            ) from exc
        process = self.control.snapshot(pid)
        if process is None or not self._owns(process):
            raise StackLifecycleError(
                "ambiguous daemon ownership: immutable process identity did not match"
            )
        self.control.terminate_exact(process)
        if self.control.snapshot(pid) == process:
            raise StackLifecycleError("daemon remained alive after exact termination")
        self.pid_path.unlink(missing_ok=True)
        self.socket_path.unlink(missing_ok=True)
        self.owned_process = process
        self._cleaned = True


def _claim_resource(
    identity: StackIdentity,
    resource: EngineResource,
    sandbox_bindings: dict[str, str],
) -> EngineResource | None:
    project = resource.labels.get("com.docker.compose.project")
    if resource.kind == "sandbox":
        expected_binding = sandbox_bindings.get(resource.immutable_id)
        if expected_binding is None:
            return None
        if resource.labels.get("decepticon-binding") != expected_binding:
            raise StackLifecycleError(
                f"registered sandbox binding changed: {resource.immutable_id}"
            )
        return resource
    if project != identity.project:
        return None
    if resource.kind == "container":
        service = resource.labels.get("com.docker.compose.service")
        if service not in identity.expected_services:
            raise StackLifecycleError(
                f"ambiguous project-owned container labels: {resource.immutable_id}"
            )
    return resource


class StackLifecycle:
    def __init__(self, identity: StackIdentity, engine: StackEngine) -> None:
        self.identity = identity
        self.engine = engine
        self._armed = False
        self._cleaned = False
        self.owned_resources: tuple[EngineResource, ...] = ()
        self._sandbox_bindings: dict[str, str] = {}

    @property
    def cleaned(self) -> bool:
        return self._cleaned

    def arm(self) -> None:
        if self._armed:
            return
        existing = [
            claimed
            for resource in self.engine.discover(self.identity)
            if (claimed := _claim_resource(self.identity, resource, self._sandbox_bindings))
            is not None
        ]
        if existing:
            raise StackLifecycleError(
                "unique stack identity already owns engine resources; refusing startup"
            )
        self._armed = True

    def register_sandbox(self, *, sandbox_id: str, binding: str) -> None:
        if not self._armed or self._cleaned:
            raise StackLifecycleError("sandbox registration requires an active lifecycle")
        if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.:-]{0,127}", sandbox_id):
            raise StackLifecycleError("sandbox id is not an immutable engine identifier")
        if not re.fullmatch(r"[a-z2-7]{52}", binding):
            raise StackLifecycleError("sandbox binding must be the full base32 SHA256")
        existing = self._sandbox_bindings.get(sandbox_id)
        if existing is not None and existing != binding:
            raise StackLifecycleError("sandbox id was registered with a different binding")
        self._sandbox_bindings[sandbox_id] = binding

    def execute(self, startup: Callable[[], None]) -> None:
        if not self._armed:
            raise StackLifecycleError("cleanup ownership must be armed before startup")
        startup_error: BaseException | None = None
        try:
            startup()
        except BaseException as exc:
            startup_error = exc
        try:
            self.cleanup()
        except BaseException as cleanup_error:
            message = f"stack cleanup failed: {cleanup_error}"
            if startup_error is not None:
                message += f" (after startup failure: {startup_error})"
            raise StackLifecycleError(message) from cleanup_error
        if startup_error is not None:
            raise startup_error

    def cleanup(self) -> None:
        if self._cleaned:
            return
        discovery_error: BaseException | None = None
        claimed: list[EngineResource] = []
        try:
            for resource in self.engine.discover(self.identity):
                owner = _claim_resource(self.identity, resource, self._sandbox_bindings)
                if owner is not None:
                    claimed.append(owner)
        except BaseException as exc:
            discovery_error = exc

        down_error: BaseException | None = None
        try:
            self.engine.compose_down(self.identity)
        except BaseException as exc:
            down_error = exc

        if discovery_error is not None:
            raise StackLifecycleError(
                f"ambiguous cleanup inventory: {discovery_error}"
            ) from discovery_error
        if down_error is not None:
            raise StackLifecycleError(str(down_error)) from down_error

        for resource in claimed:
            self.engine.remove_exact(resource)
        self.owned_resources = tuple(claimed)
        self._cleaned = True


class LocalDockerStackEngine:
    def __init__(self, docker: str = "docker", *, endpoint: str | None = None) -> None:
        self.docker = docker
        self.endpoint = endpoint

    def _docker(self, *arguments: str) -> list[str]:
        command = [self.docker]
        if self.endpoint is not None:
            command.extend(["--host", self.endpoint])
        command.extend(arguments)
        return command

    def _run(self, command: list[str], *, check: bool = True) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            command,
            check=check,
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )

    def _inspect_resources(
        self, kind: Literal["container", "volume"], resource_ids: list[str]
    ) -> list[EngineResource]:
        resources: list[EngineResource] = []
        for resource_id in resource_ids:
            command = (
                self._docker("inspect", resource_id)
                if kind == "container"
                else self._docker("volume", "inspect", resource_id)
            )
            payload = json.loads(self._run(command).stdout)
            if not isinstance(payload, list) or len(payload) != 1:
                raise StackLifecycleError(f"ambiguous Docker inspect result: {resource_id}")
            row = payload[0]
            immutable_id = str(row.get("Id") or row.get("Name") or "")
            labels = (
                row.get("Config", {}).get("Labels") if kind == "container" else row.get("Labels")
            )
            if not immutable_id or not isinstance(labels, dict):
                raise StackLifecycleError(f"incomplete Docker identity: {resource_id}")
            resources.append(
                EngineResource(
                    kind=kind,
                    immutable_id=immutable_id,
                    labels={str(key): str(value) for key, value in labels.items()},
                )
            )
        return resources

    def discover(self, identity: StackIdentity) -> list[EngineResource]:
        project_label = f"label=com.docker.compose.project={identity.project}"
        containers = self._run(
            self._docker("ps", "-aq", "--filter", project_label)
        ).stdout.splitlines()
        volumes = self._run(
            self._docker("volume", "ls", "-q", "--filter", project_label)
        ).stdout.splitlines()
        return [
            *self._inspect_resources("container", [value for value in containers if value]),
            *self._inspect_resources("volume", [value for value in volumes if value]),
        ]

    def _compose_command(self, identity: StackIdentity) -> list[str]:
        command = self._docker("compose", "-p", identity.project)
        for compose_file in identity.compose_files:
            command.extend(["-f", str(compose_file)])
        command.extend(
            [
                "--env-file",
                str(identity.env_file),
                "--profile",
                "cli",
                "--profile",
                "openshell",
            ]
        )
        return command

    def compose_down(self, identity: StackIdentity) -> None:
        self._run(
            [
                *self._compose_command(identity),
                "down",
                "--volumes",
                "--remove-orphans",
            ]
        )

    def remove_exact(self, resource: EngineResource) -> None:
        if resource.kind == "container":
            result = self._run(self._docker("rm", "-f", resource.immutable_id), check=False)
            if result.returncode and "No such container" not in result.stderr:
                raise StackLifecycleError(result.stderr.strip())
            return
        if resource.kind == "volume":
            result = self._run(self._docker("volume", "rm", resource.immutable_id), check=False)
            if result.returncode and "no such volume" not in result.stderr.lower():
                raise StackLifecycleError(result.stderr.strip())
            return
        raise StackLifecycleError(
            "OpenShell sandbox removal requires an exact-ID sandbox engine adapter"
        )
