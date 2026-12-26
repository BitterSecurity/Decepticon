"""Keep the Python recon tools and their Rust ports on the same recorded calls.

``runtime/quantum-agent/fixtures/parity-units/recon_*.json`` holds calls whose
HTTP, DNS, ports, environment and clock are part of the case, with the results
and the requests Python gave. The Rust runtime replays the same files. To
re-record, run ``python -m tests.unit.tools.test_rust_recon_parity
recon_<name>.json`` from ``packages/decepticon``.
"""

from __future__ import annotations

import asyncio
import datetime
import json
import re
import socket
import subprocess
import sys
import tempfile
from collections.abc import Callable
from pathlib import Path
from typing import Any
from urllib.parse import urljoin, urlsplit

import httpx
import pytest

from decepticon.tools.references.cve_poc_index import lookup_poc
from decepticon.tools.research import (
    ai_surface,
    exploit_intel,
    secret_validation,
    subdomain_takeover,
)
from decepticon.tools.research._roe_gate import load_roe_rules
from decepticon_core.types.kg import Edge, EdgeKind, KnowledgeGraph, Node, NodeKind
from decepticon_core.types.roe import MachineEnforcement, evaluate_target
from tests.unit.tools.test_rust_tool_parity import _spec, _tools

_FIXTURES = Path(__file__).resolve().parents[5] / "runtime/quantum-agent/fixtures/parity-units"
_FILES = sorted(_FIXTURES.glob("recon_*.json"))
#: Fake tokens that a secret scanner takes for real ones, so the recorded files
#: hold a placeholder instead. ``recon_replay.rs`` has the same list.
_FAKES = {
    "<fake-digitalocean-token>": "dop_" + "v1_" + "d0" * 32,
    "<fake-stripe-test-key>": "sk_" + "test_" + "4e" * 12,
}
_NOW = datetime.datetime(2026, 1, 2, 3, 4, 5, tzinfo=datetime.timezone.utc)
_ENV = (
    "DECEPTICON_PLAN_DIR",
    "DECEPTICON_PROBE_VERIFY_TLS",
    "DECEPTICON_OSINT_SCOPE",
    "DECEPTICON_OSINT_CATALOG",
    "SHODAN_API_KEY",
    "CENSYS_API_ID",
    "CENSYS_API_SECRET",
    "ZOOMEYE_API_KEY",
)
_CLIENT_HEADERS = {"host", "accept-encoding", "connection", "content-length"}
_REAL_CLIENT = httpx.AsyncClient
_REAL_RUN = subprocess.run


def _load(path: Path) -> dict[str, Any]:
    text = path.read_text(encoding="utf-8")
    for placeholder, token in _FAKES.items():
        text = text.replace(placeholder, token)
    return json.loads(text)


def _write_files(root: Path, files: dict[str, str | None]) -> None:
    for name, text in files.items():
        path = root / name
        if text is None:
            path.unlink()
            continue
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")


def _git(root: Path, *args: str) -> None:
    identity = ["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"]
    _REAL_RUN(["git", *identity, *args], cwd=root, check=True, capture_output=True)


def _write_history(root: Path, history: dict[str, Any]) -> None:
    _git(root, "init", "-q", "-b", "main")
    _write_files(root, history["base"])
    _git(root, "add", "-A")
    _git(root, "commit", "-q", "-m", "base")
    _git(root, "checkout", "-q", "-b", "change")
    _write_files(root, history["head"])
    _git(root, "add", "-A")
    _git(root, "commit", "-q", "--allow-empty", "-m", "head")


def _client_class(case: dict[str, Any], sent: list[dict[str, Any]]) -> type[httpx.AsyncClient]:
    """An ``httpx.AsyncClient`` that answers from the case and records requests."""

    class _Client(_REAL_CLIENT):
        def __init__(self, **options: Any) -> None:
            options.pop("verify", None)
            super().__init__(**options, transport=httpx.MockTransport(self._answer))

        async def _answer(self, request: httpx.Request) -> httpx.Response:
            sent_headers = {
                name: value
                for name, value in request.headers.items()
                if name not in _CLIENT_HEADERS
                and (name, value) != ("accept", "*/*")
                and not value.startswith("python-httpx/")
            }
            timeout = request.extensions["timeout"]
            sent.append(
                {
                    "method": request.method,
                    "url": str(request.url),
                    "headers": dict(sorted(sent_headers.items())),
                    "follow_redirects": self.follow_redirects,
                    "connect_timeout": timeout["connect"],
                    "read_timeout": timeout["read"],
                }
            )
            recorded = case.get("http", {}).get(f"{request.method} {request.url}")
            if recorded is None:
                raise httpx.ConnectError("All connection attempts failed", request=request)
            if "error" in recorded:
                raise getattr(httpx, recorded["error"])(recorded["message"], request=request)
            body = recorded.get("body", "")
            content = (
                recorded["body_latin1"].encode("latin-1")
                if "body_latin1" in recorded
                else (body if isinstance(body, str) else json.dumps(body)).encode()
            )
            char, count = recorded.get("pad", ["", 0])
            content = char.encode() * count + content
            headers = [
                (name.encode(), value.encode())
                for name, value in recorded.get("headers", {}).items()
            ]
            response = httpx.Response(recorded.get("status", 200), headers=headers, content=content)
            response.headers.pop("content-length", None)  # added by httpx, not by the case
            return response

    return _Client


class _Clock(datetime.datetime):
    @classmethod
    def now(cls, tz: datetime.tzinfo | None = None) -> datetime.datetime:  # type: ignore[override]
        return _NOW


def _fake_dig(case: dict[str, Any]) -> Callable[..., Any]:
    def run(command: list[str], **options: Any) -> Any:
        if command[0] != "dig":
            return _REAL_RUN(command, **options)
        output = case.get("dig", {}).get(command[-1], "")
        if output is None:
            raise FileNotFoundError("dig")
        return subprocess.CompletedProcess(command, 0, output, "")

    return run


def _patch(monkeypatch: pytest.MonkeyPatch, case: dict[str, Any], workspace: Path) -> list[Any]:
    sent: list[dict[str, Any]] = []
    for name in _ENV:
        monkeypatch.delenv(name, raising=False)
    monkeypatch.setenv("DECEPTICON_WORKSPACE_PATH", str(workspace))
    for name, value in case.get("env", {}).items():
        monkeypatch.setenv(name, value.replace("<workspace>", str(workspace)))

    def getaddrinfo(name: str, _port: object) -> list[object]:
        if name in case.get("resolves", []):
            return []
        raise socket.gaierror

    async def connects(_host: str, port: int) -> bool:
        return port in case.get("open_ports", [])

    async def lookup_cves(cve_ids: list[str]) -> list[object]:
        sent.extend({"method": "cve", "url": cve_id} for cve_id in cve_ids)
        raise httpx.ConnectError("offline")

    monkeypatch.setattr(exploit_intel, "lookup_cves", lookup_cves)
    monkeypatch.setattr(
        exploit_intel,
        "lookup_poc",
        lambda cve_id: lookup_poc(cve_id, root=workspace / "references"),
    )
    monkeypatch.setattr(httpx, "AsyncClient", _client_class(case, sent))
    monkeypatch.setattr(secret_validation.datetime, "datetime", _Clock)
    monkeypatch.setattr(subprocess, "run", _fake_dig(case))
    monkeypatch.setattr(ai_surface, "_tcp_connect", connects)
    fake_socket = type(sys)("socket")
    fake_socket.__dict__.update(
        getaddrinfo=getaddrinfo,
        gaierror=socket.gaierror,
        getfqdn=lambda name: case.get("full_names", {}).get(name, name),
    )
    monkeypatch.setattr(subdomain_takeover, "socket", fake_socket)
    return sent


def _graph(recorded: dict[str, Any] | None) -> KnowledgeGraph:
    graph = KnowledgeGraph()
    for node in (recorded or {}).get("nodes", []):
        props = {key: value for key, value in node["props"].items() if key != "key"}
        graph.upsert_node(
            Node.make(NodeKind(node["kind"]), node["label"], key=node["props"]["key"], **props)
        )
    for edge in (recorded or {}).get("edges", []):
        graph.upsert_edge(
            Edge.make(edge["src"], edge["dst"], EdgeKind(edge["kind"]), weight=edge["weight"])
        )
    return graph


def _dump_graph(graph: KnowledgeGraph) -> dict[str, Any]:
    return {
        "nodes": [
            {"id": node.id, "kind": node.kind.value, "label": node.label, "props": node.props}
            for node in graph.nodes.values()
        ],
        "edges": [
            {
                "id": edge.id,
                "src": edge.src,
                "dst": edge.dst,
                "kind": edge.kind.value,
                "weight": edge.weight,
            }
            for edge in graph.edges.values()
        ],
    }


def _sort_sets(value: Any) -> Any:
    """``suggested_tests`` comes from an unordered set."""
    if isinstance(value, dict):
        return {
            key: sorted(child) if key == "suggested_tests" else _sort_sets(child)
            for key, child in value.items()
        }
    return [_sort_sets(child) for child in value] if isinstance(value, list) else value


def _run(
    tool: Any, case: dict[str, Any], workspace: Path, monkeypatch: pytest.MonkeyPatch
) -> dict[str, Any]:
    _write_files(workspace, case.get("files", {}))
    if "git" in case:
        _write_history(workspace, case["git"])
    sent = _patch(monkeypatch, case, workspace)
    saved: list[KnowledgeGraph] = []
    monkeypatch.setattr(secret_validation, "_load", lambda: (_graph(case.get("graph")), None))
    monkeypatch.setattr(secret_validation, "_save", saved.append)
    actual: dict[str, Any] = {}
    try:
        call = (
            tool.ainvoke(case["args"])
            if tool.coroutine
            else asyncio.to_thread(tool.invoke, case["args"])
        )
        actual["expected"] = {"output": _sort_sets(json.loads(asyncio.run(call)))}
    except Exception as error:  # the recorded result is the error type
        actual["expected"] = {"raises": type(error).__name__}
    if sent:
        actual["requests"] = sorted(sent, key=lambda request: (request["url"], request["method"]))
    if saved:
        actual["graph_after"] = _dump_graph(saved[0])
    return actual


def _evaluate(document: Any, target: str) -> list[Any]:
    with tempfile.TemporaryDirectory() as plan:
        text = document if isinstance(document, str) else json.dumps(document)
        (Path(plan) / "roe.json").write_text(text, encoding="utf-8")
        with pytest.MonkeyPatch.context() as patch:
            patch.setenv("DECEPTICON_PLAN_DIR", plan)
            rules: MachineEnforcement = load_roe_rules()
    decision = evaluate_target(target, rules)
    return [decision.allow, decision.reason_code, decision.reason_detail]


def _caught(function: Callable[..., Any]) -> Callable[..., Any]:
    def call(*args: Any) -> Any:
        try:
            return function(*args)
        except Exception as error:
            return {"raises": type(error).__name__, "message": str(error)}

    return call


def _search(pattern: str, text: str) -> list[int] | None:
    match = re.search(pattern, text)
    return list(match.span()) if match else None


_UNITS: dict[str, Callable[..., Any]] = {
    "evaluate_target": _evaluate,
    "hostname": lambda url: urlsplit(url).hostname or "",
    "url_join": urljoin,
    "httpx_url": lambda url: str(httpx.URL(url)),
    "json_loads": json.loads,
    "search": _search,
    "split_lines": str.splitlines,
}


def _run_unit(name: str, args: list[Any]) -> Any:
    return _caught(_UNITS[name])(*args)


def _case_ids() -> list[Any]:
    return [
        pytest.param(path, index, id=f"{path.stem}: {case['tool']}: {case['name']}")
        for path in _FILES
        for index, case in enumerate(_load(path).get("cases", []))
    ]


def _unit_ids() -> list[Any]:
    return [
        pytest.param(path, name, id=f"{path.stem}: {name}")
        for path in _FILES
        for name in _load(path).get("units", {})
    ]


@pytest.mark.parametrize("path", _FILES, ids=lambda path: path.stem)
def test_recorded_specs_are_current(path: Path) -> None:
    recorded = _load(path)
    if "cases" in recorded:
        tools = _tools(recorded)
        assert recorded["specs"] == {name: _spec(tool) for name, tool in tools.items()}


@pytest.mark.parametrize(("path", "index"), _case_ids())
def test_python_tool_still_gives_the_recorded_result(
    path: Path, index: int, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    recorded = _load(path)
    case = recorded["cases"][index]
    actual = _run(_tools(recorded)[case["tool"]], case, tmp_path, monkeypatch)
    results = ("expected", "requests", "graph_after")
    assert actual == {key: case[key] for key in results if key in case}


@pytest.mark.parametrize(("path", "name"), _unit_ids())
def test_python_function_still_gives_the_recorded_result(path: Path, name: str) -> None:
    for call in _load(path)["units"][name]:
        assert _run_unit(name, call["args"]) == call["expected"], call["args"]


def _record(path: Path) -> None:
    recorded = _load(path)
    for name, calls in recorded.get("units", {}).items():
        for call in calls:
            call["expected"] = _run_unit(name, call["args"])
    if "cases" in recorded:
        tools = _tools(recorded)
        for case in recorded["cases"]:
            for stale in ("expected", "requests", "graph_after"):
                case.pop(stale, None)
            with tempfile.TemporaryDirectory() as root, pytest.MonkeyPatch.context() as patch:
                case.update(_run(tools[case["tool"]], case, Path(root), patch))
        recorded["specs"] = {name: _spec(tool) for name, tool in tools.items()}
    text = json.dumps(recorded, indent=1, ensure_ascii=False) + "\n"
    for placeholder, token in _FAKES.items():
        text = text.replace(token, placeholder)
    path.write_text(text, encoding="utf-8")


if __name__ == "__main__":
    for file_name in sys.argv[1:]:
        _record(_FIXTURES / file_name)
