from __future__ import annotations

import base64
import hashlib
import ipaddress
import json
import os
import re
import subprocess
import time
from pathlib import Path
from typing import Annotated, Literal, Protocol

from pydantic import BaseModel, ConfigDict, Field, TypeAdapter, field_validator, model_validator

DIND_IMAGE = "docker.io/library/docker:29.1-dind"
DIND_IMAGE_DIGEST = "sha256:3a33fc81fa4d38360f490f5b900e9846f725db45bb1d9b1fe02d849bd42a5cf2"
TASK_READONLY_DIRECTORIES = (
    "clients",
    "config",
    "containers",
    "crates",
    "examples",
    "migrations",
    "packages",
    "sandbox",
    "scripts",
)
TASK_READONLY_FILES = (
    ".dockerignore",
    ".env.example",
    "README.md",
    "docker-compose.yml",
    "langgraph.json",
    "package-lock.json",
    "package.json",
    "pyproject.toml",
    "uv.lock",
)


class NestedEngineError(RuntimeError):
    pass


class ProjectionFile(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)
    path: str
    source_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    readback_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @model_validator(mode="after")
    def exact_copy(self) -> ProjectionFile:
        if self.source_sha256 != self.readback_sha256:
            raise ValueError("projected input readback differs from source")
        return self


class ProjectionBinding(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)
    langgraph_container_id: str = Field(pattern=r"^[0-9a-f]{64}$")
    sandbox_id: str = Field(min_length=1, max_length=128)
    binding_digest: str = Field(pattern=r"^[a-z2-7]{52}$")
    runtime_generation: str = Field(min_length=1)
    effective_policy_hash: str = Field(pattern=r"^[0-9a-f]{64}$")
    approval_hash: str = Field(pattern=r"^[0-9a-f]{64}$")


class WorkspaceProjectionReceipt(ProjectionBinding):
    status: Literal["projected"]
    files: list[ProjectionFile]

    @model_validator(mode="after")
    def exact_paths(self) -> WorkspaceProjectionReceipt:
        if {item.path for item in self.files} != {
            "/workspace/plan/mission.md",
            "/workspace/plan/opplan.json",
        } or len(self.files) != 2:
            raise ValueError("projection must contain exactly the two Stage-0 inputs")
        return self


class WorkspaceReadback(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)
    sandbox_id: str = Field(min_length=1, max_length=128)
    binding_digest: str = Field(pattern=r"^[a-z2-7]{52}$")
    runtime_generation: str = Field(min_length=1)
    effective_policy_hash: str = Field(pattern=r"^[0-9a-f]{64}$")
    approval_hash: str = Field(pattern=r"^[0-9a-f]{64}$")
    path: Literal["/workspace/stage0-artifact.txt", "/workspace/recon/SUMMARY.md"]
    content_base64: str = Field(min_length=1, max_length=8192)
    sha256: str = Field(pattern=r"^[0-9a-f]{64}$")


class FailedAfterAdmission(ProjectionBinding):
    status: Literal["failed_after_admission"]
    reason_code: Literal["admitted_transfer_failed"]


ProjectionOutcome = Annotated[
    WorkspaceProjectionReceipt | FailedAfterAdmission, Field(discriminator="status")
]
_PROJECTION_OUTCOME = TypeAdapter(ProjectionOutcome)


_PROJECTION_SCRIPT = """
import base64, hashlib, json, sys
from decepticon.backends.openshell_local import resolve_local_binding
from decepticon.middleware.policy_compiler import sandbox_binding_digest
payload = json.loads(base64.b64decode(sys.argv[1]))
paths = ['/workspace/plan/mission.md', '/workspace/plan/opplan.json']
if sorted(payload) != sorted(paths):
    raise ValueError('unexpected Stage-0 projection paths')
files = [(path, base64.b64decode(payload[path], validate=True)) for path in paths]
backend = resolve_local_binding({'configurable': {'workspace_path': '/workspace'}})
admission = backend.current_admission()
identity = {
    'langgraph_container_id': sys.argv[2], 'sandbox_id': admission.sandbox_id,
    'binding_digest': sandbox_binding_digest('/workspace', admission.effective_policy_hash, approval_hash=admission.approval_hash),
    'runtime_generation': admission.runtime_generation,
    'effective_policy_hash': admission.effective_policy_hash,
    'approval_hash': admission.approval_hash,
}
try:
    backend.check_admission()
    uploaded = backend.upload_files(files)
    if len(uploaded) != len(files) or any(item.path != path or item.error for item, (path, _) in zip(uploaded, files)):
        raise RuntimeError('upload incomplete')
    downloaded = backend.download_files(paths)
    if len(downloaded) != len(files) or any(item.path != path or item.error or item.content is None for item, (path, _) in zip(downloaded, files)):
        raise RuntimeError('readback incomplete')
    records = []
    for (path, source), item in zip(files, downloaded):
        source_hash = hashlib.sha256(source).hexdigest()
        readback_hash = hashlib.sha256(item.content).hexdigest()
        if source_hash != readback_hash:
            raise RuntimeError('readback mismatch')
        records.append({'path': path, 'source_sha256': source_hash, 'readback_sha256': readback_hash})
except Exception:
    print(json.dumps({**identity, 'status': 'failed_after_admission', 'reason_code': 'admitted_transfer_failed'}, sort_keys=True))
else:
    print(json.dumps({**identity, 'status': 'projected', 'files': records}, sort_keys=True))
"""

_WORKSPACE_READ_SCRIPT = """
import base64, hashlib, json, sys
from decepticon.backends.openshell_local import resolve_local_binding
from decepticon.middleware.policy_compiler import sandbox_binding_digest
expected = json.loads(base64.b64decode(sys.argv[1]))
path = sys.argv[2]
if path not in {'/workspace/stage0-artifact.txt', '/workspace/recon/SUMMARY.md'}:
    raise ValueError('unexpected Stage-0 readback path')
backend = resolve_local_binding({'configurable': {'workspace_path': '/workspace'}})
admission = backend.current_admission()
actual = {
    'sandbox_id': admission.sandbox_id,
    'binding_digest': sandbox_binding_digest('/workspace', admission.effective_policy_hash, approval_hash=admission.approval_hash),
    'runtime_generation': admission.runtime_generation,
    'effective_policy_hash': admission.effective_policy_hash,
    'approval_hash': admission.approval_hash,
}
if actual != expected:
    raise RuntimeError('admitted workspace binding changed')
backend.check_admission()
downloaded = backend.download_files([path])
if len(downloaded) != 1 or downloaded[0].path != path or downloaded[0].error or downloaded[0].content is None:
    raise RuntimeError('readback incomplete')
content = downloaded[0].content
print(json.dumps({**actual, 'path': path, 'content_base64': base64.b64encode(content).decode('ascii'), 'sha256': hashlib.sha256(content).hexdigest()}, sort_keys=True))
"""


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
        stdin: bool = False,
    ) -> list[str]: ...

    def read_task_text(self, identity: NestedEngineIdentity, path: Path) -> str: ...

    def read_workspace_text(
        self,
        identity: NestedEngineIdentity,
        projection: WorkspaceProjectionReceipt,
        path: str,
    ) -> str: ...

    def project_workspace_inputs(
        self, identity: NestedEngineIdentity, langgraph_id: str, files: dict[str, bytes]
    ) -> ProjectionOutcome: ...

    def host_pid(self, identity: NestedEngineIdentity) -> int: ...

    def allocated_bytes(self, identity: NestedEngineIdentity) -> int: ...

    def image_digests(
        self, identity: NestedEngineIdentity, references: list[str]
    ) -> dict[str, str]: ...

    def stop(self, identity: NestedEngineIdentity) -> None: ...


class NestedDockerEngine:
    def __init__(self, *, docker: DockerCommand | None = None) -> None:
        self.docker = docker or LocalDockerCommand()

    def project_workspace_inputs(
        self, identity: NestedEngineIdentity, langgraph_id: str, files: dict[str, bytes]
    ) -> ProjectionOutcome:
        if not re.fullmatch(r"[0-9a-f]{64}", langgraph_id) or set(files) != {
            "/workspace/plan/mission.md",
            "/workspace/plan/opplan.json",
        }:
            raise NestedEngineError("projection identity or file paths are invalid")
        payload = base64.b64encode(
            json.dumps(
                {path: base64.b64encode(data).decode("ascii") for path, data in files.items()},
                sort_keys=True,
            ).encode()
        ).decode("ascii")
        raw = self.docker.run(
            [
                "docker",
                "--host",
                identity.endpoint,
                "exec",
                langgraph_id,
                "/app/.venv/bin/python",
                "-c",
                _PROJECTION_SCRIPT,
                payload,
                langgraph_id,
            ]
        )
        try:
            receipt = _PROJECTION_OUTCOME.validate_json(raw)
        except ValueError as exc:
            raise NestedEngineError("admitted projection returned an invalid receipt") from exc
        if receipt.langgraph_container_id != langgraph_id:
            raise NestedEngineError("admitted projection receipt has the wrong container")
        if isinstance(receipt, WorkspaceProjectionReceipt) and any(
            item.source_sha256 != hashlib.sha256(files[item.path]).hexdigest()
            for item in receipt.files
        ):
            raise NestedEngineError("admitted projection receipt does not match source inputs")
        return receipt

    def read_workspace_text(
        self,
        identity: NestedEngineIdentity,
        projection: WorkspaceProjectionReceipt,
        path: str,
    ) -> str:
        if path not in {"/workspace/stage0-artifact.txt", "/workspace/recon/SUMMARY.md"}:
            raise NestedEngineError("workspace readback path is outside the Stage-0 contract")
        expected = {
            "sandbox_id": projection.sandbox_id,
            "binding_digest": projection.binding_digest,
            "runtime_generation": projection.runtime_generation,
            "effective_policy_hash": projection.effective_policy_hash,
            "approval_hash": projection.approval_hash,
        }
        encoded = base64.b64encode(json.dumps(expected, sort_keys=True).encode()).decode("ascii")
        raw = self.docker.run(
            [
                "docker",
                "--host",
                identity.endpoint,
                "exec",
                projection.langgraph_container_id,
                "/app/.venv/bin/python",
                "-c",
                _WORKSPACE_READ_SCRIPT,
                encoded,
                path,
            ]
        )
        try:
            readback = WorkspaceReadback.model_validate_json(raw)
            content = base64.b64decode(readback.content_base64, validate=True)
        except (ValueError, TypeError) as exc:
            raise NestedEngineError("admitted workspace returned an invalid readback") from exc
        if readback.path != path or any(
            getattr(readback, field) != value for field, value in expected.items()
        ):
            raise NestedEngineError("admitted workspace readback changed binding")
        if hashlib.sha256(content).hexdigest() != readback.sha256:
            raise NestedEngineError("admitted workspace readback hash differs from content")
        try:
            return content.decode("utf-8")
        except UnicodeDecodeError as exc:
            raise NestedEngineError("admitted workspace readback is not UTF-8") from exc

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
        readonly_directories = " ".join(TASK_READONLY_DIRECTORIES)
        readonly_files = " ".join(
            f"/destination/decepticon-home/{name}" for name in TASK_READONLY_FILES
        )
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
                f"for name in {readonly_directories}; do "
                "find /destination/decepticon-home/$name -type d -exec chmod 0555 {} +; "
                "find /destination/decepticon-home/$name -type f -exec chmod 0444 {} +; "
                "done; "
                f"chmod 0444 {readonly_files}; "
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
        stdin: bool = False,
    ) -> list[str]:
        if interactive and stdin:
            raise NestedEngineError("nested launcher cannot combine PTY and stdio modes")
        command = ["docker", "exec"]
        if interactive:
            command.extend(["--interactive", "--tty"])
        elif stdin:
            command.append("--interactive")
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

    def host_pid(self, identity: NestedEngineIdentity) -> int:
        output = self.docker.run(
            [
                "docker",
                "inspect",
                "--format",
                '{{.Id}} {{.State.Running}} {{.State.Pid}} {{index .Config.Labels "decepticon.stage0.engine"}}',
                identity.container_id,
            ]
        ).split()
        if len(output) != 4 or output[0] != identity.container_id or output[1] != "true":
            raise NestedEngineError("nested engine process identity is unavailable")
        if output[3] != identity.run_id:
            raise NestedEngineError("nested engine process label changed")
        try:
            pid = int(output[2])
        except ValueError as exc:
            raise NestedEngineError("nested engine process PID is malformed") from exc
        if pid <= 0:
            raise NestedEngineError("nested engine process PID is not live")
        return pid

    def allocated_bytes(self, identity: NestedEngineIdentity) -> int:
        roots = (
            (identity.data_root, "/measure/engine-data"),
            (identity.openshell_root, "/measure/openshell"),
        )
        command = ["docker", "run", "--rm", "--entrypoint", "sh"]
        for source, target in roots:
            command.extend(["--mount", f"type=bind,src={source},dst={target},readonly"])
        command.extend(
            [
                "--mount",
                f"type=volume,src={identity.task_volume},dst=/measure/task,readonly",
                f"{DIND_IMAGE}@{DIND_IMAGE_DIGEST}",
                "-c",
                "find /measure/engine-data /measure/openshell /measure/task "
                "-xdev -type f -exec stat -c '%d %i %b' {} +",
            ]
        )
        output = self.docker.run(command)
        seen: set[tuple[int, int]] = set()
        blocks = 0
        for line in output.splitlines():
            fields = line.split()
            if len(fields) != 3:
                raise NestedEngineError("allocated-byte inventory is malformed")
            try:
                device, inode, file_blocks = (int(value) for value in fields)
            except ValueError as exc:
                raise NestedEngineError("allocated-byte inventory is not numeric") from exc
            if min(device, inode, file_blocks) < 0:
                raise NestedEngineError("allocated-byte inventory contains a negative value")
            identity_key = (device, inode)
            if identity_key in seen:
                continue
            seen.add(identity_key)
            blocks += file_blocks
        return blocks * 512

    def image_digests(
        self, identity: NestedEngineIdentity, references: list[str]
    ) -> dict[str, str]:
        if not references or len(references) != len(set(references)):
            raise NestedEngineError("image identity request must be nonempty and unique")
        resolved: dict[str, str] = {}
        for reference in references:
            digest = self.docker.run(
                [
                    "docker",
                    "--host",
                    identity.endpoint,
                    "image",
                    "inspect",
                    "--format",
                    "{{.Id}}",
                    reference,
                ]
            )
            if not re.fullmatch(r"sha256:[0-9a-f]{64}", digest):
                raise NestedEngineError(f"nested image identity is malformed: {reference}")
            resolved[reference] = digest
        return resolved

    def _clear_bind_roots(self, identity: NestedEngineIdentity) -> None:
        if not identity.endpoint.startswith("unix://"):
            raise NestedEngineError("nested engine endpoint is not a Unix socket")
        task_root = identity.data_root.parent.resolve(strict=False)
        socket_root = Path(identity.endpoint.removeprefix("unix://")).parent
        roots = (identity.data_root, identity.openshell_root, socket_root)
        present = [root.exists() or root.is_symlink() for root in roots]
        if not any(present):
            return
        if not all(present):
            raise NestedEngineError("nested engine bind-root inventory is partial")
        for root in roots:
            if (
                root.is_symlink()
                or not root.is_dir()
                or root.parent.resolve(strict=True) != task_root
            ):
                raise NestedEngineError("nested engine bind root changed before cleanup")
        command = ["docker", "run", "--rm", "--entrypoint", "sh"]
        for root, target in zip(
            roots,
            ("/cleanup/engine-data", "/cleanup/openshell", "/cleanup/socket"),
            strict=True,
        ):
            command.extend(["--mount", f"type=bind,src={root},dst={target}"])
        command.extend(
            [
                f"{DIND_IMAGE}@{DIND_IMAGE_DIGEST}",
                "-c",
                "set -eu; for root in /cleanup/engine-data /cleanup/openshell "
                '/cleanup/socket; do rm -rf -- "$root"/* "$root"/.[!.]* '
                '"$root"/..?*; done',
            ]
        )
        self.docker.run(command)
        for root in roots:
            try:
                root.rmdir()
            except OSError as exc:
                raise NestedEngineError(
                    f"nested engine bind root was not emptied: {root.name}"
                ) from exc

    def stop(self, identity: NestedEngineIdentity) -> None:
        errors: list[BaseException] = []
        try:
            self._remove_container(identity.container_id, identity.run_id)
        except BaseException as exc:
            errors.append(exc)
        try:
            self._clear_bind_roots(identity)
        except BaseException as exc:
            errors.append(exc)
        try:
            self._remove_task_volume(identity.task_volume, identity.run_id)
        except BaseException as exc:
            errors.append(exc)
        if errors:
            details = "; ".join(str(error) for error in errors)
            raise NestedEngineError(f"nested engine cleanup failed: {details}") from errors[0]
