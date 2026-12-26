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
workspace, then opens the mapped file from the workspace directory
without following a swapped symlink and refuses a multiply-linked inode.
A workspace hardlink therefore cannot return bytes that still live under
another name outside the workspace.

``upload_files`` still follows the deploy-time trust model below and
does not apply the download workspace prefix check. It does refuse to
write through an existing multiply-linked file, because that write would
change an inode that can still be named from outside the workspace.

The remaining daemon operations trust the caller under these deploy
invariants. If you ever break one of these, you must add path-prefix
validation to ``upload_files`` before shipping.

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
        # Path validation is intentionally absent — see module docstring
        # for the deploy-time trust model. Don't add prefix checks here
        # without also auditing the gcsfuse mount-isolation invariant.
        responses: list[FileUploadResponse] = []
        for path, content in files:
            if not path.startswith("/"):
                responses.append(FileUploadResponse(path=path, error="invalid_path"))
                continue
            target = Path(path)
            try:
                try:
                    existing = os.lstat(os.fspath(target))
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
                target.write_bytes(content)
                responses.append(FileUploadResponse(path=path, error=None))
            except PermissionError:
                responses.append(FileUploadResponse(path=path, error="permission_denied"))
            except IsADirectoryError:
                responses.append(FileUploadResponse(path=path, error="is_directory"))
            except OSError:
                responses.append(FileUploadResponse(path=path, error="file_not_found"))
        return responses

    def download_files(
        self, paths: list[str], *, max_bytes: int | None = None
    ) -> list[FileDownloadResponse]:
        if max_bytes is not None and max_bytes <= 0:
            raise ValueError("max_bytes must be positive")
        responses: list[FileDownloadResponse] = []
        try:
            workspace_root = os.path.realpath(self._workspace_path)
            mapped_root = os.path.realpath(os.fspath(Path(self._workspace_path)))
        except (OSError, ValueError, AssertionError):
            workspace_root = None
            mapped_root = None
        for path in paths:
            if workspace_root is None or mapped_root is None or not path.startswith("/"):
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
            if fullpath != workspace_root and not fullpath.startswith(workspace_root + os.sep):
                responses.append(
                    FileDownloadResponse(path=path, content=None, error="invalid_path")
                )
                continue
            try:
                mapped_path = os.fspath(Path(fullpath))
            except (OSError, ValueError, AssertionError):
                responses.append(
                    FileDownloadResponse(path=path, content=None, error="invalid_path")
                )
                continue
            responses.append(
                self._read_confined_download(path, mapped_root, mapped_path, max_bytes)
            )
        return responses

    def _read_confined_download(
        self,
        path: str,
        mapped_root: str,
        mapped_path: str,
        max_bytes: int | None,
    ) -> FileDownloadResponse:
        fd: int | None = None
        try:
            fd = self._open_confined_download(mapped_root, mapped_path)
            info = os.fstat(fd)
            if stat.S_ISDIR(info.st_mode):
                return FileDownloadResponse(path=path, content=None, error="is_directory")
            if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
                return FileDownloadResponse(path=path, content=None, error="invalid_path")
            opened = os.readlink(f"/proc/self/fd/{fd}")
            if opened.endswith(" (deleted)"):
                return FileDownloadResponse(path=path, content=None, error="invalid_path")
            opened_real = os.path.realpath(opened)
            if opened_real != mapped_root and not opened_real.startswith(mapped_root + os.sep):
                return FileDownloadResponse(path=path, content=None, error="invalid_path")
            content = self._read_download_bytes(fd, max_bytes)
            if max_bytes is not None and len(content) > max_bytes:
                return FileDownloadResponse(path=path, content=None, error="file_too_large")
            return FileDownloadResponse(path=path, content=content, error=None)
        except FileNotFoundError:
            return FileDownloadResponse(path=path, content=None, error="file_not_found")
        except PermissionError:
            return FileDownloadResponse(path=path, content=None, error="permission_denied")
        except OSError as error:
            if error.errno in {errno.ELOOP, errno.EPERM, errno.EXDEV, errno.ENOTDIR}:
                return FileDownloadResponse(path=path, content=None, error="invalid_path")
            return FileDownloadResponse(path=path, content=None, error="file_not_found")
        finally:
            if fd is not None:
                os.close(fd)

    def _open_confined_download(self, mapped_root: str, mapped_path: str) -> int:
        relative = os.path.relpath(mapped_path, mapped_root)
        if relative == os.pardir or relative.startswith(os.pardir + os.sep):
            raise OSError(errno.EPERM, "download path is outside the workspace")
        parts = [] if relative == os.curdir else relative.split(os.sep)
        if any(part in {"", os.curdir, os.pardir} for part in parts):
            raise OSError(errno.EPERM, "download path is outside the workspace")
        fd = os.open(mapped_root, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC)
        try:
            for index, part in enumerate(parts):
                flags = os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK
                if index < len(parts) - 1:
                    flags |= os.O_DIRECTORY
                next_fd = os.open(part, flags, dir_fd=fd)
                os.close(fd)
                fd = next_fd
            owned = fd
            fd = None
            return owned
        finally:
            if fd is not None:
                os.close(fd)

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
