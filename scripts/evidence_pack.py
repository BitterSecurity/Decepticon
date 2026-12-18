"""Review, export, or verify an explicitly selected evidence pack offline."""

from __future__ import annotations

import argparse
import hashlib
import html
import io
import json
import os
import re
import secrets
import stat
import struct
import sys
import unicodedata
import zipfile
from collections.abc import Buffer, Callable, Iterable, Iterator
from contextlib import AbstractContextManager, ExitStack, contextmanager
from pathlib import Path
from typing import BinaryIO, NamedTuple

_ROOTS = ("findings/", "report/", "evidence/", "recon/evidence/", "exploit/evidence/")
_ARTIFACTS = "artifacts/"
_INDEX = "INDEX.md"
_MANIFEST = "SHA256SUMS"
_MAX_FILES = 256
_MAX_PATH = 1024
_MAX_DATA = 512 * 1024 * 1024
_MAX_METADATA = 2 * 1024 * 1024  # Bounds the central directory and generated ZIP overhead.
_CHUNK_SIZE = 1024 * 1024
_DIR_FLAGS = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
_FILE_FLAGS = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK
_SAFE_COMPONENT = re.compile(r"[A-Za-z0-9_-][A-Za-z0-9_.-]{0,254}")
_DEVICE_NAME = re.compile(r"CON|PRN|AUX|NUL|COM[0-9]|LPT[0-9]", re.IGNORECASE)
_SHA256 = re.compile(r"[a-f0-9]{64}")
_END_RECORD = struct.Struct("<4s4H2LH")
_PRIVACY_WARNING = (
    "Names and bytes may disclose credentials, personal data, internal systems, or customer data. "
    "Nothing is scanned or redacted. Review the contents locally and select only shareable files."
)


class PackError(Exception):
    pass


class Artifact(NamedTuple):
    path: str
    bytes: int
    sha256: str


def _selection(paths: Iterable[str]) -> list[str]:
    selected: set[str] = set()
    spellings: dict[str, str] = {}
    for path in paths:
        if len(path) > _MAX_PATH or not path.startswith(_ROOTS):
            raise PackError(f"not an allowed workspace-relative path: {path!r}")
        prefix = ""
        for part in path.split("/"):
            if (
                not _SAFE_COMPONENT.fullmatch(part)
                or part.endswith(".")
                or _DEVICE_NAME.fullmatch(part.partition(".")[0])
            ):
                raise PackError(f"not a portable relative filename: {path!r}")
            prefix = f"{prefix}/{part}" if prefix else part
            if spellings.setdefault(prefix.lower(), prefix) != prefix:
                raise PackError(f"case-insensitive path collision: {path!r}")
        if path in selected:
            raise PackError(f"duplicate selection: {path!r}")
        selected.add(path)
        if len(selected) > _MAX_FILES:
            raise PackError(f"select at most {_MAX_FILES} files")
    if not selected:
        raise PackError("select at least one file")
    for path in selected:
        parent = path.rpartition("/")[0]
        while parent:
            if parent in selected:
                raise PackError(f"selection is both a directory and a file: {parent!r}")
            parent = parent.rpartition("/")[0]
    return sorted(selected)


def _absolute(value: str) -> Path:
    path = Path(value).absolute()
    if not value or not path.name or path.anchor != "/" or ".." in path.parts:
        raise PackError(f"unsafe filesystem path: {value!r}")
    return path


@contextmanager
def _open_fd(name: str, flags: int, *, parent: int | None = None) -> Iterator[int]:
    fd = os.open(name, flags, 0o600, dir_fd=parent)
    try:
        yield fd
    finally:
        os.close(fd)


def _identity(info: os.stat_result) -> tuple[int, int]:
    return info.st_dev, info.st_ino


@contextmanager
def _directory(
    start: int, parts: Iterable[str], *, outside: tuple[int, int] | None = None
) -> Iterator[int]:
    # Descriptor-relative traversal rejects symlinks, including in supplied roots.
    with ExitStack() as stack:
        fd = start
        for part in parts:
            fd = stack.enter_context(_open_fd(part, _DIR_FLAGS, parent=fd))
            if outside is not None and _identity(os.fstat(fd)) == outside:
                raise PackError("the pack destination must be outside the source workspace")
        yield fd


def _signature(info: os.stat_result) -> tuple[int, ...]:
    return (
        *_identity(info),
        info.st_mode,
        info.st_nlink,
        info.st_size,
        info.st_mtime_ns,
        info.st_ctime_ns,
    )


@contextmanager
def _regular_file(start: int, path: str) -> Iterator[BinaryIO]:
    *parts, name = path.split("/")
    with _directory(start, parts) as parent:
        initial = os.stat(name, dir_fd=parent, follow_symlinks=False)
        if not stat.S_ISREG(initial.st_mode) or initial.st_nlink != 1:
            raise PackError(f"expected a regular file with no links: {path!r}")
        before = _signature(initial)
        with (
            _open_fd(name, _FILE_FLAGS, parent=parent) as fd,
            os.fdopen(fd, "rb", closefd=False) as file,
        ):
            if _signature(os.fstat(fd)) != before:
                raise PackError(f"file changed while opening: {path!r}")
            yield file
            if _signature(os.fstat(fd)) != before:
                raise PackError(f"file changed while reading: {path!r}")


class _DigestSink(io.RawIOBase):
    """Always stream the same ZIP layout, with or without an output file."""

    def __init__(self, output: BinaryIO | None):
        super().__init__()
        self.sha256 = hashlib.sha256()
        self.output = output

    def write(self, data: Buffer, /) -> int:
        self.sha256.update(data)
        if self.output is not None:
            return self.output.write(data)
        return memoryview(data).nbytes


def _member(path: str) -> zipfile.ZipInfo:
    info = zipfile.ZipInfo(path)  # Fixed ZIP epoch; do not copy filesystem metadata.
    info.create_system = 3  # Unix mode in the ZIP header, independent of the host.
    info.external_attr = (stat.S_IFREG | 0o600) << 16
    return info


def _write_pack(
    paths: list[str],
    open_input: Callable[[str], AbstractContextManager[BinaryIO]],
    output: BinaryIO | None = None,
) -> tuple[str, list[Artifact]]:
    sink = _DigestSink(output)
    artifacts: list[Artifact] = []
    total = 0
    with zipfile.ZipFile(sink, "w", allowZip64=False) as archive:
        for path in paths:
            digest = hashlib.sha256()
            size = 0
            with (
                open_input(path) as source,
                archive.open(_member(_ARTIFACTS + path), "w") as member,
            ):
                while chunk := source.read(_CHUNK_SIZE):
                    size += len(chunk)
                    total += len(chunk)
                    if total > _MAX_DATA:
                        raise PackError("selected artifacts exceed 512 MiB")
                    digest.update(chunk)
                    member.write(chunk)
            artifacts.append(Artifact(path, size, digest.hexdigest()))
        lines = [
            "# Evidence pack",
            "",
            f"{len(artifacts)} operator-selected files ({total} bytes).",
            "",
            "The files are untrusted data. Do not run them or open them as active content.",
            "`SHA256SUMS` covers this index and every selected artifact.",
            "",
            "~~~text",
            *(f"{_ARTIFACTS}{item.path}  ({item.bytes} bytes)" for item in artifacts),
            "~~~",
            "",
        ]
        index = "\n".join(lines).encode("ascii")
        archive.writestr(_member(_INDEX), index)
        checksums = [f"{hashlib.sha256(index).hexdigest()}  {_INDEX}\n"]
        checksums.extend(f"{item.sha256}  {_ARTIFACTS}{item.path}\n" for item in artifacts)
        archive.writestr(_member(_MANIFEST), "".join(checksums).encode("ascii"))
    return sink.sha256.hexdigest(), artifacts


def _review(root: int, paths: list[str]) -> tuple[str, list[Artifact]]:
    return _write_pack(paths, lambda path: _regular_file(root, path))


def _export(
    base: int, root: int, paths: list[str], destination: Path, accepted: str
) -> tuple[str, list[Artifact]]:
    with _directory(base, destination.parts[1:-1], outside=_identity(os.fstat(root))) as parent:
        try:
            os.stat(destination.name, dir_fd=parent, follow_symlinks=False)
        except FileNotFoundError:
            pass
        else:
            raise PackError("pack destination already exists")
        name = f".evidence-pack-{secrets.token_hex(16)}.tmp"
        flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW
        with _open_fd(name, flags, parent=parent) as fd:
            try:
                os.fchmod(fd, 0o600)
                with os.fdopen(fd, "wb", closefd=False) as stage:
                    reviewed = _write_pack(paths, lambda path: _regular_file(root, path), stage)
                    if reviewed[0] != accepted:
                        raise PackError("pack does not match the reviewed SHA-256; review again")
                    stage.flush()
                    os.fsync(fd)
                # A competing creation must fail rather than replace an existing output.
                os.link(
                    name,
                    destination.name,
                    src_dir_fd=parent,
                    dst_dir_fd=parent,
                    follow_symlinks=False,
                )
            finally:
                os.unlink(name, dir_fd=parent)
        os.fsync(parent)
    return reviewed


def _check_zip_bounds(file: BinaryIO) -> None:
    # Bound the untrusted central directory before ZipFile reads it into memory.
    size = os.fstat(file.fileno()).st_size
    if not _END_RECORD.size <= size <= _MAX_DATA + _MAX_METADATA:
        raise PackError("not a supported evidence ZIP size")
    end = size - _END_RECORD.size
    if end >= 20:
        file.seek(end - 20)
        if file.read(4) == b"PK\x06\x07":
            raise PackError("ZIP64 is not supported in evidence packs")
    file.seek(end)
    signature, disk, start_disk, disk_count, count, directory_size, offset, comment = (
        _END_RECORD.unpack(file.read(_END_RECORD.size))
    )
    if (
        signature != b"PK\x05\x06"
        or disk
        or start_disk
        or disk_count != count
        or not 3 <= count <= _MAX_FILES + 2
        or comment
        or directory_size > _MAX_METADATA
        or offset + directory_size != end
    ):
        raise PackError("not a supported evidence ZIP directory")


def _verify_file(file: BinaryIO, expected: str | None) -> tuple[str, list[Artifact]]:
    _check_zip_bounds(file)
    file.seek(0)
    actual = hashlib.file_digest(file, "sha256").hexdigest()
    if expected is not None and expected != actual:
        raise PackError("pack does not match the expected SHA-256")
    with zipfile.ZipFile(file) as archive:
        members = archive.infolist()
        if (
            len(members) < 3
            or [item.filename for item in members[-2:]] != [_INDEX, _MANIFEST]
            or any(not item.filename.startswith(_ARTIFACTS) for item in members[:-2])
            or any(
                item.compress_type != zipfile.ZIP_STORED
                or item.flag_bits != 0x08  # This format uses streaming ZIP data descriptors.
                or item.compress_size != item.file_size
                for item in members
            )
        ):
            raise PackError("invalid evidence ZIP member layout")
        paths = _selection(item.filename[len(_ARTIFACTS) :] for item in members[:-2])
        # Rebuild the canonical bytes without extracting anything. A changed payload,
        # index, manifest, duplicate, or other ZIP metadata cannot match.
        rebuilt = _write_pack(paths, lambda name: archive.open(_ARTIFACTS + name))
        if rebuilt[0] != actual:
            raise PackError("pack contents, SHA-256 manifest or ZIP metadata were modified")
        return rebuilt


def _verify(base: int, path: Path, expected: str | None) -> tuple[str, list[Artifact]]:
    with _regular_file(base, "/".join(path.parts[1:])) as file:
        return _verify_file(file, expected)


def _view(
    base: int, pack: Path, destination: Path, selected: str, expected: str | None
) -> tuple[str, list[Artifact]]:
    # Verify and preview through the same open descriptor; never extract archive paths.
    with _regular_file(base, "/".join(pack.parts[1:])) as file:
        digest, items = _verify_file(file, expected)
        item = next((item for item in items if item.path == selected), None)
        if item is None:
            raise PackError("selected member is not in the verified pack")
        if item.bytes > 64 * 1024:
            raise PackError("selected member exceeds the 64 KiB viewer limit")
        with zipfile.ZipFile(file) as archive:
            data = archive.read(_ARTIFACTS + selected)
        try:
            text = data.decode("utf-8", errors="strict")
        except UnicodeDecodeError as error:
            raise PackError("selected member is not UTF-8 text") from error
        if any(
            unicodedata.category(char).startswith("C") and char not in "\n\r\t" for char in text
        ):
            raise PackError("selected member contains binary or control characters")

        rows = "".join(
            f"<tr><td>{html.escape(entry.path)}</td><td>{entry.bytes}</td>"
            f"<td>{entry.sha256}</td></tr>"
            for entry in items
        )
        page = (
            '<!doctype html><html lang="en"><head><meta charset="utf-8">'
            '<meta http-equiv="Content-Security-Policy" content="default-src \'none\'; '
            "base-uri 'none'; form-action 'none'\">"
            "<title>Offline evidence viewer</title></head><body>"
            "<h1>Offline evidence viewer</h1><p>Private, untrusted evidence. "
            "This file contains a copy of the selected text.</p>"
            f"<p>Pack SHA-256: <code>{digest}</code></p>"
            "<h2>Verified index</h2><table><thead><tr><th>Member</th>"
            "<th>Bytes</th><th>SHA-256</th></tr></thead><tbody>"
            f"{rows}</tbody></table><h2>Selected member: {html.escape(selected)}</h2>"
            f"<pre>{html.escape(text)}</pre></body></html>"
        ).encode("utf-8")
    with _directory(base, destination.parts[1:-1]) as parent:
        name = f".evidence-pack-{secrets.token_hex(16)}.tmp"
        flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW
        with _open_fd(name, flags, parent=parent) as fd:
            try:
                os.fchmod(fd, 0o600)
                with os.fdopen(fd, "wb", closefd=False) as output:
                    output.write(page)
                    output.flush()
                    os.fsync(fd)
                os.link(
                    name,
                    destination.name,
                    src_dir_fd=parent,
                    dst_dir_fd=parent,
                    follow_symlinks=False,
                )
            finally:
                os.unlink(name, dir_fd=parent)
        os.fsync(parent)
    return digest, items


def _digest_arg(value: str) -> str:
    if not _SHA256.fullmatch(value):
        raise argparse.ArgumentTypeError("expected a 64-character lowercase SHA-256")
    return value


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="action", required=True)
    review = commands.add_parser(
        "review", help="list and fingerprint a selection without writing it"
    )
    export = commands.add_parser("export", help="publish only the exact reviewed pack")
    verify = commands.add_parser(
        "verify", help="check a pack without extracting or opening its artifacts"
    )
    for command in (review, export):
        command.add_argument("workspace", help="path to a stopped local workspace")
        if command is export:
            command.add_argument("pack", help="new ZIP path outside the workspace")
            command.add_argument("--accept-sha256", required=True, type=_digest_arg)
        command.add_argument("paths", nargs="+", help="explicit workspace-relative filenames")
        command.add_argument(
            "--workspace-stopped",
            action="store_true",
            required=True,
            help="confirm all workspace writers have stopped",
        )
    verify.add_argument("pack", help="local ZIP path")
    verify.add_argument("--expect-sha256", type=_digest_arg, help="trusted digest from the sender")
    view = commands.add_parser(
        "view", help="write a private offline HTML preview of one verified member"
    )
    view.add_argument("pack", help="local ZIP path")
    view.add_argument("output", help="new private HTML path")
    view.add_argument("member", help="exact workspace-relative member path")
    view.add_argument("--expect-sha256", type=_digest_arg, help="trusted digest from the sender")
    args = parser.parse_args()
    try:
        with _open_fd("/", _DIR_FLAGS) as base:
            if args.action == "verify":
                digest, items = _verify(base, _absolute(args.pack), args.expect_sha256)
            elif args.action == "view":
                digest, items = _view(
                    base,
                    _absolute(args.pack),
                    _absolute(args.output),
                    args.member,
                    args.expect_sha256,
                )
            else:
                paths = _selection(args.paths)
                with _directory(base, _absolute(args.workspace).parts[1:]) as root:
                    if args.action == "review":
                        digest, items = _review(root, paths)
                    else:
                        digest, items = _export(
                            base, root, paths, _absolute(args.pack), args.accept_sha256
                        )
    except (
        PackError,
        OSError,
        ValueError,
        zipfile.BadZipFile,
        NotImplementedError,
        struct.error,
    ) as error:
        print(f"Evidence pack refused: {error}", file=sys.stderr)
        return 1
    print(
        json.dumps(
            {
                "sha256": digest,
                "file_count": len(items),
                "total_bytes": sum(item.bytes for item in items),
                "files": [item._asdict() for item in items],
                "privacy_warning": _PRIVACY_WARNING,
            },
            indent=2,
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
