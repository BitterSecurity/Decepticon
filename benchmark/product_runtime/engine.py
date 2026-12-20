from __future__ import annotations

import base64
import hashlib
import ipaddress
import os
import re
import subprocess
import time
from pathlib import Path
from typing import Protocol

from pydantic import BaseModel, ConfigDict, Field, field_validator

DIND_IMAGE = "docker.io/library/docker:29.1-dind"
DIND_IMAGE_DIGEST = "sha256:3a33fc81fa4d38360f490f5b900e9846f725db45bb1d9b1fe02d849bd42a5cf2"


class NestedEngineError(RuntimeError):
    pass


class DockerCommand(Protocol):
    def run(self, command: list[str]) -> str: ...


class LocalDockerCommand:
    def run(self, command: list[str]) -> str:
        try:
            completed = subprocess.run(
                command,
                check=True,
                text=True,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                timeout=60,
            )
        except (OSError, subprocess.SubprocessError) as exc:
            raise NestedEngineError(f"Docker command failed: {command[1]}: {exc}") from exc
        return completed.stdout.strip()


class NestedEngineIdentity(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    run_id: str
    container_id: str = Field(pattern=r"^[0-9a-f]{64}$")
    container_name: str = Field(pattern=r"^decepticon-stage0-engine-[0-9a-f]{12}$")
    endpoint: str
    host_gateway: str
    data_root: Path
    openshell_root: Path
    task_volume: str = Field(pattern=r"^decepticon-stage0-root-[0-9a-f]{12}$")
    launcher_path: Path
    docker_version: str
    image: str
    image_digest: str = Field(pattern=r"^sha256:[0-9a-f]{64}$")

    @field_validator("data_root", "openshell_root", "launcher_path")
    @classmethod
    def absolute_root(cls, value: Path) -> Path:
        if not value.is_absolute():
            raise ValueError("nested engine roots must be absolute")
        return value

    @field_validator("host_gateway")
    @classmethod
    def ipv4_gateway(cls, value: str) -> str:
        if not isinstance(ipaddress.ip_address(value), ipaddress.IPv4Address):
            raise ValueError("nested engine gateway must be IPv4")
        return value


class NestedEngineControl(Protocol):
    def start(self, task_root: Path, *, run_id: str) -> NestedEngineIdentity: ...

    def sync_task_root(
        self,
        identity: NestedEngineIdentity,
        task_root: Path,
        launcher: Path,
    ) -> None: ...

    def launcher_command(
        self,
        identity: NestedEngineIdentity,
        arguments: list[str],
        environment: dict[str, str],
        *,
        interactive: bool,
    ) -> list[str]: ...

    def read_task_text(self, identity: NestedEngineIdentity, path: Path) -> str: ...

    def stop(self, identity: NestedEngineIdentity) -> None: ...


class NestedDockerEngine:
    def __init__(self, *, docker: DockerCommand | None = None) -> None:
        self.docker = docker or LocalDockerCommand()

    @staticmethod
    def _safe_root(task_root: Path) -> Path:
        if not task_root.is_absolute() or not task_root.is_dir() or task_root.is_symlink():
            raise NestedEngineError(
                "nested engine task root must be an existing absolute directory"
            )
        root = task_root.resolve(strict=True)
        if any(character in str(root) for character in (",", "\n", "\r")):
            raise NestedEngineError("nested engine task root cannot be encoded as a mount")
        return root

    @staticmethod
    def _identity_name(root: Path) -> str:
        suffix = hashlib.sha256(os.fsencode(root)).hexdigest()[:12]
        return f"decepticon-stage0-engine-{suffix}"

    @staticmethod
    def _volume_name(root: Path) -> str:
        suffix = hashlib.sha256(b"task-volume\0" + os.fsencode(root)).hexdigest()[:12]
        return f"decepticon-stage0-root-{suffix}"

    def _inspect(self, container_id: str) -> tuple[str, bool, str, str | None]:
        output = self.docker.run(
            [
                "docker",
                "inspect",
                "--format",
                '{{.Id}} {{.State.Running}} {{index .Config.Labels "decepticon.stage0.engine"}} {{range .NetworkSettings.Networks}}{{.Gateway}}{{end}}',
                container_id,
            ]
        )
        fields = output.split()
        if len(fields) not in (3, 4) or not re.fullmatch(r"[0-9a-f]{64}", fields[0]):
            raise NestedEngineError("nested engine inspect identity is malformed")
        host_gateway = fields[3] if len(fields) == 4 else None
        if host_gateway is not None:
            try:
                ipaddress.IPv4Address(host_gateway)
            except ipaddress.AddressValueError as exc:
                raise NestedEngineError("nested engine gateway is malformed") from exc
        return fields[0], fields[1] == "true", fields[2], host_gateway

    def _remove_container(self, container_id: str, run_id: str) -> None:
        matches = self.docker.run(
            [
                "docker",
                "ps",
                "-aq",
                "--no-trunc",
                "--filter",
                f"id={container_id}",
                "--filter",
                f"label=decepticon.stage0.engine={run_id}",
            ]
        ).splitlines()
        if not matches:
            return
        if matches != [container_id]:
            raise NestedEngineError("nested engine cleanup inventory is ambiguous")
        inspected_id, _, label, _ = self._inspect(container_id)
        if inspected_id != container_id or label != run_id:
            raise NestedEngineError("nested engine identity changed before exact cleanup")
        removed = self.docker.run(["docker", "rm", "--force", container_id])
        if removed != container_id:
            raise NestedEngineError("nested engine cleanup did not confirm the exact container")

    def _remove_task_volume(self, task_volume: str, run_id: str) -> None:
        matches = self.docker.run(
            [
                "docker",
                "volume",
                "ls",
                "-q",
                "--filter",
                f"name={task_volume}",
                "--filter",
                f"label=decepticon.stage0.engine={run_id}",
            ]
        ).splitlines()
        if not matches:
            return
        if matches != [task_volume]:
            raise NestedEngineError("nested engine task volume inventory is ambiguous")
        volume = self.docker.run(
            [
                "docker",
                "volume",
                "inspect",
                "--format",
                '{{.Name}} {{index .Labels "decepticon.stage0.engine"}}',
                task_volume,
            ]
        ).split()
        if volume != [task_volume, run_id]:
            raise NestedEngineError("nested engine task volume identity changed before cleanup")
        removed = self.docker.run(["docker", "volume", "rm", task_volume])
        if removed != task_volume:
            raise NestedEngineError("nested engine task volume cleanup was not confirmed")

    def start(self, task_root: Path, *, run_id: str) -> NestedEngineIdentity:
        root = self._safe_root(task_root)
        if not run_id or any(character.isspace() for character in run_id):
            raise NestedEngineError("nested engine run id is invalid")
        data_root = root / "engine-data"
        socket_root = root / "socket"
        openshell_root = root / "openshell"
        for path in (data_root, socket_root, openshell_root):
            if path.exists() or path.is_symlink():
                raise NestedEngineError(f"nested engine root already exists: {path}")
            path.mkdir(mode=0o700)
        endpoint = f"unix://{socket_root}/docker.sock"
        name = self._identity_name(root)
        task_volume = self._volume_name(root)
        launcher_path = root / "stage0-launcher"
        volume_created = False
        container_id: str | None = None
        try:
            created_volume = self.docker.run(
                [
                    "docker",
                    "volume",
                    "create",
                    "--label",
                    f"decepticon.stage0.engine={run_id}",
                    task_volume,
                ]
            )
            volume_created = True
            if created_volume != task_volume:
                raise NestedEngineError("nested engine task volume identity is malformed")
            command = [
                "docker",
                "run",
                "--detach",
                "--privileged",
                "--name",
                name,
                "--label",
                f"decepticon.stage0.engine={run_id}",
                "--env",
                "DOCKER_TLS_CERTDIR=",
                "--mount",
                f"type=bind,src={data_root},dst=/var/lib/docker",
                "--mount",
                f"type=bind,src={socket_root},dst=/run/stage0",
                "--mount",
                f"type=bind,src={openshell_root},dst=/var/lib/openshell",
                "--mount",
                f"type=volume,src={task_volume},dst={root}",
                f"{DIND_IMAGE}@{DIND_IMAGE_DIGEST}",
                "--host=unix:///run/stage0/docker.sock",
                "--host=unix:///var/run/docker.sock",
                "--data-root=/var/lib/docker",
                "--exec-root=/run/docker-exec",
                "--pidfile=/run/docker.pid",
                "--storage-driver=overlay2",
                "--tls=false",
            ]
            started_id = self.docker.run(command)
            if not re.fullmatch(r"[0-9a-f]{64}", started_id):
                raise NestedEngineError("nested engine start returned an invalid container id")
            container_id = started_id
            inspected_id, running, label, host_gateway = self._inspect(container_id)
            if (
                inspected_id != container_id
                or not running
                or label != run_id
                or host_gateway is None
            ):
                raise NestedEngineError("nested engine immutable identity did not match startup")

            deadline = time.monotonic() + 30
            last_error: Exception | None = None
            while time.monotonic() < deadline:
                try:
                    self.docker.run(
                        [
                            "docker",
                            "exec",
                            container_id,
                            "chmod",
                            "0666",
                            "/run/stage0/docker.sock",
                        ]
                    )
                    version = self.docker.run(
                        [
                            "docker",
                            "--host",
                            endpoint,
                            "info",
                            "--format",
                            "{{.ServerVersion}}",
                        ]
                    )
                    if version:
                        break
                except NestedEngineError as exc:
                    last_error = exc
                time.sleep(0.2)
            else:
                raise NestedEngineError(f"nested engine did not become ready: {last_error}")
        except BaseException as startup_error:
            cleanup_errors: list[BaseException] = []
            if container_id is not None:
                try:
                    self._remove_container(container_id, run_id)
                except BaseException as exc:
                    cleanup_errors.append(exc)
            if volume_created:
                try:
                    self._remove_task_volume(task_volume, run_id)
                except BaseException as exc:
                    cleanup_errors.append(exc)
            if cleanup_errors:
                details = "; ".join(str(error) for error in cleanup_errors)
                raise NestedEngineError(
                    f"nested engine startup failed: {startup_error}; cleanup failed: {details}"
                ) from cleanup_errors[0]
            raise

        return NestedEngineIdentity(
            run_id=run_id,
            container_id=container_id,
            container_name=name,
            endpoint=endpoint,
            host_gateway=host_gateway,
            data_root=data_root,
            openshell_root=openshell_root,
            task_volume=task_volume,
            launcher_path=launcher_path,
            docker_version=version,
            image=DIND_IMAGE,
            image_digest=DIND_IMAGE_DIGEST,
        )

    def sync_task_root(
        self,
        identity: NestedEngineIdentity,
        task_root: Path,
        launcher: Path,
    ) -> None:
        root = self._safe_root(task_root)
        if root != identity.data_root.parent or self._volume_name(root) != identity.task_volume:
            raise NestedEngineError("nested engine task volume does not own this task root")
        source = root / "decepticon-home"
        if not source.is_dir() or source.is_symlink():
            raise NestedEngineError("nested engine source home is missing or ambiguous")
        launcher = launcher.resolve(strict=True)
        if not launcher.is_file() or launcher.is_symlink() or not os.access(launcher, os.X_OK):
            raise NestedEngineError("nested engine launcher is missing or ambiguous")
        self.docker.run(
            [
                "docker",
                "run",
                "--rm",
                "--entrypoint",
                "sh",
                "--mount",
                f"type=bind,src={source},dst=/source,readonly",
                "--mount",
                f"type=bind,src={launcher},dst=/launcher,readonly",
                "--mount",
                f"type=volume,src={identity.task_volume},dst=/destination",
                f"{DIND_IMAGE}@{DIND_IMAGE_DIGEST}",
                "-c",
                'set -eu; test -z "$(find /destination -mindepth 1 -print -quit)"; '
                "mkdir /destination/decepticon-home; "
                "cp -a /source/. /destination/decepticon-home/; "
                "cp /launcher /destination/stage0-launcher; "
                "chmod 0555 /destination/stage0-launcher",
            ]
        )

    def launcher_command(
        self,
        identity: NestedEngineIdentity,
        arguments: list[str],
        environment: dict[str, str],
        *,
        interactive: bool,
    ) -> list[str]:
        command = ["docker", "exec"]
        if interactive:
            command.extend(["--interactive", "--tty"])
        for key, value in sorted(environment.items()):
            if not re.fullmatch(r"[A-Z][A-Z0-9_]*", key) or "\x00" in value:
                raise NestedEngineError("nested launcher environment is invalid")
            command.extend(["--env", f"{key}={value}"])
        command.extend([identity.container_id, str(identity.launcher_path), *arguments])
        return command

    def read_task_text(self, identity: NestedEngineIdentity, path: Path) -> str:
        if path.is_absolute() or not path.parts or ".." in path.parts:
            raise NestedEngineError("nested engine task read must stay within the task root")
        encoded = self.docker.run(
            [
                "docker",
                "run",
                "--rm",
                "--entrypoint",
                "base64",
                "--mount",
                f"type=volume,src={identity.task_volume},dst=/task,readonly",
                f"{DIND_IMAGE}@{DIND_IMAGE_DIGEST}",
                f"/task/{path.as_posix()}",
            ]
        )
        try:
            compact = "".join(encoded.split())
            return base64.b64decode(compact, validate=True).decode("utf-8")
        except (ValueError, UnicodeDecodeError) as exc:
            raise NestedEngineError("nested engine task file is not valid UTF-8 evidence") from exc

    def stop(self, identity: NestedEngineIdentity) -> None:
        errors: list[BaseException] = []
        try:
            self._remove_container(identity.container_id, identity.run_id)
        except BaseException as exc:
            errors.append(exc)
        try:
            self._remove_task_volume(identity.task_volume, identity.run_id)
        except BaseException as exc:
            errors.append(exc)
        if errors:
            details = "; ".join(str(error) for error in errors)
            raise NestedEngineError(f"nested engine cleanup failed: {details}") from errors[0]
