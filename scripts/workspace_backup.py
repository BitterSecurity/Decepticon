"""Preserve the files of a stopped workspace offline.

  python3 scripts/workspace_backup.py backup WORKSPACE NEW_BACKUP
  python3 scripts/workspace_backup.py validate WORKSPACE BACKUP
  python3 scripts/workspace_backup.py restore BACKUP NEW_WORKSPACE

Keep the input and its path stable until the command exits. A backup contains
workspace/ and a SHA-256 manifest. The copy preserves regular file contents,
directories, permission bits and modification times. Ownership, ACLs, extended
attributes and database snapshots are outside the format. Symbolic links,
hard-linked files, special files and set-ID entries are refused.

Use Python 3.11+ on Linux or macOS, with a destination filesystem that supports
exclusive directory rename. Use an existing, trusted destination parent.
Pass physical paths with no symlink components or '..'.
"""

from __future__ import annotations

import argparse
import ctypes
import errno
import fcntl
import hashlib
import json
import os
import secrets
import shutil
import stat
import sys
from collections.abc import Iterator
from contextlib import ExitStack, contextmanager
from pathlib import Path, PurePosixPath

VERSION = 1
MANIFEST = "manifest.json"
WORKSPACE = "workspace"
DIR_FLAGS = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
FILE_FLAGS = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK


class BackupError(Exception):
    pass


@contextmanager
def open_fd(
    name: str, flags: int, mode: int = 0o600, *, parent: int | None = None
) -> Iterator[int]:
    fd = os.open(name, flags, mode, dir_fd=parent)
    try:
        yield fd
    finally:
        os.close(fd)


def absolute_path(value: str) -> Path:
    path = Path(value).absolute()
    if not value or not path.name or ".." in path.parts or path.anchor != "/":
        raise BackupError(f"unsafe path: {value!r}")
    return path


def identity(info: os.stat_result) -> tuple[int, int]:
    return info.st_dev, info.st_ino


@contextmanager
def open_directory(path: Path) -> Iterator[tuple[int, set[tuple[int, int]]]]:
    # Walk from / so no symbolic link is followed, including ancestor components.
    with ExitStack() as stack:
        fd = stack.enter_context(open_fd("/", DIR_FLAGS))
        ancestors = {identity(os.fstat(fd))}
        for name in path.parts[1:]:
            fd = stack.enter_context(open_fd(name, DIR_FLAGS, parent=fd))
            ancestors.add(identity(os.fstat(fd)))
        yield fd, ancestors


def require_missing(parent: int, name: str) -> None:
    try:
        os.stat(name, dir_fd=parent, follow_symlinks=False)
    except FileNotFoundError:
        return
    raise BackupError(f"destination already exists: {name!r}")


def check_unchanged(before: os.stat_result, after: os.stat_result, path: PurePosixPath) -> None:
    def signature(info: os.stat_result):
        return (
            identity(info),
            info.st_mode,
            info.st_nlink,
            info.st_size,
            info.st_mtime_ns,
            info.st_ctime_ns,
        )

    if signature(before) != signature(after):
        raise BackupError(f"input changed during operation: {str(path)!r}")


def preserve_metadata(fd: int, info: os.stat_result) -> None:
    os.fchmod(fd, stat.S_IMODE(info.st_mode))
    os.utime(fd, ns=(info.st_atime_ns, info.st_mtime_ns))


def sync_publication(parent: int) -> None:
    # On macOS the final device flush also covers earlier fsyncs on this filesystem.
    full_sync = getattr(fcntl, "F_FULLFSYNC", None)
    if full_sync is not None:
        try:
            fcntl.fcntl(parent, full_sync)
            return
        except OSError as error:
            if error.errno not in {errno.EINVAL, errno.ENOTSUP, errno.EOPNOTSUPP, errno.ENOTTY}:
                raise
    os.fsync(parent)


def file_digest(parent: int, target: int | None, path: PurePosixPath, info: os.stat_result) -> str:
    with ExitStack() as stack:
        source = stack.enter_context(open_fd(path.name, FILE_FLAGS, parent=parent))
        check_unchanged(info, os.fstat(source), path)
        reader = stack.enter_context(os.fdopen(source, "rb", closefd=False))
        writer = None
        if target is not None:
            output = stack.enter_context(
                open_fd(path.name, os.O_WRONLY | os.O_CREAT | os.O_EXCL, parent=target)
            )
            writer = stack.enter_context(os.fdopen(output, "wb", closefd=False))
        digest = hashlib.sha256()
        while chunk := reader.read(1024 * 1024):
            digest.update(chunk)
            if writer is not None:
                writer.write(chunk)
        check_unchanged(info, os.fstat(source), path)
        if writer is not None:
            writer.flush()
            preserve_metadata(writer.fileno(), info)
            os.fsync(writer.fileno())
        return digest.hexdigest()


def inventory(source: int, target: int | None = None) -> bytes:
    """Inventory the input and optionally copy it to an owned empty directory."""
    entries: dict[str, dict[str, str | int]] = {}
    device = os.fstat(source).st_dev

    def record(path: PurePosixPath, info: os.stat_result, kind: str, **data: str) -> None:
        entries[str(path)] = {
            "kind": kind,
            "mode": stat.S_IMODE(info.st_mode),
            "mtime_ns": info.st_mtime_ns,
            **data,
        }

    def walk(parent: int, output: int | None, path: PurePosixPath, before: os.stat_result) -> None:
        if before.st_mode & (stat.S_ISUID | stat.S_ISGID):
            raise BackupError(f"set-ID directory: {str(path)!r}")
        record(path, before, "directory")
        for name in sorted(os.listdir(parent)):
            child = path / name
            info = os.stat(name, dir_fd=parent, follow_symlinks=False)
            if info.st_dev != device or info.st_mode & (stat.S_ISUID | stat.S_ISGID):
                raise BackupError(f"unsafe filesystem entry: {str(child)!r}")
            if stat.S_ISDIR(info.st_mode):
                with ExitStack() as stack:
                    directory = stack.enter_context(open_fd(name, DIR_FLAGS, parent=parent))
                    check_unchanged(info, os.fstat(directory), child)
                    subdir = None
                    if output is not None:
                        os.mkdir(name, 0o700, dir_fd=output)
                        subdir = stack.enter_context(open_fd(name, DIR_FLAGS, parent=output))
                    walk(directory, subdir, child, info)
            elif stat.S_ISREG(info.st_mode) and info.st_nlink == 1:
                record(child, info, "file", sha256=file_digest(parent, output, child, info))
            else:
                raise BackupError(f"unsupported filesystem entry: {str(child)!r}")
        check_unchanged(before, os.fstat(parent), path)
        if output is not None:
            preserve_metadata(output, before)
            os.fsync(output)

    walk(source, target, PurePosixPath("."), os.fstat(source))
    return (json.dumps({"version": VERSION, "entries": entries}, sort_keys=True) + "\n").encode()


def check_manifest(backup: int, actual: bytes) -> None:
    info = os.stat(MANIFEST, dir_fd=backup, follow_symlinks=False)
    if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
        raise BackupError("backup manifest must be a regular file")
    with (
        open_fd(MANIFEST, FILE_FLAGS, parent=backup) as fd,
        os.fdopen(fd, "rb", closefd=False) as file,
    ):
        check_unchanged(info, os.fstat(fd), PurePosixPath(MANIFEST))
        if file.read(len(actual) + 1) != actual:
            raise BackupError("backup workspace does not match its manifest")
        check_unchanged(info, os.fstat(fd), PurePosixPath(MANIFEST))


@contextmanager
def open_backup(backup: int) -> Iterator[int]:
    before = os.fstat(backup)
    if set(os.listdir(backup)) != {WORKSPACE, MANIFEST}:
        raise BackupError("backup must contain workspace/ and manifest.json")
    with open_fd(WORKSPACE, DIR_FLAGS, parent=backup) as workspace:
        if os.fstat(workspace).st_dev != before.st_dev:
            raise BackupError("backup workspace crosses a filesystem boundary")
        yield workspace
    check_unchanged(before, os.fstat(backup), PurePosixPath("."))


@contextmanager
def staging_directory(parent: int) -> Iterator[int]:
    name = f".workspace-backup-{secrets.token_hex(12)}"
    os.mkdir(name, 0o700, dir_fd=parent)
    try:
        with open_fd(name, DIR_FLAGS, parent=parent) as stage:
            yield stage
    finally:
        try:
            # Restore write access to our staged directories before removing them.
            for _, _, _, fd in os.fwalk(name, dir_fd=parent):
                os.fchmod(fd, 0o700)
            shutil.rmtree(name, dir_fd=parent)
        except OSError as error:
            print(f"Could not remove staging directory {name!r}: {error}", file=sys.stderr)


def publish(stage: int, parent: int, name: str) -> None:
    # os.rename can replace an empty directory created after the preflight check.
    libc = ctypes.CDLL(None, use_errno=True)
    # RENAME_EXCL on macOS and RENAME_NOREPLACE on Linux.
    symbol, flag = ("renameatx_np", 4) if sys.platform == "darwin" else ("renameat2", 1)
    rename = getattr(libc, symbol, None)
    if rename is None:
        raise BackupError("exclusive directory rename is unavailable")
    rename.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_uint]
    rename.restype = ctypes.c_int
    if rename(stage, b"result", parent, os.fsencode(name), flag) != 0:
        error = ctypes.get_errno()
        raise OSError(error, os.strerror(error), name)


def transfer(action: str, source: int, destination: Path) -> None:
    with open_directory(destination.parent) as (parent, ancestors):
        if identity(os.fstat(source)) in ancestors:
            raise BackupError("destination is inside the input directory")
        require_missing(parent, destination.name)
        published = False
        try:
            with staging_directory(parent) as stage:
                os.mkdir("result", 0o700, dir_fd=stage)
                with open_fd("result", DIR_FLAGS, parent=stage) as result:
                    final_mode = None
                    if action == "backup":
                        os.mkdir(WORKSPACE, 0o700, dir_fd=result)
                        with open_fd(WORKSPACE, DIR_FLAGS, parent=result) as workspace:
                            manifest = inventory(source, workspace)
                            if manifest != inventory(workspace):
                                raise BackupError("staged workspace differs from the input")
                        flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL
                        with (
                            open_fd(MANIFEST, flags, parent=result) as fd,
                            os.fdopen(fd, "wb", closefd=False) as file,
                        ):
                            file.write(manifest)
                            file.flush()
                            os.fsync(fd)
                        os.fsync(result)
                    else:
                        with open_backup(source) as workspace:
                            manifest = inventory(workspace, result)
                            check_manifest(source, manifest)
                        if manifest != inventory(result):
                            raise BackupError("staged workspace differs from the backup")
                        mode = stat.S_IMODE(os.fstat(result).st_mode)
                        if not mode & stat.S_IWUSR:
                            # Moving a directory across parents can require write access to '..'.
                            # Keep the root owner-only until its original mode can be restored.
                            os.fchmod(result, 0o700)
                            final_mode = mode
                    publish(stage, parent, destination.name)
                    published = True
                    if final_mode is not None:
                        os.fchmod(result, final_mode)
                    os.fsync(result)
                    os.fsync(stage)
            sync_publication(parent)
        except OSError as error:
            if published:
                raise BackupError(
                    f"destination was published at {str(destination)!r} "
                    f"but final metadata or durability could not be confirmed: {error}"
                ) from error
            raise


def validate(original: Path, backup: Path) -> None:
    with open_directory(original) as (source, source_ancestors):
        with open_directory(backup) as (bundle, bundle_ancestors):
            if (
                identity(os.fstat(source)) in bundle_ancestors
                or identity(os.fstat(bundle)) in source_ancestors
            ):
                raise BackupError("original and backup directories overlap")
            with open_backup(bundle) as workspace:
                actual = inventory(workspace)
                check_manifest(bundle, actual)
                if inventory(source) != actual:
                    raise BackupError("original workspace differs from the backup")


def main() -> int:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("action", choices=("backup", "validate", "restore"))
    parser.add_argument("source")
    parser.add_argument("target")
    args = parser.parse_args()
    try:
        if sys.platform not in {"linux", "darwin"}:
            raise BackupError("this utility requires Linux or macOS")
        source, target = absolute_path(args.source), absolute_path(args.target)
        if args.action == "validate":
            validate(source, target)
        else:
            with open_directory(source) as (fd, _):
                transfer(args.action, fd, target)
    except (BackupError, OSError, RecursionError) as error:
        parser.exit(1, f"{parser.prog}: {error}\n")
    except KeyboardInterrupt:
        parser.exit(130, f"{parser.prog}: interrupted\n")
    print(f"{args.action} complete: {str(target)!r}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
