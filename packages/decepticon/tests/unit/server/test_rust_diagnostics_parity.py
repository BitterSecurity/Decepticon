"""Keep ``python -m decepticon.diagnostics`` and its Rust port on the same reports.

The Rust runtime replays ``runtime/quantum-agent/fixtures/parity-units/diagnostics.json``.
To record again, run ``python -m tests.unit.server.test_rust_diagnostics_parity`` from
``packages/decepticon`` and update the Rust port until its replay passes.
"""

from __future__ import annotations

import contextlib
import io
import json
import os
import socket
import sys
import threading
from collections.abc import Iterator
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any
from unittest import mock

from decepticon import diagnostics
from decepticon.middleware.kg_internal import store
from tests.rust_fixtures import read_fixture, write_fixture

_FIXTURE = (
    Path(__file__).resolve().parents[5]
    / "runtime/quantum-agent/fixtures/parity-units/diagnostics.json"
)
_PATHS = ["/execute_tmux", "/upload_files", "/download_files"]
#: One key is needed, because without any Python assumes all of them.
_KEY = {"ANTHROPIC_API_KEY": "sk-ant-api03-" + "a1B2" * 12}
_KEYS = _KEY | {"OPENAI_API_KEY": "sk-proj-" + "a1B2" * 12}
_NEO4J = {
    "DECEPTICON_NEO4J_URI": " bolt://fixture:7687 ",
    "DECEPTICON_NEO4J_USER": "neo4j",
    "DECEPTICON_NEO4J_PASSWORD": "synthetic",
}
_SKILLOGY = {"DECEPTICON_USE_SKILLOGY": "1", "DECEPTICON_SKILLOGY_URL": "<server>//"}


def _reply(body: Any, status: int = 200, **headers: str) -> list[Any]:
    return [status, "Told", headers, body if isinstance(body, str) else json.dumps(body)]


_HEALTHY = {
    "/v1/health": _reply("fine"),
    "/healthz": _reply({"status": "ok"}),
    "/openapi.json": _reply({"paths": dict.fromkeys(_PATHS, {})}),
}


@contextlib.contextmanager
def _server(replies: dict[str, Any], seen: list[str]) -> Iterator[str]:
    class Handler(BaseHTTPRequestHandler):
        def do_GET(self) -> None:
            seen.append(self.path)
            reply = replies.get(self.path)
            if reply is None:
                self.close_connection = True
                return
            status, reason, headers, body = reply
            self.send_response(status, reason)
            for name, value in headers.items():
                self.send_header(name, value)
            self.end_headers()
            self.wfile.write(body.encode())

        def log_message(self, format: str, *args: object) -> None:
            pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    thread = threading.Thread(target=server.serve_forever, args=(0.01,), daemon=True)
    thread.start()
    try:
        yield f"http://127.0.0.1:{server.server_port}"
    finally:
        server.shutdown()
        server.server_close()
        thread.join()


def _case(name: str, graph: Any = None, **changes: Any) -> dict[str, Any]:
    """``graph`` is the node count and the last change, or the text of an error."""
    env = {**_KEY, "SANDBOX_URL": "<server>/", **changes.pop("env", {})}
    replies = changes.pop("replies", {})
    assert not changes.keys() - {"args"}
    args = changes.get("args", [])
    return {"name": name, "args": args, "env": env, "replies": replies, "graph": graph}


def _switches() -> list[dict[str, Any]]:
    cases = [
        _case(f"hitl {value!r}", env={"DECEPTICON_HITL__ENABLED": value})
        for value in ("1", "TRUE", " no ", "off", "", "0", "None")
    ]
    tokens = [_case(f"token {t!r}", env={"DECEPTICON_MCP_TOKEN": t}) for t in ("", "synthetic")]
    return cases + tokens


def _models() -> list[dict[str, Any]]:
    return [
        _case("two providers", env=_KEYS),
        _case("two providers at the high tier", env=_KEYS | {"DECEPTICON_MODEL_PROFILE": "max"}),
        _case("one role with a chain", env={"DECEPTICON_MODEL_RECON": "openai/gpt-5.5"}),
        _case("forced model", env=_KEYS | {"DECEPTICON_FORCED_MODEL": "openai/gpt-5.5"}),
    ]


def _graphs() -> list[dict[str, Any]]:
    label = ["--engagement", "acme-1.x_y"]
    return [
        _case("graph", [3, 42.9], env=_NEO4J, args=label),
        _case("empty graph", [0, 0], env=_NEO4J),
        _case("graph is down", "Couldn't connect", env=_NEO4J, args=label),
        _case("own database", [1, 1], env=_NEO4J | {"DECEPTICON_NEO4J_DATABASE": " kg "}),
        _case("blank database", [1, 1], env=_NEO4J | {"DECEPTICON_NEO4J_DATABASE": " "}),
        _case("graph without a password", env=_NEO4J | {"DECEPTICON_NEO4J_PASSWORD": " "}),
        _case("healthy", [3, 42], env=_NEO4J | _SKILLOGY),
    ]


def _skillogy() -> list[dict[str, Any]]:
    path = "/v1/health"
    replies = {
        "204": _reply("", 204),
        "503": _reply("", 503),
        "304": _reply("", 304),
        "moved": _reply("", 302, Location="/healthz"),
        "closed early": None,
    }
    cases = [
        _case(f"skillogy {name}", env=_SKILLOGY, replies={path: reply})
        for name, reply in replies.items()
    ]
    urls = {
        "skillogy is down": "http://<closed>",
        "skillogy without a scheme": "skillogy/x",
        "skillogy with another scheme": "gopher://skillogy",
    }
    for name, url in urls.items():
        cases.append(_case(name, env=_SKILLOGY | {"DECEPTICON_SKILLOGY_URL": url}))
    return cases


def _sandboxes() -> list[dict[str, Any]]:
    health, schema = "/healthz", "/openapi.json"
    replies = {
        "unhealthy": {health: _reply({"status": "bad"})},
        "unhealthy and odd paths": {health: _reply({}), schema: _reply({"paths": None})},
        "health is a list": {health: _reply([])},
        "health is not JSON": {health: _reply("ok")},
        "health fails": {health: _reply({"status": "ok"}, 500)},
        "health moved": {health: _reply("", 302, Location="/openapi.json")},
        "health closes": {health: None},
        "no paths": {schema: _reply({})},
        "one path less": {schema: _reply({"paths": dict.fromkeys(_PATHS[:2], {})})},
        "paths in a list": {schema: _reply({"paths": _PATHS})},
        "paths in a text": {schema: _reply({"paths": " ".join(_PATHS)})},
        "paths is null": {schema: _reply({"paths": None})},
        "schema is a number": {schema: _reply(7)},
        "schema is absent": {schema: _reply("", 404)},
    }
    cases = [_case(f"sandbox: {name}", replies=change) for name, change in replies.items()]
    cases.append(_case("sandbox is down", env={"SANDBOX_URL": "http://<closed>"}))
    cases.append(_case("sandbox without a scheme", env={"SANDBOX_URL": "sandbox:1"}))
    cases.append(_case("no proxies", env={"HTTP_PROXY": "http://<closed>"}))
    return cases


def _usages() -> list[dict[str, Any]]:
    arguments = (["--help"], ["--engagement"], ["--nope"], ["--engagement", "a/b"])
    arguments += (["--engagement", ""], ["--engagement", ".a"], ["--engagement", "a" * 129])
    return [_case(f"usage {' '.join(args)[:20]}", args=args) for args in arguments]


def _cases() -> list[dict[str, Any]]:
    return [*_switches(), *_models(), *_graphs(), *_skillogy(), *_sandboxes(), *_usages()]


class _Graph:
    """The two reads of the report, without a database."""

    def __init__(self, recorded: Any) -> None:
        self.recorded = recorded

    def execute_read(self, _cypher: str, *, engagement: str) -> list[dict[str, Any]]:
        if isinstance(self.recorded, str):
            raise store.KGStoreUnavailableError(self.recorded)
        return [{"nodes": self.recorded[0]}]

    def revision(self, *, engagement: str) -> str:
        return f"rev-{engagement}-{int(self.recorded[1])}"


def _sorted_slots(out: str) -> Any:
    """The report, with the slots in order: Python takes them from a set."""
    if not out.startswith("{"):
        return out
    report = json.loads(out)
    for role in report["slot_matrix"].values():
        role["resolved"].sort()
    return report


def _run(case: dict[str, Any]) -> dict[str, Any]:
    out, err, seen = io.StringIO(), io.StringIO(), []
    replies = _HEALTHY | case["replies"]
    with _server(replies, seen) as url, socket.create_server(("127.0.0.1", 0)) as bound:
        closed = f"127.0.0.1:{bound.getsockname()[1]}"
        bound.close()
        env = {"COLUMNS": "80", "HOME": "/nonexistent"}
        for name, value in case["env"].items():
            env[name] = value.replace("<server>", url).replace("<closed>", closed)
        with (
            mock.patch.dict(os.environ, env, clear=True),
            mock.patch.object(sys, "argv", ["diagnostics", *case["args"]]),
            mock.patch.object(store, "KGStore", lambda _config: _Graph(case["graph"])),
            contextlib.redirect_stdout(out),
            contextlib.redirect_stderr(err),
        ):
            code: Any = None
            try:
                diagnostics.main()
            except SystemExit as stop:
                code = stop.code
    text = out.getvalue().replace(url, "<server>").replace(closed, "<closed>")
    return {
        **case,
        "code": code,
        "out": _sorted_slots(text),
        "err": err.getvalue(),
        "requests": seen,
    }


def replay() -> dict[str, Any]:
    """The cases, whose ``slot_matrix`` is a place in ``matrices``."""
    matrices: list[Any] = []
    cases = [_run(case) for case in _cases()]
    for case in cases:
        if isinstance(case["out"], dict):
            matrix = case["out"]["slot_matrix"]
            if matrix not in matrices:
                matrices.append(matrix)
            case["out"]["slot_matrix"] = matrices.index(matrix)
    return {"healthy": _HEALTHY, "matrices": matrices, "cases": cases}


def test_rust_diagnostics_fixture_matches_python() -> None:
    assert read_fixture(_FIXTURE) == replay()


if __name__ == "__main__":
    write_fixture(_FIXTURE, replay())
