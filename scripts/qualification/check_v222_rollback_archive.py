#!/usr/bin/env python3
"""Reject incomplete or escaping archives before disposable rollback restore."""

import hashlib
import pathlib
import re
import sys
import tarfile

LAUNCHER_SHA256 = "0916498688d10eafd751d1a11a4c153fe01c056c3945d607c06c8e6c6dfd7f93"
COMPOSE_SHA256 = "37c9cf130b37dba4af6fccf8443a8985c51b85e566fff3f79cce466e89ebc394"
ARCHIVES = (
    "home.tar",
    "launcher.tar",
    "langgraph_data.tar",
    "postgres_data.tar",
    "neo4j_data.tar",
    "neo4j_logs.tar",
)
FILES = (*ARCHIVES, "provenance.txt")
ROOT_RE = re.compile(r"/tmp/decepticon-rollback-[A-Za-z0-9-]+")
PROJECT_RE = re.compile(r"dcrollback[a-z0-9]+")


def fail(message: str) -> None:
    raise SystemExit(f"unsafe rollback archive: {message}")


def digest(path: pathlib.Path) -> str:
    value = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            value.update(chunk)
    return value.hexdigest()


def check_archive(path: pathlib.Path, prefix: str | None = None) -> tarfile.TarFile:
    archive = tarfile.open(path, "r:")
    seen: set[str] = set()
    for member in archive:
        name = member.name.removeprefix("./").rstrip("/")
        if name in ("", ".") and prefix is None and member.isdir():
            continue
        parts = pathlib.PurePosixPath(name).parts
        if (
            not name
            or name.startswith("/")
            or ".." in parts
            or pathlib.PurePosixPath(name).as_posix() != name
            or not (member.isfile() or member.isdir())
            or name in seen
        ):
            fail(f"unsafe tar member in {path.name}: {member.name}")
        if path.name == "launcher.tar":
            if name not in (".local", ".local/bin", ".local/bin/decepticon"):
                fail(f"unexpected tar member in {path.name}: {member.name}")
        elif prefix and name != prefix and not name.startswith(prefix + "/"):
            fail(f"unexpected tar member in {path.name}: {member.name}")
        seen.add(name)
    if path.name == "home.tar" and ".decepticon/.env.unbound" in seen:
        fail("the archived home already has an .env.unbound file")
    return archive


def read_member(archive: tarfile.TarFile, name: str) -> bytes:
    member = archive.getmember(name)
    if not member.isfile():
        fail(f"not a regular file: {name}")
    stream = archive.extractfile(member)
    if stream is None:
        fail(f"unreadable tar member: {name}")
    return stream.read()


def verify(backup: pathlib.Path) -> None:
    if not re.fullmatch(r"[A-Za-z0-9-]+", backup.name):
        fail("invalid backup directory name")
    for name in (*FILES, "SHA256SUMS"):
        candidate = backup / name
        if candidate.is_symlink() or not candidate.is_file():
            fail(f"missing or linked backup file: {name}")
    lines = (backup / "SHA256SUMS").read_text().splitlines()
    expected: dict[str, str] = {}
    for line in lines:
        match = re.fullmatch(r"([0-9a-f]{64})  ([A-Za-z0-9_.]+)", line)
        if not match or match[2] in expected:
            fail("invalid checksum manifest")
        expected[match[2]] = match[1]
    if set(expected) != set(FILES):
        fail("incomplete checksum manifest")
    for name, value in expected.items():
        if digest(backup / name) != value:
            fail(f"checksum mismatch: {name}")
    meta_lines = (backup / "provenance.txt").read_text().splitlines()
    if (
        len(meta_lines) != 2
        or not meta_lines[0].startswith("source_project=")
        or not meta_lines[1].startswith("source_root=")
    ):
        fail("invalid source provenance")
    project = meta_lines[0].split("=", 1)[1]
    root = meta_lines[1].split("=", 1)[1]
    if not PROJECT_RE.fullmatch(project) or len(project) > 32 or not ROOT_RE.fullmatch(root):
        fail("non-disposable source provenance")
    if backup.parent != pathlib.Path(root) / "backups":
        fail("backup is outside its source root")
    home = check_archive(backup / "home.tar", ".decepticon")
    launcher = check_archive(backup / "launcher.tar", ".local/bin/decepticon")
    if read_member(home, ".decepticon/.version").strip() != b"2.2.2":
        fail("not a v2.2.2 installation")
    env = read_member(home, ".decepticon/.env").decode("utf-8")
    if f"DECEPTICON_HOME={root}/user/.decepticon" not in env.splitlines():
        fail("source home binding mismatch")
    if f"DECEPTICON_COMPOSE_PROJECT={project}" not in env.splitlines():
        fail("source project binding mismatch")
    if (
        hashlib.sha256(read_member(launcher, ".local/bin/decepticon")).hexdigest()
        != LAUNCHER_SHA256
    ):
        fail("launcher is not the published v2.2.2 Linux asset")
    if (
        hashlib.sha256(read_member(home, ".decepticon/docker-compose.yml")).hexdigest()
        != COMPOSE_SHA256
    ):
        fail("Compose file is not the v2.2.2 tag bytes")
    for name in ARCHIVES[2:]:
        check_archive(backup / name)


if __name__ == "__main__":
    if len(sys.argv) != 2:
        fail("expected one backup directory")
    verify(pathlib.Path(sys.argv[1]).resolve(strict=True))
    print("verified disposable v2.2.2 rollback archives")
