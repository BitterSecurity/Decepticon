"""Create an immutable file only after all bytes are staged locally."""

from __future__ import annotations

import ctypes
import errno
import os
import stat
from contextlib import ExitStack
from pathlib import PurePosixPath

from .protocol import ImmutablePublishResponse

_DIRECTORY_FLAGS = (
    os.O_RDONLY
    | getattr(os, "O_DIRECTORY", 0)
    | getattr(os, "O_NOFOLLOW", 0)
    | getattr(os, "O_CLOEXEC", 0)
)
_FILE_FLAGS = (
    os.O_RDONLY
    | getattr(os, "O_NOFOLLOW", 0)
    | getattr(os, "O_NONBLOCK", 0)
    | getattr(os, "O_CLOEXEC", 0)
)
_AT_EMPTY_PATH = 0x1000
_LINKAT = getattr(ctypes.CDLL(None, use_errno=True), "linkat", None)
if _LINKAT is not None:
    _LINKAT.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_int]
    _LINKAT.restype = ctypes.c_int


def _relative_parts(root: str, path: str) -> tuple[str, ...] | None:
    if not root.startswith("/") or not path.startswith("/"):
        return None
    if any(part in {"", ".", ".."} for part in path.split("/")[1:]):
        return None
    try:
        relative = PurePosixPath(path).relative_to(PurePosixPath(root))
    except ValueError:
        return None
    return (
        relative.parts
        if relative.parts and all(part not in {".", ".."} for part in relative.parts)
        else None
    )


def _read_existing(directory_fd: int, name: str, expected: bytes) -> str:
    try:
        fd = os.open(name, _FILE_FLAGS, dir_fd=directory_fd)
    except OSError as error:
        if error.errno == errno.ELOOP:
            return "invalid_path"
        return "conflict"
    try:
        if not stat.S_ISREG(os.fstat(fd).st_mode):
            return "invalid_path"
        observed = bytearray()
        while True:
            chunk = os.read(fd, 1024 * 1024)
            if not chunk:
                break
            observed.extend(chunk)
            if len(observed) > len(expected):
                return "conflict"
        return "already_identical" if observed == expected else "conflict"
    finally:
        os.close(fd)


def _link_unnamed(source_fd: int, directory_fd: int, name: str) -> None:
    if _LINKAT is None:
        raise OSError(errno.ENOSYS, "linkat unavailable")
    if _LINKAT(source_fd, b"", directory_fd, os.fsencode(name), _AT_EMPTY_PATH) != 0:
        error = ctypes.get_errno()
        raise OSError(error, os.strerror(error))


def put_immutable(root: str, path: str, content: bytes) -> ImmutablePublishResponse:
    """Stage in an unnamed inode, sync, and publish via a create-only link."""
    if os.name != "posix" or not hasattr(os, "O_TMPFILE") or _LINKAT is None:
        return ImmutablePublishResponse(path, "unsupported")
    parts = _relative_parts(root, path)
    if parts is None:
        return ImmutablePublishResponse(path, "invalid_path")
    try:
        with ExitStack() as stack:
            directory_fd = os.open(root, _DIRECTORY_FLAGS)
            stack.callback(os.close, directory_fd)
            for part in parts[:-1]:
                try:
                    os.mkdir(part, mode=0o700, dir_fd=directory_fd)
                except FileExistsError:
                    pass
                child_fd = os.open(part, _DIRECTORY_FLAGS, dir_fd=directory_fd)
                stack.callback(os.close, child_fd)
                directory_fd = child_fd

            name = parts[-1]
            temp_fd = os.open(
                ".",
                os.O_TMPFILE | os.O_RDWR | os.O_CLOEXEC,
                0o600,
                dir_fd=directory_fd,
            )
            stack.callback(os.close, temp_fd)
            view = memoryview(content)
            while view:
                written = os.write(temp_fd, view)
                if written == 0:
                    raise OSError(errno.EIO, "zero-byte staging write")
                view = view[written:]
            os.fsync(temp_fd)
            try:
                _link_unnamed(temp_fd, directory_fd, name)
            except FileExistsError:
                status = _read_existing(directory_fd, name, content)
            else:
                os.fsync(directory_fd)
                status = "created"
            return ImmutablePublishResponse(path, status)
    except (NotADirectoryError, ValueError):
        return ImmutablePublishResponse(path, "invalid_path")
    except OSError as error:
        if error.errno == errno.ELOOP:
            return ImmutablePublishResponse(path, "invalid_path")
        if error.errno in {
            errno.EOPNOTSUPP,
            errno.ENOTSUP,
            errno.ENOSYS,
            errno.EXDEV,
            errno.EPERM,
            errno.EISDIR,
        }:
            return ImmutablePublishResponse(path, "unsupported")
        return ImmutablePublishResponse(path, "io_error")
