"""Daemon imports stay lean; real agent transports retain their contracts."""

import importlib
import json
import os
import shutil
import subprocess
import sys
from contextlib import contextmanager
from pathlib import Path

import httpx
import pytest
from decepticon_sandbox.kernel.base import SandboxBase
from decepticon_sandbox.kernel.daemon import DaemonSandbox
from deepagents.backends.protocol import ExecuteResponse, FileDownloadResponse, FileUploadResponse
from fastapi.testclient import TestClient

from decepticon.backends.http_transport import HTTPTransportSandbox


def test_fresh_daemon_import_refuses_any_agent_stack_dependency():
    root = Path(__file__).resolve().parents[5]
    code = """
import importlib.abc,json,os,sys
sys.path[:0]=json.loads(sys.argv[1])
class RefuseAgentStack(importlib.abc.MetaPathFinder):
    def find_spec(self, fullname, path=None, target=None):
        if fullname.split('.')[0] in {'deepagents','langchain','langchain_core','langgraph','langsmith'}:
            raise AssertionError('Execution daemon imports agent stack: '+fullname)
sys.meta_path.insert(0,RefuseAgentStack())
import decepticon_sandbox.server.app
print('lean-daemon-imported')
"""
    result = subprocess.run(
        [
            sys.executable,
            "-I",
            "-c",
            code,
            json.dumps([str(root / "packages/decepticon"), str(root / "packages/decepticon-core")]),
        ],
        text=True,
        capture_output=True,
        timeout=20,
    )
    assert result.returncode == 0, result.stderr
    assert result.stdout.strip() == "lean-daemon-imported"


@pytest.mark.skipif(os.name == "nt", reason="Execution daemon runs in the POSIX sandbox")
def test_legacy_adapter_retains_real_deep_agents_execution_record():
    class LegacySandbox(SandboxBase):
        def upload_files(self, files):
            return []

        def download_files(self, paths):
            return []

    result = LegacySandbox().execute("printf legacy-kernel")
    assert isinstance(result, ExecuteResponse)
    assert result.output == "legacy-kernel" and result.exit_code == 0


@pytest.mark.skipif(os.name == "nt", reason="Execution daemon runs in the POSIX sandbox")
def test_daemon_execute_forwards_stdin_to_subprocess():
    result = DaemonSandbox().execute("cat", stdin='{"action":"back"}')
    assert result.output == '{"action":"back"}' and result.exit_code == 0


@pytest.mark.skipif(os.name == "nt", reason="Execution daemon uses POSIX commands and paths")
def test_real_http_transport_preserves_files_and_agent_filesystem_helpers(tmp_path, monkeypatch):
    app = importlib.import_module("decepticon_sandbox.server.app")
    workspace = Path("/workspace") / f"pytest-daemon-wire-{tmp_path.name}"
    workspace.mkdir(parents=True, exist_ok=True)
    backend = DaemonSandbox(workspace_path=str(workspace))
    # This wire test owns no tmux sessions and must not reap another task's.
    monkeypatch.setattr(backend, "reap_orphaned_tmux_sessions", lambda: 0)
    monkeypatch.setattr(app, "_backend", backend)
    monkeypatch.setattr(app, "_required_token", None)
    monkeypatch.setenv("SANDBOX_TOKEN", "owned-wire-test-token")
    path = str(workspace / "roundtrip.txt")
    with TestClient(app.app, headers={"Authorization": "Bearer owned-wire-test-token"}) as client:
        transport = HTTPTransportSandbox("http://testserver")

        # Current Starlette uses httpx2. Bridge the in-process ASGI response
        # back to the agent transport's httpx types; execute real route/kernel IO.
        def bridge(request: httpx.Request) -> httpx.Response:
            response = client.request(
                request.method,
                request.url.path,
                content=request.content,
                headers=dict(request.headers),
            )
            return httpx.Response(
                response.status_code, content=response.content, headers=dict(response.headers)
            )

        transport._client = httpx.Client(
            base_url="http://testserver", transport=httpx.MockTransport(bridge)
        )
        executed = transport.execute("printf owned-kernel-wire", timeout=5)
        assert isinstance(executed, ExecuteResponse)
        assert executed.output == "owned-kernel-wire" and executed.exit_code == 0
        uploaded = transport.upload_files([(path, b"first line\nsecond line")])
        assert isinstance(uploaded[0], FileUploadResponse) and uploaded[0].error is None
        downloaded = transport.download_files([path, str(workspace / "missing")])
        assert isinstance(downloaded[0], FileDownloadResponse)
        assert downloaded[0].content == b"first line\nsecond line"
        assert downloaded[1].content is None and downloaded[1].error == "file_not_found"
        read = transport.read(path, offset=1, limit=1)
        assert read.error is None and read.file_data is not None
        assert read.file_data["content"] == "second line"
        edited = transport.edit(path, "second line", "edited line")
        assert edited.error is None
        assert Path(path).read_text() == "first line\nedited line"
        client.headers.pop("Authorization")
        assert client.post("/execute", json={"command": "printf forbidden"}).status_code == 401
        transport.close()
    shutil.rmtree(workspace, ignore_errors=True)


def test_bounded_planning_download_refuses_oversized_file_before_transfer(tmp_path, monkeypatch):
    """Exercise shipped HTTP -> daemon IO without POSIX commands or live services."""
    app_module = importlib.import_module("decepticon_sandbox.server.app")
    daemon_module = importlib.import_module("decepticon_sandbox.kernel.daemon")
    limit = 512 * 1024
    (tmp_path / "exact.json").write_bytes(b"x" * limit)
    (tmp_path / "oversized.json").write_bytes(b"x" * (limit * 4))
    read_sizes = []

    class BoundedReader:
        def __init__(self, stream):
            self.stream = stream

        def read(self, size=-1):
            read_sizes.append(size)
            assert 0 < size <= limit + 1
            return self.stream.read(size)

    class MappedFile:
        def __init__(self, path):
            self.path = tmp_path / Path(str(path)).name

        def is_dir(self):
            return self.path.is_dir()

        @contextmanager
        def open(self, mode):
            with self.path.open(mode) as stream:
                yield BoundedReader(stream)

        def read_bytes(self):
            pytest.fail("A bounded download must not materialize the complete file")

    # Only translate the daemon's POSIX-absolute fixture paths into this test's
    # native temporary directory. Real kernel open/read and HTTP serialization run.
    monkeypatch.setattr(daemon_module, "Path", MappedFile)
    backend = DaemonSandbox()
    monkeypatch.setattr(backend, "reap_orphaned_tmux_sessions", lambda: 0)
    monkeypatch.setattr(backend, "kill_all_sessions", lambda: 0)
    monkeypatch.setattr(app_module, "_get_backend", lambda: backend)
    monkeypatch.setattr(app_module, "_required_token", None)
    monkeypatch.delenv("SANDBOX_TOKEN", raising=False)
    with TestClient(app_module.app) as client:
        transport = HTTPTransportSandbox("http://testserver")

        def bridge(request):
            response = client.request(
                request.method,
                request.url.path,
                content=request.content,
                headers=dict(request.headers),
            )
            return httpx.Response(
                response.status_code, content=response.content, headers=dict(response.headers)
            )

        transport._client = httpx.Client(
            base_url="http://testserver", transport=httpx.MockTransport(bridge)
        )
        try:
            paths = ["/workspace/plan/exact.json", "/workspace/plan/oversized.json"]
            exact, oversized = transport.download_files(paths, max_bytes=limit)
            assert exact.path == paths[0] and exact.error is None
            assert exact.content == b"x" * limit
            assert oversized.path == paths[1] and oversized.error == "file_too_large"
            assert oversized.content is None
            assert read_sizes == [limit + 1, limit + 1]
            assert (
                client.post("/download_files", json={"paths": paths, "max_bytes": 0}).status_code
                == 422
            )
        finally:
            transport.close()
