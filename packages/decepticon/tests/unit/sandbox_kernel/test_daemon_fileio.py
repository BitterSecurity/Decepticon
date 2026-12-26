"""File-IO tests for ``DaemonSandbox`` (``upload_files`` / ``download_files``).

The daemon runs only inside the Linux sandbox container and addresses files
by POSIX-absolute ``/workspace`` paths — it rejects anything not starting
with ``/``. On Windows ``tmp_path`` is drive-rooted, so these real-filesystem
tests are POSIX-only (see the module-level skip).
"""

from __future__ import annotations

import os
from pathlib import Path

import pytest
from decepticon_sandbox.kernel.daemon import DaemonSandbox

pytestmark = pytest.mark.skipif(
    os.name == "nt",
    reason="DaemonSandbox file IO uses POSIX-absolute paths; the daemon runs "
    "only inside the Linux sandbox container",
)


# ── upload_files ────────────────────────────────────────────────────────


def test_upload_writes_file(tmp_path: Path) -> None:
    target = tmp_path / "out.txt"

    [resp] = DaemonSandbox().upload_files([(str(target), b"hello")])

    assert resp.error is None
    assert target.read_bytes() == b"hello"


def test_upload_creates_missing_parent_directories(tmp_path: Path) -> None:
    target = tmp_path / "deep" / "nested" / "out.txt"

    [resp] = DaemonSandbox().upload_files([(str(target), b"x")])

    assert resp.error is None
    assert target.read_bytes() == b"x"


def test_upload_rejects_relative_path() -> None:
    [resp] = DaemonSandbox().upload_files([("relative/out.txt", b"x")])

    assert resp.error == "invalid_path"


def test_upload_reports_permission_denied(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    def _denied(self: Path, data: bytes) -> int:
        raise PermissionError

    monkeypatch.setattr(Path, "write_bytes", _denied)

    [resp] = DaemonSandbox().upload_files([(str(tmp_path / "out.txt"), b"x")])

    assert resp.error == "permission_denied"


def test_upload_reports_is_directory(tmp_path: Path) -> None:
    existing_dir = tmp_path / "a-directory"
    existing_dir.mkdir()

    [resp] = DaemonSandbox().upload_files([(str(existing_dir), b"x")])

    assert resp.error == "is_directory"


def test_upload_batch_returns_one_ordered_response_per_input(tmp_path: Path) -> None:
    files = [(str(tmp_path / f"f{i}.txt"), f"c{i}".encode()) for i in range(3)]

    responses = DaemonSandbox().upload_files(files)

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

    [resp] = DaemonSandbox().upload_files([(str(link), b"overwritten")])

    assert resp.error == "invalid_path"
    assert outside.read_bytes() == b"outside-secret"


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
