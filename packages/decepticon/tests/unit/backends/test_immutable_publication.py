"""The sandbox must publish complete immutable snapshots or no snapshot."""

import base64
import importlib
import os
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import pytest
from decepticon_sandbox.kernel.daemon import DaemonSandbox
from decepticon_sandbox.kernel.immutable import put_immutable
from decepticon_sandbox.kernel.protocol import ImmutablePublishResponse
from deepagents.backends import CompositeBackend
from deepagents.backends.protocol import FileDownloadResponse, FileUploadResponse
from fastapi.testclient import TestClient

from decepticon.artifacts.storage import MaterializationError, _snapshot
from decepticon.backends.http_transport import HTTPTransportSandbox
from decepticon.backends.openshell_sandbox import OpenShellSandbox
from decepticon.middleware.artifact_backend import ArtifactFilesystemBackend


def test_immutable_publish_is_create_only_and_retryable(tmp_path: Path, monkeypatch) -> None:
    workspace = tmp_path / "workspace"
    workspace.mkdir()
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
    first = put_immutable(str(workspace), str(snapshot), b"complete snapshot")
    assert first.status == "io_error"
    assert not snapshot.exists()
    assert not list(snapshot.parent.glob(".decepticon-immutable-*"))

    monkeypatch.setattr(os, "fsync", original_fsync)
    assert put_immutable(str(workspace), str(snapshot), b"complete snapshot").status == "created"
    assert (
        put_immutable(str(workspace), str(snapshot), b"complete snapshot").status
        == "already_identical"
    )
    assert put_immutable(str(workspace), str(snapshot), b"different snapshot").status == "conflict"
    assert snapshot.read_bytes() == b"complete snapshot"


def test_immutable_publish_rejects_parent_symlink(tmp_path: Path) -> None:
    workspace = tmp_path / "workspace"
    outside = tmp_path / "outside"
    workspace.mkdir()
    outside.mkdir()
    (workspace / "plan").symlink_to(outside, target_is_directory=True)
    result = put_immutable(str(workspace), str(workspace / "plan" / "snapshot.json"), b"secret")

    assert result.status == "invalid_path"
    assert not (outside / "snapshot.json").exists()


def test_immutable_publish_rejects_final_symlink(tmp_path: Path) -> None:
    workspace = tmp_path / "workspace"
    workspace.mkdir()
    outside = tmp_path / "outside.json"
    outside.write_bytes(b"same bytes")
    snapshot = workspace / "snapshot.json"
    snapshot.symlink_to(outside)

    result = put_immutable(str(workspace), str(snapshot), b"same bytes")

    assert result.status == "invalid_path"
    assert snapshot.is_symlink()
    assert outside.read_bytes() == b"same bytes"


def test_immutable_publish_rejects_fifo_without_blocking(tmp_path: Path) -> None:
    workspace = tmp_path / "workspace"
    workspace.mkdir()
    snapshot = workspace / "snapshot.json"
    os.mkfifo(snapshot)

    result = put_immutable(str(workspace), str(snapshot), b"content")

    assert result.status == "invalid_path"
    assert snapshot.is_fifo()


def test_immutable_publish_concurrent_different_bytes(tmp_path: Path) -> None:
    workspace = tmp_path / "workspace"
    workspace.mkdir()
    snapshot = workspace / "snapshot.json"
    contents = (b"first complete snapshot", b"second complete snapshot")

    with ThreadPoolExecutor(max_workers=2) as executor:
        results = list(
            executor.map(
                lambda content: put_immutable(str(workspace), str(snapshot), content), contents
            )
        )

    assert sorted(result.status for result in results) == ["conflict", "created"]
    assert snapshot.read_bytes() in contents


def test_immutable_publish_http_route(tmp_path: Path, monkeypatch) -> None:
    workspace = tmp_path / "workspace"
    workspace.mkdir()
    snapshot = workspace / "snapshot.json"
    app = importlib.import_module("decepticon_sandbox.server.app")
    backend = DaemonSandbox()
    backend._workspace_path = str(workspace)
    monkeypatch.setattr(app, "_backend", backend)
    monkeypatch.setattr(app, "_required_token", None)

    with TestClient(app.app) as client:
        payload = {"path": str(snapshot), "data_b64": base64.b64encode(b"complete").decode()}
        first = client.post("/put_immutable", json=payload)
        second = client.post("/put_immutable", json=payload)

    assert first.status_code == 200 and first.json()["status"] == "created"
    assert second.status_code == 200 and second.json()["status"] == "already_identical"
    assert snapshot.read_bytes() == b"complete"


def test_artifact_backend_maps_only_default_route_and_checks_echo() -> None:
    class Publisher:
        def __init__(self) -> None:
            self.path = ""

        def put_immutable(self, path: str, content: bytes) -> ImmutablePublishResponse:
            self.path = path
            return ImmutablePublishResponse(path, "created")

    publisher = Publisher()
    routed = CompositeBackend(default=publisher, routes={"/skills/": publisher})
    backend = ArtifactFilesystemBackend(routed, "/workspace/engagement")
    result = backend.put_immutable("plan/artifacts/1.json", b"content")
    assert result == ImmutablePublishResponse("plan/artifacts/1.json", "created")
    assert publisher.path == "/workspace/engagement/plan/artifacts/1.json"

    class WrongEcho(Publisher):
        def put_immutable(self, path: str, content: bytes) -> ImmutablePublishResponse:
            return ImmutablePublishResponse("/workspace/foreign/private", "created")

    wrong = ArtifactFilesystemBackend(WrongEcho(), "/workspace/engagement")
    assert wrong.put_immutable("plan/artifacts/1.json", b"content").status == "io_error"

    captured = CompositeBackend(default=publisher, routes={"/workspace/": publisher})
    unsafe = ArtifactFilesystemBackend(captured, "/workspace/engagement")
    assert unsafe.put_immutable("plan/artifacts/1.json", b"content").status == "unsupported"


def test_atomic_snapshot_uses_create_only_contract_without_upload() -> None:
    class AtomicBackend:
        supports_immutable_snapshots = True
        uploaded = False

        def put_immutable(self, path: str, content: bytes) -> ImmutablePublishResponse:
            assert path == "plan/artifacts/1.json"
            assert content == b"complete"
            return ImmutablePublishResponse(path, "created")

        def upload_files(self, files):
            self.uploaded = True
            raise AssertionError("immutable snapshot used generic upload")

        def download_files(self, paths):
            raise AssertionError("immutable snapshot used read-then-upload")

    backend = AtomicBackend()
    _snapshot(backend, "plan/artifacts/1.json", b"complete")
    assert not backend.uploaded


def test_only_admitted_openshell_backend_selects_atomic_snapshots() -> None:
    openshell = object.__new__(OpenShellSandbox)
    http = object.__new__(HTTPTransportSandbox)
    allowed = ArtifactFilesystemBackend(
        CompositeBackend(default=openshell, routes={"/skills/": http}),
        "/workspace/engagement",
    )
    saas = ArtifactFilesystemBackend(http, "/workspace/engagement")
    captured = ArtifactFilesystemBackend(
        CompositeBackend(
            default=openshell, routes={"/workspace/engagement/plan/artifacts/1/": http}
        ),
        "/workspace/engagement",
    )

    assert allowed.supports_immutable_snapshots
    assert not saas.supports_immutable_snapshots
    assert captured.supports_immutable_snapshots
    assert (
        captured.put_immutable("plan/artifacts/1/000001.json", b"complete").status == "unsupported"
    )

    def reject_upload(files):
        raise AssertionError("captured route fell back to generic upload")

    captured.upload_files = reject_upload
    with pytest.raises(MaterializationError, match="Immutable publication failed"):
        _snapshot(captured, "plan/artifacts/1/000001.json", b"complete")


@pytest.mark.parametrize("status", ["conflict", "unsupported"])
def test_atomic_snapshot_fails_closed_on_conflict_or_unsupported(status: str) -> None:
    class AtomicBackend:
        supports_immutable_snapshots = True

        def put_immutable(self, path: str, content: bytes) -> ImmutablePublishResponse:
            return ImmutablePublishResponse(path, status)

        def upload_files(self, files):
            raise AssertionError("generic upload must not run")

    with pytest.raises(MaterializationError, match="Immutable"):
        _snapshot(AtomicBackend(), "plan/artifacts/1.json", b"complete")


def test_non_openshell_snapshot_preserves_current_upload_path() -> None:
    class LegacyBackend:
        uploaded = False

        def download_files(self, paths):
            return [FileDownloadResponse(path=paths[0], content=None, error="file_not_found")]

        def upload_files(self, files):
            self.uploaded = True
            return [FileUploadResponse(path=files[0][0], error=None)]

    backend = LegacyBackend()
    _snapshot(backend, "plan/artifacts/1.json", b"complete")
    assert backend.uploaded
