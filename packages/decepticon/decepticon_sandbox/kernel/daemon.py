"""In-container sandbox — used by the HTTP daemon, never the agent host.

`DaemonSandbox` is what `decepticon_sandbox.server` instantiates inside
the sandbox container itself. It inherits every method of
:class:`~decepticon_sandbox.kernel.base.SandboxKernel` (tmux session
management, background-job + log-offset trackers, ``execute``,
``execute_tmux``, ``start_background``, ``poll_completion``,
``kill_session``, ``read_session_log_diff``, …) but swaps the
``docker exec <container>`` command prefix for an empty list — every
subprocess call runs *directly* in the daemon process's own address
space, which is already inside the sandbox container.

File IO uses pathlib instead of ``docker cp`` for the same reason —
the daemon can't ``docker cp`` from inside the container talking to
itself.

Trust model — read this before editing!
---------------------------------------
``download_files`` confines reads to the sandbox workspace. It resolves
the caller path, rejects anything whose real path is outside that
workspace, then opens the mapped path after the same workspace prefix
check and refuses a swapped symlink or a multiply-linked inode.
A workspace hardlink therefore cannot return bytes that still live under
another name outside the workspace.

``upload_files`` confines writes to the same workspace. It resolves the
caller path, rejects anything whose real path is outside that workspace,
then opens the parent directory and the target without following a
swapped symlink. It writes only after the opened inode is still inside
the workspace and is not multiply linked.

The remaining daemon operations trust the caller under these deploy
invariants.

  Silo plane (per-engagement GCE Spot VM)
      Each engagement runs on its own VM. The VM mounts the GCS bucket
      with ``gcsfuse --only-dir=engagements/<org>/<eng>`` — the daemon's
      filesystem view contains only that one engagement's tree. A path
      traversal request (``/etc/shadow``, ``/workspace/other-eng/…``)
      resolves to *nothing* because the mount namespace itself has no
      other engagements visible. **Isolation = mount, not code.**

  Pool plane (Cloud Run multi-engagement)
      The daemon is NOT deployed here. Pool plane runs Soundwave +
      Decepticon orchestrator inside the langgraph container with its
      own GCS volume mount; agents talk to that mount directly through
      ``EngagementFilesystemBackend`` path virtualization (application-
      level prefix injection per engagement). No sandbox sibling, no
      daemon, no ``DaemonSandbox`` — pool plane only does file IO, the
      heavy bash tool path is reserved for silo plane.

  Dev (single-machine docker compose)
      The sandbox container's entrypoint starts the daemon
      (``SANDBOX_DAEMON=1``) so the local stack uses the same HTTP
      transport as production. The historical no-daemon path
      (``DockerSandbox`` + ``docker exec`` from the agent host) has
      been retired; ``HTTPTransportSandbox`` is the only agent-side client now.

Class-level state inheritance
-----------------------------
``_jobs``, ``_log_offsets``, ``_log_offsets_lock``,
``TmuxSessionManager._initialized``, and ``TmuxSessionManager._init_lock``
are inherited from :class:`SandboxKernel` and :class:`TmuxSessionManager`
as-is. Inside the daemon process there's only ever one sandbox instance,
so the class vars are effectively instance-scoped — but keeping the
class-level contract means ``SandboxNotificationMiddleware`` (which
polls ``<Sandbox>._jobs`` directly) works unchanged when wired in front
of the daemon's backend.

Layering
--------
This module lives in ``sandbox_kernel/``, not ``backends/``, on purpose.
The sandbox container image ships only ``sandbox_kernel/`` +
``sandbox_server/`` — no agent-side transport (``DockerSandbox``,
``HTTPTransportSandbox``, ``factory``). That keeps the pre-refactor boundary
intact: agent holds transport, sandbox holds zero transport.
"""

from __future__ import annotations

import errno
import os
import stat
import threading
from pathlib import Path
from typing import ClassVar

from decepticon_sandbox.kernel.core import SandboxKernel
from decepticon_sandbox.kernel.jobs import BackgroundJobTracker
from decepticon_sandbox.kernel.protocol import (
    FileDownloadResponse,
    FileUploadResponse,
)


class DaemonSandbox(SandboxKernel):
    """SandboxKernel configured for direct, in-container execution.

    Args:
        container_name: Cosmetic identifier surfaced via ``.id`` and
            embedded in tmux session names / log files. Defaults to
            ``daemon`` because in the daemon's address space there is
            no docker-container concept to reach into.
        default_timeout: As :class:`SandboxKernel`.
        workspace_path: Root of the agent-visible filesystem — set
            from ``SANDBOX_ROOT_DIR`` env (default ``/workspace``). In
            silo plane the gcsfuse mount narrows the actual filesystem
            view to a single engagement subtree.
    """

    _jobs: ClassVar[BackgroundJobTracker] = BackgroundJobTracker()
    _log_offsets: ClassVar[dict[str, int]] = {}
    _log_offsets_lock: ClassVar[threading.RLock] = threading.RLock()

    def __init__(
        self,
        container_name: str = "daemon",
        default_timeout: int = 120,
        workspace_path: str = "/workspace",
    ) -> None:
        # exec_prefix=[] turns every `[*self._exec_prefix, "tmux", ...]`
        # into `["tmux", ...]` etc — subprocess runs commands in this
        # process's own environment, no `docker exec` hop.
        super().__init__(
            container_name=container_name,
            default_timeout=default_timeout,
            workspace_path=workspace_path,
            exec_prefix=[],
        )

    def upload_files(self, files: list[tuple[str, bytes]]) -> list[FileUploadResponse]:
        responses: list[FileUploadResponse] = []
        try:
            workspace_root = os.path.realpath(self._workspace_path)
            mapped_workspace = os.path.realpath(os.fspath(Path(self._workspace_path)))
        except (OSError, ValueError, AssertionError):
            return [FileUploadResponse(path=path, error="invalid_path") for path, _content in files]
        for path, content in files:
            if not path.startswith("/"):
                responses.append(FileUploadResponse(path=path, error="invalid_path"))
                continue
            try:
                fullpath = os.path.realpath(path)
            except (OSError, ValueError):
                responses.append(FileUploadResponse(path=path, error="invalid_path"))
                continue
            if fullpath != workspace_root:
                if not fullpath.startswith(workspace_root + os.sep):
                    responses.append(FileUploadResponse(path=path, error="invalid_path"))
                    continue
            try:
                target = Path(fullpath)
                mapped_path = os.path.realpath(os.fspath(target))
            except (OSError, ValueError, AssertionError):
                responses.append(FileUploadResponse(path=path, error="invalid_path"))
                continue
            if mapped_path == mapped_workspace:
                responses.append(FileUploadResponse(path=path, error="is_directory"))
                continue
            if not mapped_path.startswith(mapped_workspace + os.sep):
                responses.append(FileUploadResponse(path=path, error="invalid_path"))
                continue
            try:
                try:
                    existing = os.lstat(mapped_path)
                except FileNotFoundError:
                    existing = None
                if (
                    existing is not None
                    and stat.S_ISREG(existing.st_mode)
                    and existing.st_nlink != 1
                ):
                    responses.append(FileUploadResponse(path=path, error="invalid_path"))
                    continue
                target.parent.mkdir(parents=True, exist_ok=True)
                parent_real = os.path.realpath(os.fspath(target.parent))
                if parent_real != mapped_workspace and not parent_real.startswith(
                    mapped_workspace + os.sep
                ):
                    responses.append(FileUploadResponse(path=path, error="invalid_path"))
                    continue
                write_error = self._write_upload_bytes(mapped_path, mapped_workspace, content)
                responses.append(FileUploadResponse(path=path, error=write_error))
            except PermissionError:
                responses.append(FileUploadResponse(path=path, error="permission_denied"))
            except IsADirectoryError:
                responses.append(FileUploadResponse(path=path, error="is_directory"))
            except OSError:
                responses.append(FileUploadResponse(path=path, error="file_not_found"))
        return responses

    def _write_upload_bytes(
        self, mapped_path: str, mapped_workspace: str, content: bytes
    ) -> str | None:
        parent_fd: int | None = None
        fd: int | None = None
        try:
            parent = os.path.dirname(mapped_path)
            name = os.path.basename(mapped_path)
            parent_fd = os.open(parent, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW)
            opened_parent = os.readlink(f"/proc/self/fd/{parent_fd}")
            if opened_parent.endswith(" (deleted)"):
                return "invalid_path"
            parent_real = os.path.realpath(opened_parent)
            if parent_real != mapped_workspace and not parent_real.startswith(
                mapped_workspace + os.sep
            ):
                return "invalid_path"
            try:
                fd = os.open(
                    name,
                    os.O_WRONLY | os.O_CLOEXEC | os.O_NOFOLLOW,
                    dir_fd=parent_fd,
                )
            except FileNotFoundError:
                try:
                    fd = os.open(
                        name,
                        os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_CLOEXEC | os.O_NOFOLLOW,
                        0o644,
                        dir_fd=parent_fd,
                    )
                except FileExistsError:
                    fd = os.open(
                        name,
                        os.O_WRONLY | os.O_CLOEXEC | os.O_NOFOLLOW,
                        dir_fd=parent_fd,
                    )
            info = os.fstat(fd)
            if stat.S_ISDIR(info.st_mode):
                return "is_directory"
            if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
                return "invalid_path"
            opened = os.readlink(f"/proc/self/fd/{fd}")
            if opened.endswith(" (deleted)"):
                return "invalid_path"
            opened_real = os.path.realpath(opened)
            if opened_real != mapped_workspace and not opened_real.startswith(
                mapped_workspace + os.sep
            ):
                return "invalid_path"
            os.ftruncate(fd, 0)
            view = memoryview(content)
            while view:
                written = os.write(fd, view)
                view = view[written:]
            return None
        except PermissionError:
            return "permission_denied"
        except IsADirectoryError:
            return "is_directory"
        except OSError as error:
            if error.errno in {errno.ELOOP, errno.EPERM, errno.EXDEV, errno.ENOTDIR, errno.EEXIST}:
                return "invalid_path"
            return "file_not_found"
        finally:
            if fd is not None:
                os.close(fd)
            if parent_fd is not None:
                os.close(parent_fd)

    def download_files(
        self, paths: list[str], *, max_bytes: int | None = None
    ) -> list[FileDownloadResponse]:
        if max_bytes is not None and max_bytes <= 0:
            raise ValueError("max_bytes must be positive")
        responses: list[FileDownloadResponse] = []
        try:
            workspace_root = os.path.realpath(self._workspace_path)
            mapped_workspace = os.path.realpath(os.fspath(Path(self._workspace_path)))
        except (OSError, ValueError, AssertionError):
            return [
                FileDownloadResponse(path=path, content=None, error="invalid_path")
                for path in paths
            ]
        for path in paths:
            if not path.startswith("/"):
                responses.append(
                    FileDownloadResponse(path=path, content=None, error="invalid_path")
                )
                continue
            try:
                fullpath = os.path.realpath(path)
            except (OSError, ValueError):
                responses.append(
                    FileDownloadResponse(path=path, content=None, error="invalid_path")
                )
                continue
            if fullpath != workspace_root:
                if not fullpath.startswith(workspace_root + os.sep):
                    responses.append(
                        FileDownloadResponse(path=path, content=None, error="invalid_path")
                    )
                    continue
            try:
                mapped_path = os.path.realpath(os.fspath(Path(fullpath)))
            except (OSError, ValueError, AssertionError):
                responses.append(
                    FileDownloadResponse(path=path, content=None, error="invalid_path")
                )
                continue
            if mapped_path == mapped_workspace:
                open_path = mapped_workspace
            else:
                if not mapped_path.startswith(mapped_workspace + os.sep):
                    responses.append(
                        FileDownloadResponse(path=path, content=None, error="invalid_path")
                    )
                    continue
                open_path = mapped_path
            fd: int | None = None
            try:
                fd = os.open(open_path, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK)
                info = os.fstat(fd)
                if stat.S_ISDIR(info.st_mode):
                    responses.append(
                        FileDownloadResponse(path=path, content=None, error="is_directory")
                    )
                    continue
                if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
                    responses.append(
                        FileDownloadResponse(path=path, content=None, error="invalid_path")
                    )
                    continue
                opened = os.readlink(f"/proc/self/fd/{fd}")
                if opened.endswith(" (deleted)"):
                    responses.append(
                        FileDownloadResponse(path=path, content=None, error="invalid_path")
                    )
                    continue
                opened_real = os.path.realpath(opened)
                if opened_real != mapped_workspace and not opened_real.startswith(
                    mapped_workspace + os.sep
                ):
                    responses.append(
                        FileDownloadResponse(path=path, content=None, error="invalid_path")
                    )
                    continue
                content = self._read_download_bytes(fd, max_bytes)
                if max_bytes is not None and len(content) > max_bytes:
                    responses.append(
                        FileDownloadResponse(path=path, content=None, error="file_too_large")
                    )
                    continue
                responses.append(FileDownloadResponse(path=path, content=content, error=None))
            except FileNotFoundError:
                responses.append(
                    FileDownloadResponse(path=path, content=None, error="file_not_found")
                )
            except PermissionError:
                responses.append(
                    FileDownloadResponse(path=path, content=None, error="permission_denied")
                )
            except OSError as error:
                if error.errno in {errno.ELOOP, errno.EPERM, errno.EXDEV, errno.ENOTDIR}:
                    responses.append(
                        FileDownloadResponse(path=path, content=None, error="invalid_path")
                    )
                else:
                    responses.append(
                        FileDownloadResponse(path=path, content=None, error="file_not_found")
                    )
            finally:
                if fd is not None:
                    os.close(fd)
        return responses

    def _read_download_bytes(self, fd: int, max_bytes: int | None) -> bytes:
        chunks: list[bytes] = []
        remaining = None if max_bytes is None else max_bytes + 1
        while remaining is None or remaining > 0:
            size = 64 * 1024 if remaining is None else min(64 * 1024, remaining)
            chunk = os.read(fd, size)
            if not chunk:
                break
            chunks.append(chunk)
            if remaining is not None:
                remaining -= len(chunk)
        return b"".join(chunks)
