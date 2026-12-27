"""Keep the Python Skillogy builder and service and their Rust ports on the same calls.

The Rust runtime replays ``runtime/quantum-agent/fixtures/parity-units/skillogy_*.json``.
To record results again, run ``python -m tests.unit.skillogy.test_rust_skillogy_parity``
from ``packages/decepticon`` and update the Rust port until its replay passes.
"""

from __future__ import annotations

import contextlib
import io
import json
import os
import sys
import tempfile
import threading
from collections.abc import Callable, Iterator
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from types import ModuleType, SimpleNamespace
from typing import Any
from unittest import mock

import pytest
from fastapi.testclient import TestClient
from langchain_core.messages import SystemMessage

from decepticon.middleware import skillogy
from decepticon.middleware.skills import SkillsMiddleware
from decepticon.skillogy import embed_ingest, embeddings
from decepticon.skillogy.builder import cli, seeds
from decepticon.skillogy.builder.emit import emit_cypher
from decepticon.skillogy.builder.seeds_to_graph import emit_all_seed_records
from decepticon.skillogy.catalog_sync import CatalogRelease, reconcile_bundled_catalog
from decepticon.skillogy.client.rest import RestSkillogyClient
from decepticon.skillogy.server.app import build_app
from decepticon.skillogy.server.neo4j_backend import Neo4jBackend

_RUST = Path(__file__).resolve().parents[5] / "runtime/quantum-agent"
_SCOPE = ["/skills/standard/recon/", "/skills/shared/"]
_FIXTURES = _RUST / "fixtures/parity-units"


def _without_seeds(dump: str) -> str:
    """Drop the statements that every dump has, to keep the recorded file small."""
    seeded = set(emit_cypher(*emit_all_seed_records()).split(";\n")[1:])
    return ";\n".join(part for part in dump.split(";\n") if part not in seeded)


def _builder(case: dict[str, Any], root: Path) -> dict[str, Any]:
    argv = [item.replace("<workspace>", str(root)) for item in case["argv"]]
    stdout, stderr = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
        try:
            result: dict[str, Any] = {"exit": int(cli.main(argv))}
        except SystemExit as error:  # argparse; its usage text names the Python module
            return {"exit": error.code}
        except json.JSONDecodeError:
            return {"raises": "JSONDecodeError"}
        except Exception as error:  # the recorded result is the error
            message = str(error).replace(str(root), "<workspace>")
            return {"raises": type(error).__name__, "message": message}
    out = root / "out.cypher"
    return result | {
        "stdout": stdout.getvalue().replace(str(root), "<workspace>"),
        "stderr": stderr.getvalue().replace(str(root), "<workspace>"),
        "cypher": _without_seeds(out.read_text(encoding="utf-8")) if out.exists() else None,
    }


def _seeds(case: dict[str, Any], root: Path) -> dict[str, Any]:
    names = {"phases": "PHASES_YAML", "asset_types": "ASSET_TYPES_YAML", "mocs": "MOC_YAML"}
    path = root / "seed.yaml"
    path.write_text(case["yaml"], encoding="utf-8")
    try:
        with mock.patch.object(seeds, names[case["file"]], path):
            loaded = getattr(seeds, f"load_{case['file']}")()
    except Exception as error:  # the recorded result is the error
        return {"raises": type(error).__name__, "message": str(error).replace(str(path), "seed")}
    return {"names": [entry.name for entry in loaded]}


class _Neo4jError(Exception):
    pass


class _ClientError(_Neo4jError):
    pass


@contextlib.contextmanager
def _neo4j_stub() -> Iterator[None]:
    """Stand in for the parts of the optional driver that the backend imports.

    ``mock.patch.dict(sys.modules)`` would also drop modules that a case is the
    first to import, and later tests would then see two copies of them.
    """
    neo4j, exceptions = ModuleType("neo4j"), ModuleType("neo4j.exceptions")
    neo4j.Query = lambda text, timeout: SimpleNamespace(text=text, timeout=timeout)  # type: ignore[attr-defined]
    exceptions.Neo4jError = _Neo4jError  # type: ignore[attr-defined]
    exceptions.ClientError = _ClientError  # type: ignore[attr-defined]
    stubs = {"neo4j": neo4j, "neo4j.exceptions": exceptions}
    present = {name: sys.modules[name] for name in stubs if name in sys.modules}
    sys.modules.update(stubs)
    try:
        yield
    finally:
        for name in stubs:
            del sys.modules[name]
        sys.modules.update(present)


class _Rows(list[dict[str, Any]]):
    def single(self) -> dict[str, Any] | None:
        return self[0] if self else None

    def consume(self) -> None:
        pass


class _Graph:
    """A driver that answers with scripted rows and records each statement."""

    def __init__(self, script: list[Any]) -> None:
        self.script = list(script)
        self.log: list[Any] = []
        self.mode = "WRITE"

    @contextlib.contextmanager
    def session(self, *, database: str, default_access_mode: str = "WRITE") -> Iterator[_Graph]:
        assert database == "neo4j"
        self.mode = default_access_mode
        yield self

    def run(self, query: Any, parameters: dict[str, Any] | None = None, **named: Any) -> _Rows:
        entry = {
            "cypher": getattr(query, "text", query),
            "params": (parameters or {}) | named,
            "access": self.mode,
            "timeout": getattr(query, "timeout", None),
        }
        self.log.append(entry)
        reply = self.script.pop(0)
        if isinstance(reply, list):
            return _Rows(reply)
        kinds = {"client": _ClientError, "server": _Neo4jError, "driver": OSError}
        raise kinds[reply["error"]](reply["message"])

    @contextlib.contextmanager
    def begin_transaction(self, *, timeout: int) -> Iterator[_Graph]:
        self.log.append({"begin": timeout})
        self.mode = "TRANSACTION"
        try:
            yield self
        except Exception:
            self.rollback()
            raise

    def commit(self) -> None:
        self.log.append("commit")

    def rollback(self) -> None:
        self.log.append("rollback")


def _backend(case: dict[str, Any]) -> tuple[Neo4jBackend, _Graph]:
    graph = _Graph(case.get("graph", []))
    backend = Neo4jBackend.__new__(Neo4jBackend)
    backend._driver = graph
    backend._database = "neo4j"
    backend._max_rows = 200
    backend._fulltext_ready = case.get("fulltext_ready", False)
    if case.get("vector_ready_dim"):
        backend.mark_vector_ready(case["vector_ready_dim"])
    return backend, graph


@contextlib.contextmanager
def _proxy(case: dict[str, Any], root: Path) -> Iterator[dict[str, Any]]:
    """Run a case with its environment and a loopback embedding proxy."""
    replies, seen = list(case.get("proxy", [])), []

    class Proxy(BaseHTTPRequestHandler):
        def do_POST(self) -> None:
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            authorization = self.headers["Authorization"]
            seen.append({"path": self.path, "authorization": authorization, "body": body})
            reply = replies.pop(0)
            text = reply["body"].encode()
            self.send_response(reply["status"])
            if "retry_after" in reply:
                self.send_header("Retry-After", reply["retry_after"])
            self.send_header("Content-Length", str(len(text)))
            self.end_headers()
            self.wfile.write(text)

        def log_message(self, format: str, *args: Any) -> None:
            pass

    server = HTTPServer(("127.0.0.1", 0), Proxy)
    threading.Thread(target=server.serve_forever, args=(0.01,), daemon=True).start()
    ours = ("DECEPTICON_SKILLOGY_", "DECEPTICON_LLM__PROXY_", "SKILLOGY_")
    environment = {key: value for key, value in os.environ.items() if not key.startswith(ours)}
    environment |= {"NO_PROXY": "127.0.0.1", "no_proxy": "127.0.0.1"}
    environment["DECEPTICON_SKILLOGY_EMBED_CACHE"] = str(root / "cache")
    url = f"http://127.0.0.1:{server.server_address[1]}"
    for key, value in case.get("env", {}).items():
        environment[key] = value.replace("<proxy>", url)
    pauses: list[float] = []
    result: dict[str, Any] = {}
    try:
        with (
            mock.patch.dict(os.environ, environment, clear=True),
            _neo4j_stub(),
            mock.patch.object(embeddings.time, "sleep", pauses.append),
        ):
            yield result
    finally:
        server.shutdown()
        server.server_close()
    cache = sorted((root / "cache").glob("*")) if (root / "cache").exists() else []
    result["proxy_requests"] = seen
    result["pauses"] = pauses
    result["cache"] = {path.name: path.read_text(encoding="utf-8") for path in cache}


def _service(case: dict[str, Any], root: Path) -> dict[str, Any]:
    backend, graph = _backend(case)
    request = case["request"]
    with _proxy(case, root) as result:
        app = build_app(backend, api_key=case.get("api_key"))
        with TestClient(app, raise_server_exceptions=False) as client:
            response = client.request(
                request["method"],
                request["path"],
                content=request.get("body", "").encode(request.get("encoding", "utf-8")),
                headers=request.get("headers", {"Content-Type": "application/json"}),
            )
    return result | {
        "status": response.status_code,
        "content_type": response.headers["content-type"],
        "allow": response.headers.get("allow"),
        "body": response.text,
        "statements": graph.log,
    }


def _reconcile(backend: Neo4jBackend, case: dict[str, Any]) -> Any:
    return reconcile_bundled_catalog(backend, CatalogRelease.from_cypher(case["text"]))


_OPERATIONS: dict[str, Callable[[Neo4jBackend, dict[str, Any]], Any]] = {
    "ensure_vector_index": lambda backend, case: backend.ensure_vector_index(case["dim"]),
    "ensure_fulltext_index": lambda backend, _: backend.ensure_fulltext_index(),
    "ingest": lambda backend, _: embed_ingest.ingest_embeddings(backend),
    "reconcile": _reconcile,
}


def _backend_call(case: dict[str, Any], root: Path) -> dict[str, Any]:
    backend, graph = _backend(case)
    with _proxy(case, root) as result:
        try:
            result["result"] = _OPERATIONS[case["operation"]](backend, case)
        except Exception as error:  # the recorded result is the error message
            result["error"] = str(error)
    return result | {
        "statements": graph.log,
        "fulltext_ready": backend._fulltext_ready,
        "vector_ready_dim": getattr(backend, "_vector_ready_dim", None) or 0,
    }


def _embeddings(case: dict[str, Any], root: Path) -> dict[str, Any]:
    with _proxy(case, root) as result:
        result["available"] = embeddings.available()
        result["dimension"] = embeddings.embed_dim()
        if case["operation"] == "query":
            result["vectors"] = [embeddings.embed_text(text) for text in case["texts"]]
        else:
            result["vectors"] = embeddings.embed_batch(case["texts"])
    return result


def _load_skill(case: dict[str, Any], root: Path) -> dict[str, Any]:
    replies, seen = list(case["replies"]), []

    class Service(BaseHTTPRequestHandler):
        def do_POST(self) -> None:
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            seen.append({"path": self.path, "body": body})
            reply = replies.pop(0)
            text = reply["body"].encode()
            self.send_response(reply["status"])
            self.send_header("Content-Length", str(len(text)))
            self.end_headers()
            self.wfile.write(text)

        def log_message(self, format: str, *args: Any) -> None:
            pass

    server = HTTPServer(("127.0.0.1", 0), Service)
    threading.Thread(target=server.serve_forever, args=(0.01,), daemon=True).start()
    client = RestSkillogyClient(f"http://127.0.0.1:{server.server_address[1]}")
    try:
        with mock.patch.dict(os.environ, {"NO_PROXY": "127.0.0.1", "no_proxy": "127.0.0.1"}):
            tool = skillogy._make_load_skill_tool(client, _SCOPE)
            output = tool.invoke({"name_or_path": case["target"]})
    finally:
        client.close()
        server.shutdown()
        server.server_close()
    return {"output": output, "requests": seen}


def _prompt(case: dict[str, Any], _root: Path) -> dict[str, Any]:
    """The middleware that the agent factory installs for a role."""

    class Request:
        system_message = SystemMessage(content=case["system"]) if case["system"] else None

        def override(self, *, system_message: SystemMessage) -> SystemMessage:
            return system_message

    with mock.patch.dict(os.environ, {"DECEPTICON_USE_SKILLOGY": "1"}):
        stack = skillogy.maybe_install_skillogy(
            [_SkillFiles.__new__(_SkillFiles)], role=case["role"], skill_sources=case["sources"]
        )
    return {
        "tools": [tool.name for tool in stack[0].tools],
        "system": stack[0]._inject(Request()).content,
    }


class _SkillFiles(SkillsMiddleware):
    """Marks the slot that the factory replaces."""


def _switch(case: dict[str, Any], _root: Path) -> dict[str, Any]:
    names = ("DECEPTICON_USE_SKILLOGY", "DECEPTICON_SKILL_BACKEND")
    environment = {key: value for key, value in os.environ.items() if key not in names}
    with mock.patch.dict(os.environ, environment | case["env"], clear=True):
        return {"enabled": skillogy._is_enabled()}


def _json(case: dict[str, Any], _root: Path) -> dict[str, Any]:
    """The text of a decode error, which the service gives to its callers."""
    try:
        json.loads(case["text"])
    except json.JSONDecodeError as error:
        return {"error": str(error)}
    raise AssertionError("the text must be invalid")


_RUNNERS: dict[str, Callable[[dict[str, Any], Path], dict[str, Any]]] = {
    "builder": _builder,
    "seeds": _seeds,
    "service": _service,
    "backend": _backend_call,
    "embeddings": _embeddings,
    "load_skill": _load_skill,
    "prompt": _prompt,
    "switch": _switch,
    "json": _json,
}


def _load(group: str) -> dict[str, Any]:
    return json.loads((_FIXTURES / f"skillogy_{group}.json").read_text(encoding="utf-8"))


def _run(group: str, case: dict[str, Any], root: Path) -> dict[str, Any]:
    for name, text in case.get("files", {}).items():
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(text.encode())
    return _RUNNERS[group](case, root)


@pytest.mark.parametrize(
    ("group", "index"),
    [
        pytest.param(group, index, id=f"{group}: {case['name']}")
        for group in _RUNNERS
        for index, case in enumerate(_load(group)["cases"])
    ],
)
def test_python_still_gives_the_recorded_result(group: str, index: int, tmp_path: Path) -> None:
    case = _load(group)["cases"][index]
    assert _run(group, case, tmp_path) == case["expected"]


def test_rust_service_has_the_current_openapi_schema() -> None:
    schema = _RUST / "src/skillogy/service/openapi.json"
    app = build_app(Neo4jBackend.__new__(Neo4jBackend))
    assert json.loads(schema.read_text(encoding="utf-8")) == app.openapi()


def _load_skill_spec() -> dict[str, Any]:
    tool = skillogy._make_load_skill_tool(None)
    schema = tool.tool_call_schema.model_json_schema()
    for value in schema["properties"].values():
        value.pop("title", None)
    return {
        "load_skill": {
            "description": tool.description,
            "properties": schema["properties"],
            "required": schema["required"],
        }
    }


def test_rust_load_skill_has_the_current_spec() -> None:
    assert _load("load_skill")["specs"] == _load_skill_spec()


def _record(group: str) -> None:
    recorded = _load(group)
    if group == "load_skill":
        recorded["specs"] = _load_skill_spec()
    for case in recorded["cases"]:
        with tempfile.TemporaryDirectory() as directory:
            case["expected"] = _run(group, case, Path(directory))
    (_FIXTURES / f"skillogy_{group}.json").write_text(
        json.dumps(recorded, indent=1, ensure_ascii=False) + "\n", encoding="utf-8"
    )


if __name__ == "__main__":
    for name in _RUNNERS:
        _record(name)
