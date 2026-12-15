"""The sandbox must publish complete immutable snapshots or no snapshot."""

import os
from pathlib import Path

from decepticon_sandbox.kernel.daemon import DaemonSandbox


def test_immutable_publish_is_create_only_and_retryable(tmp_path: Path, monkeypatch) -> None:
    workspace = tmp_path / "workspace"
    workspace.mkdir()
    sandbox = DaemonSandbox(workspace_path=str(workspace))
    snapshot = workspace / "plan" / "artifacts" / "snapshot.json"

    original_fsync = os.fsync
    failed = False

    def fail_first_sync(fd: int) -> None:
        nonlocal failed
        if not failed:
            failed = True
            raise OSError("injected disk failure")
        original_fsync(fd)

    monkeypatch.setattr(os, "fsync", fail_first_sync)
    first = sandbox.put_immutable(str(snapshot), b"complete snapshot")
    assert first.status == "io_error"
    assert not snapshot.exists()

    monkeypatch.setattr(os, "fsync", original_fsync)
    assert sandbox.put_immutable(str(snapshot), b"complete snapshot").status == "created"
    assert sandbox.put_immutable(str(snapshot), b"complete snapshot").status == "already_identical"
    assert sandbox.put_immutable(str(snapshot), b"different snapshot").status == "conflict"
    assert snapshot.read_bytes() == b"complete snapshot"


def test_immutable_publish_rejects_parent_symlink(tmp_path: Path) -> None:
    workspace = tmp_path / "workspace"
    outside = tmp_path / "outside"
    workspace.mkdir()
    outside.mkdir()
    (workspace / "plan").symlink_to(outside, target_is_directory=True)
    sandbox = DaemonSandbox(workspace_path=str(workspace))

    result = sandbox.put_immutable(str(workspace / "plan" / "snapshot.json"), b"secret")

    assert result.status == "invalid_path"
    assert not (outside / "snapshot.json").exists()
