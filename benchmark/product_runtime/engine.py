from __future__ import annotations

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
    docker_version: str
    image: str
    image_digest: str = Field(pattern=r"^sha256:[0-9a-f]{64}$")

    @field_validator("data_root", "openshell_root")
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

    def _inspect(self, container_id: str) -> tuple[str, bool, str, str]:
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
        if len(fields) != 4 or not re.fullmatch(r"[0-9a-f]{64}", fields[0]):
            raise NestedEngineError("nested engine inspect identity is malformed")
        try:
            ipaddress.IPv4Address(fields[3])
        except ipaddress.AddressValueError as exc:
            raise NestedEngineError("nested engine gateway is malformed") from exc
        return fields[0], fields[1] == "true", fields[2], fields[3]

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
        command = [
            "docker",
            "run",
            "--detach",
            "--rm",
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
            f"type=bind,src={root},dst={root}",
            f"{DIND_IMAGE}@{DIND_IMAGE_DIGEST}",
            "--host=unix:///run/stage0/docker.sock",
            "--host=unix:///var/run/docker.sock",
            "--data-root=/var/lib/docker",
            "--exec-root=/run/docker-exec",
            "--pidfile=/run/docker.pid",
            "--storage-driver=overlay2",
            "--tls=false",
        ]
        container_id = self.docker.run(command)
        if not re.fullmatch(r"[0-9a-f]{64}", container_id):
            raise NestedEngineError("nested engine start returned an invalid container id")
        inspected_id, running, label, host_gateway = self._inspect(container_id)
        if inspected_id != container_id or not running or label != run_id:
            raise NestedEngineError("nested engine immutable identity did not match startup")

        deadline = time.monotonic() + 30
        last_error: Exception | None = None
        while time.monotonic() < deadline:
            try:
                self.docker.run(
                    ["docker", "exec", container_id, "chmod", "0666", "/run/stage0/docker.sock"]
                )
                version = self.docker.run(
                    ["docker", "--host", endpoint, "info", "--format", "{{.ServerVersion}}"]
                )
                if version:
                    break
            except NestedEngineError as exc:
                last_error = exc
            time.sleep(0.2)
        else:
            self.docker.run(["docker", "rm", "--force", container_id])
            raise NestedEngineError(f"nested engine did not become ready: {last_error}")

        return NestedEngineIdentity(
            run_id=run_id,
            container_id=container_id,
            container_name=name,
            endpoint=endpoint,
            host_gateway=host_gateway,
            data_root=data_root,
            openshell_root=openshell_root,
            docker_version=version,
            image=DIND_IMAGE,
            image_digest=DIND_IMAGE_DIGEST,
        )

    def stop(self, identity: NestedEngineIdentity) -> None:
        container_id, running, label, host_gateway = self._inspect(identity.container_id)
        if container_id != identity.container_id or not running or label != identity.run_id:
            raise NestedEngineError("nested engine identity changed before exact cleanup")
        if host_gateway != identity.host_gateway:
            raise NestedEngineError("nested engine gateway changed before exact cleanup")
        removed = self.docker.run(["docker", "rm", "--force", identity.container_id])
        if removed != identity.container_id:
            raise NestedEngineError("nested engine cleanup did not confirm the exact container")
