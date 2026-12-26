"""File-IO tests for ``DaemonSandbox`` (``upload_files`` / ``download_files``).

The daemon runs only inside the Linux sandbox container and addresses files
by POSIX-absolute ``/workspace`` paths — it rejects anything not starting
with ``/``. On Windows ``tmp_path`` is drive-rooted, so these real-filesystem
tests are POSIX-only (see the module-level skip).
"""

from __future__ import annotations

import os
import threading
import time
from pathlib import Path

import pytest
from decepticon_sandbox.kernel.daemon import DaemonSandbox

pytestmark = pytest.mark.skipif(
    os.name == "nt",
    reason="DaemonSandbox file IO uses POSIX-absolute paths; the daemon runs "
    "only inside the Linux sandbox container",
)


# ── upload_files ────────────────────────────────────────────────────────


def test_upload_writes_file(download_workspace: Path) -> None:
    target = download_workspace / "out.txt"

    [resp] = _download_sandbox(download_workspace).upload_files([(str(target), b"hello")])

    assert resp.error is None
    assert target.read_bytes() == b"hello"
    assert target.stat().st_mode & 0o777 == 0o600


def test_upload_creates_missing_parent_directories(download_workspace: Path) -> None:
    target = download_workspace / "deep" / "nested" / "out.txt"

    [resp] = _download_sandbox(download_workspace).upload_files([(str(target), b"x")])

    assert resp.error is None
    assert target.read_bytes() == b"x"


def test_upload_rejects_relative_path() -> None:
    [resp] = DaemonSandbox().upload_files([("relative/out.txt", b"x")])

    assert resp.error == "invalid_path"


def test_upload_reports_permission_denied(download_workspace: Path) -> None:
    target = download_workspace / "out.txt"
    target.write_bytes(b"locked")
    target.chmod(0o444)

    [resp] = _download_sandbox(download_workspace).upload_files([(str(target), b"x")])

    assert resp.error == "permission_denied"
    assert target.read_bytes() == b"locked"


def test_upload_reports_is_directory(download_workspace: Path) -> None:
    existing_dir = download_workspace / "a-directory"
    existing_dir.mkdir()

    [resp] = _download_sandbox(download_workspace).upload_files([(str(existing_dir), b"x")])

    assert resp.error == "is_directory"


def test_upload_batch_returns_one_ordered_response_per_input(download_workspace: Path) -> None:
    files = [(str(download_workspace / f"f{i}.txt"), f"c{i}".encode()) for i in range(3)]

    responses = _download_sandbox(download_workspace).upload_files(files)

    assert [r.path for r in responses] == [p for p, _ in files]
    assert all(r.error is None for r in responses)


def test_upload_empty_list() -> None:
    assert DaemonSandbox().upload_files([]) == []


# ── download_files ──────────────────────────────────────────────────────


@pytest.fixture
def download_workspace(tmp_path: Path) -> Path:
    root = tmp_path / "workspace"
    root.mkdir()
    return root


def _download_sandbox(workspace: Path) -> DaemonSandbox:
    sandbox = DaemonSandbox()
    sandbox._workspace_path = str(workspace)
    return sandbox


def test_download_reads_file(download_workspace: Path) -> None:
    source = download_workspace / "in.txt"
    source.write_bytes(b"payload")

    [resp] = _download_sandbox(download_workspace).download_files([str(source)])

    assert resp.error is None
    assert resp.content == b"payload"


def test_download_round_trips_an_upload(download_workspace: Path) -> None:
    sandbox = _download_sandbox(download_workspace)
    target = str(download_workspace / "rt.bin")

    sandbox.upload_files([(target, b"\x00\x01\x02round")])
    [resp] = sandbox.download_files([target])

    assert resp.content == b"\x00\x01\x02round"


def test_download_missing_file_reports_not_found(download_workspace: Path) -> None:
    [resp] = _download_sandbox(download_workspace).download_files(
        [str(download_workspace / "absent.txt")]
    )

    assert resp.content is None
    assert resp.error == "file_not_found"


def test_download_rejects_relative_path() -> None:
    [resp] = DaemonSandbox().download_files(["relative.txt"])

    assert resp.error == "invalid_path"


def test_download_rejects_path_outside_workspace(download_workspace: Path, tmp_path: Path) -> None:
    outside = tmp_path / "secret.txt"
    outside.write_bytes(b"outside-secret")

    [resp] = _download_sandbox(download_workspace).download_files([str(outside)])

    assert resp.content is None
    assert resp.error == "invalid_path"
    assert outside.read_bytes() == b"outside-secret"


def test_download_rejects_traversal_outside_workspace(
    download_workspace: Path, tmp_path: Path
) -> None:
    outside = tmp_path / "secret.txt"
    outside.write_bytes(b"outside-secret")
    traversal = str(download_workspace / ".." / "secret.txt")

    [resp] = _download_sandbox(download_workspace).download_files([traversal])

    assert resp.content is None
    assert resp.error == "invalid_path"


def test_download_rejects_symlink_escape(download_workspace: Path, tmp_path: Path) -> None:
    outside = tmp_path / "secret.txt"
    outside.write_bytes(b"outside-secret")
    link = download_workspace / "escape-link"
    link.symlink_to(outside)

    [resp] = _download_sandbox(download_workspace).download_files([str(link)])

    assert resp.content is None
    assert resp.error == "invalid_path"


def test_download_rejects_hardlink_to_outside_secret(
    download_workspace: Path, tmp_path: Path
) -> None:
    outside = tmp_path / "secret.txt"
    outside.write_bytes(b"outside-secret")
    link = download_workspace / "hardlink-secret"
    os.link(outside, link)

    [resp] = _download_sandbox(download_workspace).download_files([str(link)])

    assert resp.content is None
    assert resp.error == "invalid_path"
    assert outside.read_bytes() == b"outside-secret"


def test_upload_refuses_hardlink_to_outside_secret(
    download_workspace: Path, tmp_path: Path
) -> None:
    outside = tmp_path / "secret.txt"
    outside.write_bytes(b"outside-secret")
    link = download_workspace / "hardlink-secret"
    os.link(outside, link)

    [resp] = _download_sandbox(download_workspace).upload_files([(str(link), b"overwritten")])

    assert resp.error == "invalid_path"
    assert outside.read_bytes() == b"outside-secret"


def test_upload_rejects_path_outside_workspace(download_workspace: Path, tmp_path: Path) -> None:
    outside = tmp_path / "upload-outside.txt"

    [resp] = _download_sandbox(download_workspace).upload_files(
        [(str(outside), b"uploaded-outside")]
    )

    assert resp.error == "invalid_path"
    assert not outside.exists()


def test_upload_rejects_traversal_outside_workspace(
    download_workspace: Path, tmp_path: Path
) -> None:
    outside = tmp_path / "upload-outside.txt"
    traversal = str(download_workspace / ".." / "upload-outside.txt")

    [resp] = _download_sandbox(download_workspace).upload_files([(traversal, b"uploaded-outside")])

    assert resp.error == "invalid_path"
    assert not outside.exists()


def test_upload_rejects_symlink_escape(download_workspace: Path, tmp_path: Path) -> None:
    outside = tmp_path / "upload-outside.txt"
    outside.write_bytes(b"outside-original")
    link = download_workspace / "escape-link"
    link.symlink_to(outside)

    [resp] = _download_sandbox(download_workspace).upload_files([(str(link), b"uploaded-outside")])

    assert resp.error == "invalid_path"
    assert outside.read_bytes() == b"outside-original"


def _replace_with_file(path: Path, content: bytes) -> None:
    tmp = path.with_name(path.name + ".swap-tmp")
    if tmp.exists() or tmp.is_symlink():
        tmp.unlink()
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
    try:
        os.write(fd, content)
    finally:
        os.close(fd)
    os.replace(tmp, path)


def _replace_with_symlink(path: Path, target: Path) -> None:
    tmp = path.with_name(path.name + ".swap-link")
    if tmp.exists() or tmp.is_symlink():
        tmp.unlink()
    tmp.symlink_to(target)
    os.replace(tmp, path)


def test_upload_swap_cannot_overwrite_outside_file(
    download_workspace: Path, tmp_path: Path
) -> None:
    dest = download_workspace / "upload-race-clean.txt"
    outside = tmp_path / "upload-race-clean-outside.txt"
    outside.write_bytes(b"outside-original")
    _replace_with_file(dest, b"inside-before")
    sandbox = _download_sandbox(download_workspace)
    stop = threading.Event()

    def racer() -> None:
        while not stop.is_set():
            try:
                _replace_with_symlink(dest, outside)
                _replace_with_file(dest, b"inside-before")
            except OSError:
                continue

    thread = threading.Thread(target=racer, daemon=True)
    thread.start()
    time.sleep(0.02)
    outside_hits = 0
    try:
        for _ in range(400):
            sandbox.upload_files([(str(dest), b"uploaded-race")])
            if outside.read_bytes() != b"outside-original":
                outside_hits += 1
                outside.write_bytes(b"outside-original")
    finally:
        stop.set()
        thread.join(timeout=2)

    assert outside_hits == 0
    assert outside.read_bytes() == b"outside-original"


def test_download_refuses_oversized_file(download_workspace: Path) -> None:
    source = download_workspace / "huge.bin"
    source.write_bytes(b"x" * 20)

    [resp] = _download_sandbox(download_workspace).download_files([str(source)], max_bytes=8)

    assert resp.content is None
    assert resp.error == "file_too_large"


def test_download_directory_reports_is_directory(download_workspace: Path) -> None:
    [resp] = _download_sandbox(download_workspace).download_files([str(download_workspace)])

    assert resp.content is None
    assert resp.error == "is_directory"


def test_download_batch_returns_one_ordered_response_per_input(download_workspace: Path) -> None:
    sources: list[str] = []
    for i in range(3):
        path = download_workspace / f"d{i}.txt"
        path.write_bytes(f"v{i}".encode())
        sources.append(str(path))

    responses = _download_sandbox(download_workspace).download_files(sources)

    assert [r.path for r in responses] == sources
    assert [r.content for r in responses] == [b"v0", b"v1", b"v2"]


def test_download_empty_list() -> None:
    assert DaemonSandbox().download_files([]) == []


# ── construction ────────────────────────────────────────────────────────


def test_daemon_uses_empty_exec_prefix() -> None:
    """The in-container daemon runs subprocesses directly — no docker-exec hop."""
    assert DaemonSandbox()._exec_prefix == []
