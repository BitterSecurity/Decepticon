#!/usr/bin/env python3
"""Copy the seven stopped v2.2.2 checkpoint files on Linux without decoding pickle.

This is a recovery archive, not a migration or a claim that Quantum can run the
archived state. Keep the original source stopped and independently backed up.
"""

import argparse
import ctypes
import hashlib
import json
import os
import pathlib
import secrets
import shutil
import stat
import sys

FILES = (
    ".langgraph_checkpoint.1.pckl",
    ".langgraph_checkpoint.2.pckl",
    ".langgraph_checkpoint.3.pckl",
    ".langgraph_ops.pckl",
    ".langgraph_retry_counter.pckl",
    "store.pckl",
    "store.vectors.pckl",
)
FORMAT = "decepticon-v2.2.2-opaque-seven-file-ledger-v1"
DIR_FLAGS = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC
FILE_FLAGS = os.O_RDONLY | os.O_NONBLOCK | os.O_CLOEXEC
RENAME_NOREPLACE = 1


class LedgerError(Exception):
    pass


class PublishedError(LedgerError):
    """The destination exists, but its durability or readback is unverified."""


def open_regular(dir_fd: int, name: str) -> int:
    # O_PATH checks the inode type without opening a FIFO or device for I/O.
    probe = os.open(name, os.O_PATH | os.O_NOFOLLOW | os.O_CLOEXEC, dir_fd=dir_fd)
    try:
        info = os.fstat(probe)
        if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
            raise LedgerError(f"not an independent regular file: {name}")
        reader = os.open(f"/proc/self/fd/{probe}", FILE_FLAGS)
        opened = os.fstat(reader)
        if (opened.st_dev, opened.st_ino) != (info.st_dev, info.st_ino):
            os.close(reader)
            raise LedgerError(f"source inode changed during open: {name}")
        return reader
    finally:
        os.close(probe)


def directory_fd(path: pathlib.Path) -> int:
    if sys.platform != "linux":
        raise LedgerError("opaque checkpoint archives require Linux")
    if not path.is_absolute() or ".." in path.parts:
        raise LedgerError("path must be absolute without parent traversal")
    fd = os.open("/", DIR_FLAGS)
    try:
        for part in path.parts[1:]:
            next_fd = os.open(part, DIR_FLAGS, dir_fd=fd)
            os.close(fd)
            fd = next_fd
        return fd
    except BaseException:
        os.close(fd)
        raise


def read_file(dir_fd: int, name: str, limit: int | None = None) -> bytes:
    fd = open_regular(dir_fd, name)
    try:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
            raise LedgerError(f"not an independent regular file: {name}")
        if stat.S_IMODE(info.st_mode) != 0o600:
            raise LedgerError(f"unsafe ledger metadata mode: {name}")
        if limit is not None and info.st_size > limit:
            raise LedgerError(f"oversized ledger metadata: {name}")
        chunks = []
        size = 0
        while chunk := os.read(fd, 1024 * 1024):
            size += len(chunk)
            if limit is not None and size > limit:
                raise LedgerError(f"oversized ledger metadata: {name}")
            chunks.append(chunk)
        after = os.fstat(fd)
        if (
            after.st_dev,
            after.st_ino,
            after.st_size,
            after.st_mtime_ns,
            after.st_ctime_ns,
            after.st_mode,
        ) != (
            info.st_dev,
            info.st_ino,
            info.st_size,
            info.st_mtime_ns,
            info.st_ctime_ns,
            info.st_mode,
        ):
            raise LedgerError(f"file changed while reading: {name}")
        return b"".join(chunks)
    finally:
        os.close(fd)


def write_file(dir_fd: int, name: str, data: bytes, mode: int = 0o600) -> None:
    fd = os.open(name, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, mode, dir_fd=dir_fd)
    try:
        view = memoryview(data)
        while view:
            view = view[os.write(fd, view) :]
        os.fchmod(fd, mode)
        os.fsync(fd)
    finally:
        os.close(fd)


def sha(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def file_hash(dir_fd: int, name: str) -> tuple[int, str, int]:
    fd = open_regular(dir_fd, name)
    try:
        before = os.fstat(fd)
        if not stat.S_ISREG(before.st_mode) or before.st_nlink != 1:
            raise LedgerError(f"not an independent regular file: {name}")
        digest = hashlib.sha256()
        size = 0
        while chunk := os.read(fd, 1024 * 1024):
            digest.update(chunk)
            size += len(chunk)
        after = os.fstat(fd)
        if (
            before.st_dev,
            before.st_ino,
            before.st_size,
            before.st_mtime_ns,
            before.st_ctime_ns,
            before.st_mode,
        ) != (
            after.st_dev,
            after.st_ino,
            after.st_size,
            after.st_mtime_ns,
            after.st_ctime_ns,
            after.st_mode,
        ) or size != before.st_size:
            raise LedgerError(f"file changed while hashing: {name}")
        return size, digest.hexdigest(), stat.S_IMODE(before.st_mode)
    finally:
        os.close(fd)


def copy_file(source_fd: int, target_fd: int, name: str, mode: int) -> tuple[int, str, int]:
    reader = open_regular(source_fd, name)
    try:
        before = os.fstat(reader)
        if not stat.S_ISREG(before.st_mode) or before.st_nlink != 1:
            raise LedgerError(f"not an independent regular file: {name}")
        writer = os.open(
            name, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600, dir_fd=target_fd
        )
        try:
            digest = hashlib.sha256()
            size = 0
            while chunk := os.read(reader, 1024 * 1024):
                view = memoryview(chunk)
                while view:
                    view = view[os.write(writer, view) :]
                digest.update(chunk)
                size += len(chunk)
            os.fchmod(writer, mode)
            os.fsync(writer)
        finally:
            os.close(writer)
        after = os.fstat(reader)
        if (
            before.st_dev,
            before.st_ino,
            before.st_size,
            before.st_mtime_ns,
            before.st_ctime_ns,
            before.st_mode,
        ) != (
            after.st_dev,
            after.st_ino,
            after.st_size,
            after.st_mtime_ns,
            after.st_ctime_ns,
            after.st_mode,
        ) or size != before.st_size:
            raise LedgerError(f"source changed while copying: {name}")
        return size, digest.hexdigest(), stat.S_IMODE(before.st_mode)
    finally:
        os.close(reader)


def manifest_bytes(files: list[dict[str, object]]) -> bytes:
    return (
        json.dumps({"files": files, "format": FORMAT}, sort_keys=True, separators=(",", ":")) + "\n"
    ).encode()


def no_duplicate_keys(pairs: list[tuple[str, object]]) -> dict[str, object]:
    value: dict[str, object] = {}
    for key, item in pairs:
        if key in value:
            raise LedgerError("duplicate ledger JSON key")
        value[key] = item
    return value


def archive_files(archive_fd: int) -> list[dict[str, object]]:
    if stat.S_IMODE(os.fstat(archive_fd).st_mode) != 0o700:
        raise LedgerError("unsafe ledger directory mode")
    if set(os.listdir(archive_fd)) != {"files", "manifest.json", "receipt.sha256"}:
        raise LedgerError("ledger entry set differs")
    raw = read_file(archive_fd, "manifest.json", 65536)
    receipt = read_file(archive_fd, "receipt.sha256", 128)
    if receipt != (sha(raw) + "\n").encode():
        raise LedgerError("ledger receipt differs")
    try:
        manifest = json.loads(raw, object_pairs_hook=no_duplicate_keys)
    except (UnicodeError, ValueError) as exc:
        raise LedgerError("invalid ledger manifest") from exc
    if (
        not isinstance(manifest, dict)
        or set(manifest) != {"files", "format"}
        or manifest["format"] != FORMAT
    ):
        raise LedgerError("unknown ledger format")
    files = manifest["files"]
    if not isinstance(files, list) or len(files) != len(FILES):
        raise LedgerError("incomplete ledger file inventory")
    if [row.get("name") if isinstance(row, dict) else None for row in files] != list(FILES):
        raise LedgerError("unexpected ledger file name or order")
    if raw != manifest_bytes(files):
        raise LedgerError("noncanonical ledger manifest")
    contents_fd = os.open("files", DIR_FLAGS, dir_fd=archive_fd)
    try:
        if stat.S_IMODE(os.fstat(contents_fd).st_mode) != 0o700:
            raise LedgerError("unsafe ledger files directory mode")
        if set(os.listdir(contents_fd)) != set(FILES):
            raise LedgerError("ledger file inventory differs")
        for row in files:
            if set(row) != {"name", "bytes", "sha256", "mode"}:
                raise LedgerError("invalid ledger file metadata")
            name = row["name"]
            size, digest, archived_mode = file_hash(contents_fd, name)
            if type(row["bytes"]) is not int or row["bytes"] != size or row["sha256"] != digest:
                raise LedgerError(f"ledger checksum differs: {name}")
            if archived_mode != 0o600:
                raise LedgerError(f"unsafe archived file mode: {name}")
            if type(row["mode"]) is not int or row["mode"] < 0 or row["mode"] > 0o777:
                raise LedgerError(f"invalid ledger file mode: {name}")
    finally:
        os.close(contents_fd)
    return files


def publish(parent_fd: int, stage: str, destination: str) -> None:
    libc = ctypes.CDLL(None, use_errno=True)
    renameat2 = getattr(libc, "renameat2", None)
    if renameat2 is None:
        raise LedgerError("atomic no-replace rename is unavailable")
    renameat2.argtypes = [
        ctypes.c_int,
        ctypes.c_char_p,
        ctypes.c_int,
        ctypes.c_char_p,
        ctypes.c_uint,
    ]
    renameat2.restype = ctypes.c_int
    if (
        renameat2(
            parent_fd, os.fsencode(stage), parent_fd, os.fsencode(destination), RENAME_NOREPLACE
        )
        != 0
    ):
        error = ctypes.get_errno()
        raise OSError(error, os.strerror(error), destination)
    try:
        os.fsync(parent_fd)
    except OSError as exc:
        raise PublishedError(
            f"destination {destination} was published, but parent sync failed; inspect it"
        ) from exc


def output_parent(target: pathlib.Path, source: pathlib.Path) -> tuple[int, str]:
    if not target.is_absolute() or ".." in target.parts or target.name in {"", ".", ".."}:
        raise LedgerError("output must be a new absolute directory without traversal")
    if target == source or source in target.parents or target in source.parents:
        raise LedgerError("output and input paths overlap")
    return directory_fd(target.parent), target.name


def copy_to_stage(
    source_fd: int,
    parent_fd: int,
    destination: str,
    *,
    ledger: bool,
    files: list[dict[str, object]] | None = None,
) -> None:
    stage = f".v222-ledger-{secrets.token_hex(12)}"
    os.mkdir(stage, 0o700, dir_fd=parent_fd)
    try:
        stage_fd = os.open(stage, DIR_FLAGS, dir_fd=parent_fd)
        try:
            if ledger:
                os.mkdir("files", 0o700, dir_fd=stage_fd)
                content_fd = os.open("files", DIR_FLAGS, dir_fd=stage_fd)
            else:
                content_fd = stage_fd
            try:
                written = []
                for name in FILES:
                    expected = next((row for row in files or [] if row["name"] == name), None)
                    if ledger:
                        output_mode = 0o600
                    else:
                        if expected is None:
                            raise LedgerError(f"missing ledger file mode: {name}")
                        mode_value = expected["mode"]
                        if not isinstance(mode_value, int) or isinstance(mode_value, bool):
                            raise LedgerError(f"invalid ledger file mode: {name}")
                        output_mode = mode_value
                    size, digest, source_mode = copy_file(source_fd, content_fd, name, output_mode)
                    if expected and (expected["bytes"] != size or expected["sha256"] != digest):
                        raise LedgerError(f"source ledger changed during export: {name}")
                    written.append(
                        {"name": name, "bytes": size, "sha256": digest, "mode": source_mode}
                    )
                os.fsync(content_fd)
                if not ledger:
                    for row in files or []:
                        size, digest, mode = file_hash(content_fd, row["name"])
                        if (size, digest, mode) != (row["bytes"], row["sha256"], row["mode"]):
                            raise LedgerError(
                                f"exported file differs before publish: {row['name']}"
                            )
            finally:
                if content_fd != stage_fd:
                    os.close(content_fd)
            if ledger:
                if set(os.listdir(source_fd)) != set(FILES):
                    raise LedgerError("source inventory changed during archive")
                for row in written:
                    source_name = row["name"]
                    if not isinstance(source_name, str) or file_hash(source_fd, source_name)[
                        :2
                    ] != (
                        row["bytes"],
                        row["sha256"],
                    ):
                        raise LedgerError(f"source changed after copy: {source_name}")
                raw = manifest_bytes(written)
                write_file(stage_fd, "manifest.json", raw)
                write_file(stage_fd, "receipt.sha256", (sha(raw) + "\n").encode())
                archive_files(stage_fd)
            else:
                if set(os.listdir(stage_fd)) != set(FILES):
                    raise LedgerError("incomplete exported file inventory")
                for row in files or []:
                    source_name = row["name"]
                    if not isinstance(source_name, str) or file_hash(source_fd, source_name)[
                        :2
                    ] != (
                        row["bytes"],
                        row["sha256"],
                    ):
                        raise LedgerError(f"ledger changed after export copy: {source_name}")
            os.fsync(stage_fd)
        finally:
            os.close(stage_fd)
        publish(parent_fd, stage, destination)
    except PublishedError:
        raise
    except BaseException:
        try:
            shutil.rmtree(stage, dir_fd=parent_fd)
        except OSError as cleanup_exc:
            raise LedgerError(
                f"archive/export failed and private stage {stage} could not be cleaned; inspect it"
            ) from cleanup_exc
        raise


def archive(source: pathlib.Path, target: pathlib.Path) -> None:
    source_fd = directory_fd(source)
    try:
        if set(os.listdir(source_fd)) != set(FILES):
            raise LedgerError("source must contain exactly seven v2.2.2 checkpoint files")
        parent_fd, destination = output_parent(target, source)
        try:
            copy_to_stage(source_fd, parent_fd, destination, ledger=True)
            try:
                if set(os.listdir(source_fd)) != set(FILES):
                    raise LedgerError("source inventory changed during archive")
                archive_fd = os.open(destination, DIR_FLAGS, dir_fd=parent_fd)
                try:
                    archive_files(archive_fd)
                finally:
                    os.close(archive_fd)
            except (LedgerError, OSError) as exc:
                raise PublishedError(
                    f"destination {destination} was published, but readback failed; inspect it"
                ) from exc
        finally:
            os.close(parent_fd)
    finally:
        os.close(source_fd)


def verify(source: pathlib.Path) -> list[dict[str, object]]:
    source_fd = directory_fd(source)
    try:
        return archive_files(source_fd)
    finally:
        os.close(source_fd)


def receipt_digest(source: pathlib.Path) -> str:
    source_fd = directory_fd(source)
    try:
        return read_file(source_fd, "receipt.sha256", 128).decode("ascii").strip()
    finally:
        os.close(source_fd)


def export(source: pathlib.Path, target: pathlib.Path) -> None:
    files = verify(source)
    source_fd = directory_fd(source)
    try:
        content_fd = os.open("files", DIR_FLAGS, dir_fd=source_fd)
        try:
            parent_fd, destination = output_parent(target, source)
            try:
                copy_to_stage(content_fd, parent_fd, destination, ledger=False, files=files)
                try:
                    if archive_files(source_fd) != files:
                        raise LedgerError("ledger manifest changed during export")
                except (LedgerError, OSError) as exc:
                    raise PublishedError(
                        f"destination {destination} was published, but ledger readback failed; inspect it"
                    ) from exc
            finally:
                os.close(parent_fd)
        finally:
            os.close(content_fd)
    finally:
        os.close(source_fd)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("archive", "verify", "export"))
    parser.add_argument("source", type=pathlib.Path)
    parser.add_argument("target", type=pathlib.Path, nargs="?")
    args = parser.parse_args()
    if (args.action == "verify") != (args.target is None):
        parser.error("archive/export require a target; verify does not")
    try:
        if args.action == "archive":
            archive(args.source, args.target)
            try:
                receipt = receipt_digest(args.target)
            except (LedgerError, OSError) as exc:
                raise PublishedError(
                    "archive published but receipt readback failed; inspect it"
                ) from exc
        elif args.action == "verify":
            verify(args.source)
            receipt = receipt_digest(args.source)
        else:
            export(args.source, args.target)
            try:
                receipt = receipt_digest(args.source)
            except (LedgerError, OSError) as exc:
                raise PublishedError(
                    "export published but receipt readback failed; inspect it"
                ) from exc
    except (LedgerError, OSError) as exc:
        print(f"opaque v2 ledger refused: {exc}", file=sys.stderr)
        return 1
    print(f"opaque v2 ledger {args.action} verified; manifest_sha256={receipt}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
