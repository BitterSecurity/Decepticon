"""Keep the engagement and Skillogy Python tools and their Rust ports on the same calls.

These tools write generated times and ids into text, or need an HTTP peer or an
archive, so ``test_rust_tool_parity`` cannot hold them. The Rust runtime replays
the ``runtime/quantum-agent/fixtures/parity-units`` files named in ``_RUNNERS``.
To record results again, run
``python -m tests.unit.tools.test_rust_engagement_parity`` from
``packages/decepticon`` and update the Rust port until its replay passes.
"""

from __future__ import annotations

import base64
import http.client
import json
import os
import re
import tempfile
import threading
import zipfile
from collections.abc import Callable
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from typing import Any
from unittest import mock

import pytest

from decepticon.middleware.skillogy import _make_find_skill_tool, _make_traverse_tool
from decepticon.skillogy.client.rest import RestSkillogyClient
from decepticon.tools.orchestration.agent_graph import AGENT_GRAPH_TOOLS
from decepticon.tools.reporting.export import export_engagement_zip, import_engagement_zip
from decepticon.tools.reporting.viewer import start_engagement_viewer, start_viewer
from tests.unit.tools.test_rust_tool_parity import _spec

_FIXTURES = Path(__file__).resolve().parents[5] / "runtime/quantum-agent/fixtures/parity-units"
_TIME = re.compile(r"\b\d{10}(\.\d+)?\b|\b\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ")
_SCOPE = ["/skills/standard/recon/", "/skills/shared/"]


def _mask_text(text: str, workspace: str) -> str:
    text = _TIME.sub("<time>", text.replace(workspace, "<workspace>"))
    return re.sub('"[0-9a-f]{8}"', '"<id>"', text)


def _mask(value: Any, workspace: str) -> Any:
    if isinstance(value, dict):
        return {_mask_text(key, workspace): _mask(item, workspace) for key, item in value.items()}
    if isinstance(value, list):
        return [_mask(item, workspace) for item in value]
    return _mask_text(value, workspace) if isinstance(value, str) else value


def _write_files(root: Path, files: dict[str, str]) -> None:
    for name, text in files.items():
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")


def _files_after(root: Path) -> dict[str, str]:
    paths = {path.relative_to(root).as_posix(): path for path in root.rglob("*") if path.is_file()}
    return {
        name: paths[name].read_bytes().decode("utf-8", errors="replace") for name in sorted(paths)
    }


def _outcome(tool: Any, args: dict[str, Any]) -> dict[str, Any]:
    try:
        return {"output": tool.invoke(args)}
    except Exception as error:  # the recorded result is the error type
        return {"raises": type(error).__name__}


def _agent_graph(case: dict[str, Any], root: Path) -> dict[str, Any]:
    tool = next(tool for tool in AGENT_GRAPH_TOOLS if tool.name == case["tool"])
    return _outcome(tool, case["args"]) | {"files_after": _files_after(root)}


def _engagement_zip(case: dict[str, Any], root: Path) -> dict[str, Any]:
    args = {key: value.replace("<workspace>", str(root)) for key, value in case["args"].items()}
    if case["tool"] == "import_engagement_zip":
        if "archive" in case:
            (root / "in.zip").write_bytes(base64.b64decode(case["archive"]))
        result = _outcome(import_engagement_zip, args)
        (root / "in.zip").unlink(missing_ok=True)
        return result | {"files_after": _files_after(root)}
    result = _outcome(export_engagement_zip, args)
    archives = sorted(root.rglob("*.zip"))
    result["archives"] = [path.relative_to(root).as_posix() for path in archives]
    if archives:
        with zipfile.ZipFile(archives[0]) as archive:
            result["entries"] = {
                info.filename: [
                    info.compress_type,
                    info.external_attr >> 16 if info.filename == "metadata.json" else None,
                    archive.read(info).decode(),
                ]
                for info in sorted(archive.infolist(), key=lambda info: info.filename)
            }
    return result


def _viewer(case: dict[str, Any], root: Path) -> dict[str, Any]:
    started = start_viewer(workspace=str(root), open_browser=False)
    connection = http.client.HTTPConnection("127.0.0.1", started["port"], timeout=10)
    path = case["path"].replace("<token>", started["token"])
    body = case.get("body", "").encode(case.get("encoding", "utf-8"))
    result: dict[str, Any]
    try:
        with mock.patch("socketserver.BaseServer.handle_error"):
            connection.request(case["method"], path, body=body)
            response = connection.getresponse()
            result = {
                "status": response.status,
                "content_type": response.getheader("Content-Type"),
                "origin": response.getheader("Access-Control-Allow-Origin"),
                "body": response.read().decode(),
            }
    except http.client.RemoteDisconnected:
        result = {"dropped": True}
    finally:
        connection.close()
    return result | {"files_after": _files_after(root)}


def _skillogy(case: dict[str, Any], root: Path) -> dict[str, Any]:
    requests: list[dict[str, Any]] = []

    class Service(BaseHTTPRequestHandler):
        def do_POST(self) -> None:
            body = self.rfile.read(int(self.headers["Content-Length"]))
            requests.append(
                {
                    "path": self.path,
                    "authorization": self.headers.get("Authorization"),
                    "body": json.loads(body),
                }
            )
            reply = case["response"]["body"].encode()
            self.send_response(case["response"]["status"])
            self.send_header("Content-Length", str(len(reply)))
            self.end_headers()
            self.wfile.write(reply)

        def log_message(self, format: str, *args: Any) -> None:
            pass

    server = HTTPServer(("127.0.0.1", 0), Service)
    client = RestSkillogyClient(
        f"http://127.0.0.1:{server.server_address[1]}/", api_key=case.get("api_key")
    )
    if case["response"] is None:
        server.server_close()
    else:
        threading.Thread(target=server.serve_forever, daemon=True).start()
    make = _make_find_skill_tool if case["tool"] == "find_skill" else _make_traverse_tool
    try:
        with mock.patch.dict(os.environ, {"NO_PROXY": "127.0.0.1", "no_proxy": "127.0.0.1"}):
            result = _outcome(make(client, _SCOPE), case["args"])
    finally:
        client.close()
        if case["response"] is not None:
            server.shutdown()
            server.server_close()
    return result | {"requests": requests}


_RUNNERS: dict[str, tuple[Callable[[dict[str, Any], Path], dict[str, Any]], list[Any]]] = {
    "agent_graph": (_agent_graph, AGENT_GRAPH_TOOLS),
    "engagement_zip": (_engagement_zip, [export_engagement_zip, import_engagement_zip]),
    "viewer": (_viewer, [start_engagement_viewer]),
    "skillogy": (_skillogy, [_make_find_skill_tool(None), _make_traverse_tool(None)]),
}


def _load(group: str) -> dict[str, Any]:
    return json.loads((_FIXTURES / f"{group}.json").read_text(encoding="utf-8"))


def _run(group: str, case: dict[str, Any], directory: Path) -> dict[str, Any]:
    root = directory / "acme"
    root.mkdir()
    _write_files(root, case.get("files", {}))
    with mock.patch.dict(os.environ, {"DECEPTICON_WORKSPACE_PATH": str(root)}):
        return _mask(_RUNNERS[group][0](case, root), str(root))


def _specs(group: str) -> dict[str, Any]:
    return {tool.name: _spec(tool) for tool in _RUNNERS[group][1]}


@pytest.mark.parametrize("group", _RUNNERS)
def test_recorded_specs_are_current(group: str) -> None:
    assert _load(group)["specs"] == _specs(group)


@pytest.mark.parametrize(
    ("group", "index"),
    [
        pytest.param(group, index, id=f"{group}: {case['name']}")
        for group in _RUNNERS
        for index, case in enumerate(_load(group)["cases"])
    ],
)
def test_python_tool_still_gives_the_recorded_result(
    group: str, index: int, tmp_path: Path
) -> None:
    case = _load(group)["cases"][index]
    assert _run(group, case, tmp_path) == case["expected"]


def _record(group: str) -> None:
    recorded = _load(group)
    recorded["specs"] = _specs(group)
    for case in recorded["cases"]:
        with tempfile.TemporaryDirectory() as directory:
            case["expected"] = _run(group, case, Path(directory))
    (_FIXTURES / f"{group}.json").write_text(
        json.dumps(recorded, indent=1, ensure_ascii=False) + "\n", encoding="utf-8"
    )


if __name__ == "__main__":
    for name in _RUNNERS:
        _record(name)
