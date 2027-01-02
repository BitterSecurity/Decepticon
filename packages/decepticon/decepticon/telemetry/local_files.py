"""Local telemetry files anchored to one settings directory.

On POSIX, every child operation is relative to a held directory descriptor.
The configured home path is the authority at the instant that descriptor is
opened; its ancestors are not protected from a concurrent local replacement.
Windows keeps the previous path-based operations and static link checks.
"""

from __future__ import annotations

import errno
import os
import stat
from pathlib import Path


class LocalFiles:
    """One opened telemetry directory and its child file operations."""

    def __init__(self, directory: Path, fd: int | None) -> None:
        self.directory = directory
        self.fd = fd
        self.closed = False

    @classmethod
    def open(cls, home: Path, *, create: bool) -> LocalFiles | None:
        directory = home / "telemetry"
        if os.name != "posix":
            if create:
                directory.mkdir(mode=0o700, parents=True, exist_ok=True)
            try:
                metadata = directory.lstat()
            except FileNotFoundError:
                return None
            if not stat.S_ISDIR(metadata.st_mode):
                raise OSError("telemetry settings must be a regular directory")
            return cls(directory, None)

        if create:
            home.mkdir(mode=0o700, parents=True, exist_ok=True)
        flags = os.O_RDONLY | os.O_DIRECTORY | getattr(os, "O_CLOEXEC", 0)
        try:
            # A configured symlink for DECEPTICON_HOME is retained for existing
            # users. Once opened, this home fd owns the child lookup.
            home_fd = os.open(home, flags)
        except FileNotFoundError:
            return None
        try:
            child_flags = flags | os.O_NOFOLLOW | os.O_NONBLOCK
            try:
                fd = os.open("telemetry", child_flags, dir_fd=home_fd)
            except FileNotFoundError:
                if not create:
                    return None
                try:
                    os.mkdir("telemetry", 0o700, dir_fd=home_fd)
                except FileExistsError:
                    pass
                fd = os.open("telemetry", child_flags, dir_fd=home_fd)
            return cls(directory, fd)
        finally:
            os.close(home_fd)

    def __enter__(self) -> LocalFiles:
        return self

    def __exit__(self, *_exc: object) -> None:
        self.close()

    def close(self) -> None:
        if self.closed:
            return
        self.closed = True
        if self.fd is not None:
            os.close(self.fd)
            self.fd = None

    def _require_open(self) -> None:
        if self.closed:
            raise OSError(errno.EBADF, "telemetry settings directory is closed")

    def stat(self, name: str) -> os.stat_result:
        self._require_open()
        if self.fd is not None:
            return os.stat(name, dir_fd=self.fd, follow_symlinks=False)
        return (self.directory / name).lstat()

    def open_file(self, name: str, flags: int, mode: int = 0o600) -> int:
        self._require_open()
        if self.fd is not None:
            return os.open(name, flags, mode, dir_fd=self.fd)
        return os.open(self.directory / name, flags, mode)

    def unlink(self, name: str) -> None:
        self._require_open()
        if self.fd is not None:
            os.unlink(name, dir_fd=self.fd)
        else:
            (self.directory / name).unlink()

    def marker_exists(self) -> bool:
        try:
            self.stat("opt_out")
        except FileNotFoundError:
            return False
        except OSError:
            return True
        return True
