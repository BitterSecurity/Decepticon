"""Keep ``decepticon.llm`` and its Rust port on the same recorded results.

``runtime/quantum-agent/fixtures/parity-units/llm_*.json`` holds inputs with
what Python made of them: the exact requests a model client sends to a loopback
server, error messages, settings, and the output of ``decepticon-cli auth``.
The Rust runtime replays the same files. To re-record, run
``python -m tests.unit.llm.test_rust_llm_parity`` from ``packages/decepticon``.
"""

from __future__ import annotations

import contextlib
import copy
import io
import json
import logging
import os
import re
import sys
import tempfile
import threading
from collections.abc import Callable, Iterator
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any
from unittest import mock

import httpx
import pytest
from langchain_core.messages import (
    AIMessage,
    BaseMessage,
    HumanMessage,
    SystemMessage,
    ToolMessage,
)

from decepticon.cli import auth as auth_cli
from decepticon.llm import factory
from decepticon.llm.preflight import ModelPreflightError, require_callable_model_route
from decepticon_core.types.llm import LLMModelMapping, ProxyConfig
from tests.rust_fixtures import read_fixture, write_fixture

_FIXTURES = Path(__file__).resolve().parents[5] / "runtime/quantum-agent/fixtures/parity-units"
_PROXY_KEY = "local-parity-key"
#: Headers of the HTTP client itself, which are not part of the contract.
_CLIENT_HEADERS = re.compile(
    r"host|connection|content-length|accept-encoding|user-agent|x-stainless-.*"
)
_MESSAGES: dict[str, type[BaseMessage]] = {
    "ai": AIMessage,
    "human": HumanMessage,
    "system": SystemMessage,
    "tool": ToolMessage,
}
_TOOL = {
    "type": "function",
    "function": {
        "name": "scan",
        "description": "Scan a host",
        "parameters": {
            "type": "object",
            "properties": {"host": {"type": "string"}},
            "required": ["host"],
        },
    },
}


@contextlib.contextmanager
def _environment(env: dict[str, str]) -> Iterator[None]:
    """Only ``env``, so that nothing of the host takes part."""
    with mock.patch.dict(os.environ, {"COLUMNS": "80", **env}, clear=True):
        yield


@contextlib.contextmanager
def _server(replies: list[dict[str, Any]], seen: list[dict[str, Any]]) -> Iterator[int]:
    """Gives ``replies`` in turn, the last one for good, and notes the requests."""

    class Handler(BaseHTTPRequestHandler):
        def _answer(self) -> None:
            data = self.rfile.read(int(self.headers.get("Content-Length") or 0))
            headers = {
                name.lower(): value
                for name, value in self.headers.items()
                if not _CLIENT_HEADERS.fullmatch(name.lower())
            }
            seen.append(
                {
                    "path": self.path,
                    "headers": dict(sorted(headers.items())),
                    "body": json.loads(data) if data else None,
                }
            )
            reply = replies[min(len(seen), len(replies)) - 1]
            if "events" in reply:
                kind = "text/event-stream"
                parts = [json.dumps(event) for event in reply["events"]] + ["[DONE]"]
                text = "".join(f"data: {part}\n\n" for part in parts)
            else:
                kind = "application/json"
                text = reply["text"] if "text" in reply else json.dumps(reply["json"])
            body = text.encode()
            self.send_response(reply.get("status", 200))
            self.send_header("Content-Type", kind)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        do_GET = do_POST = _answer

        def log_message(self, format: str, *args: object) -> None:
            pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    thread = threading.Thread(target=server.serve_forever, args=(0.01,), daemon=True)
    thread.start()
    try:
        yield server.server_port
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=5)


def _message(recorded: dict[str, Any]) -> BaseMessage:
    fields = copy.deepcopy(recorded)
    return _MESSAGES[fields.pop("type")](**fields)


def _request(case: dict[str, Any]) -> dict[str, Any]:
    """The requests a factory model sends for ``case``, and its answer."""
    seen: list[dict[str, Any]] = []
    env = {"LMSTUDIO_API_BASE": "http://127.0.0.1:9/v1", **case.get("env", {})}
    with _server(case["replies"], seen) as port, _environment(env):
        proxy = ProxyConfig(url=f"http://127.0.0.1:{port}", api_key=_PROXY_KEY, max_retries=0)
        models = factory.LLMFactory(proxy, mapping=LLMModelMapping())
        model: Any = models._create_chat_model(case["model"], case.get("temperature", 0.4))
        if case.get("tools"):
            model = model.bind_tools([_TOOL])
        messages = [_message(message) for message in case["messages"]]
        answer = model.invoke(messages, **case.get("kwargs", {}))
    kept = {
        name: value
        for name, value in answer.additional_kwargs.items()
        if name in {"reasoning_content", "thinking_blocks"}
    }
    return {
        "requests": seen,
        "answer": {
            "content": answer.content,
            "tool_calls": [[call["name"], call["args"], call["id"]] for call in answer.tool_calls],
            "kept": kept,
            "usage": (answer.usage_metadata or {}).get("total_tokens"),
        },
    }


def _family(case: dict[str, Any]) -> dict[str, Any]:
    model = case["model"]
    with _environment({}):
        models = factory.LLMFactory(
            ProxyConfig(url="http://127.0.0.1:9", api_key=_PROXY_KEY), mapping=LLMModelMapping()
        )
        client: Any = models._create_chat_model(model, 0.4)
    return {
        "drops_temperature": factory._model_drops_temperature(model),
        "responses_api": bool(client.use_responses_api),
        "disabled": sorted(client.disabled_params or {}),
        "buffers_tools": client.disable_streaming == "tool_calling",
        "class": type(client).__name__,
    }


def _raised(call: Callable[[], Any]) -> Any:
    try:
        return {"value": call()}
    except (ValueError, ModelPreflightError) as error:
        return {"error": type(error).__name__, "message": str(error)}


def _setting(case: dict[str, Any]) -> Any:
    read = {
        "DECEPTICON_LLM_EXTRA_HEADERS": factory._resolve_extra_headers,
        "DECEPTICON_LLM_DISABLE_STREAMING": factory._resolve_disable_streaming,
    }[case["name"]]
    with _environment({case["name"]: case["raw"]}):
        return _raised(read)


def _provider_error(case: dict[str, Any]) -> dict[str, Any]:
    builtin = {
        "ConnectError": httpx.ConnectError,
        "ReadTimeout": httpx.ReadTimeout,
        "LLMTimeoutError": factory.LLMTimeoutError,
    }
    error = builtin.get(case["class"], type(case["class"], (Exception,), {}))(case["message"])
    if case.get("status") is not None:
        error.status_code = case["status"]
    advice = None
    try:
        factory._reraise_with_actionable_message(error, case["model"])
    except RuntimeError as raised:
        advice = str(raised)
    return {"class": factory._classify_provider_error(error), "advice": advice}


def _served(case: dict[str, Any]) -> list[str]:
    lines: list[str] = []
    answer = AIMessage(content="ok", response_metadata=case["metadata"])
    with mock.patch.object(factory.log, "info", lambda text, *args: lines.append(text % args)):
        factory._log_served_model(case["requested"], answer)
    return lines


def _write_files(root: Path, files: dict[str, Any]) -> None:
    for name, content in files.items():
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        if isinstance(content, list):
            path.write_bytes(bytes(content))
        else:
            path.write_text(content, encoding="utf-8")


def _run_cli(case: dict[str, Any]) -> dict[str, Any]:
    """One ``decepticon-cli auth`` run in a home of its own."""
    seen: list[dict[str, Any]] = []
    replies = case.get("replies", [{"json": {}}])
    out, err = io.StringIO(), io.StringIO()
    with tempfile.TemporaryDirectory() as directory, _server(replies, seen) as port:
        root = Path(directory).resolve()

        def place(text: str) -> str:
            return text.replace("{root}", str(root)).replace("{port}", str(port))

        _write_files(root, {name: _placed(text, place) for name, text in case["files"].items()})
        env = {"HOME": str(root), **{name: place(text) for name, text in case["env"].items()}}
        handler = logging.StreamHandler(err)
        handler.setFormatter(logging.Formatter("{time} %(levelname)-7s %(name)s: %(message)s"))
        logger = logging.getLogger("decepticon")
        with (
            _environment(env),
            contextlib.redirect_stdout(out),
            contextlib.redirect_stderr(err),
            mock.patch.object(logger, "handlers", [handler]),
            mock.patch.object(logger, "level", logging.INFO),
        ):
            logging.getLogger("decepticon.llm.factory")
            logger.manager._clear_cache()  # type: ignore[attr-defined]
            try:
                code = auth_cli.main([place(arg) for arg in case["args"]])
            except SystemExit as stopped:
                code = stopped.code
        logger.manager._clear_cache()  # type: ignore[attr-defined]
        text = [
            stream.getvalue().replace(str(root), "{root}").replace(str(port), "{port}")
            for stream in (out, err)
        ]
    return {
        "code": code,
        "stdout": _brief(text[0]) if case.get("brief") else text[0],
        "stderr": text[1],
        "requests": [request["path"] for request in seen],
    }


def _brief(text: str) -> dict[str, Any]:
    """A JSON report without the methods that are simply not set up."""
    report = json.loads(text)
    report["methods"] = [
        [method["method"], method["configured"], method["in_priority"], method["detail"]]
        for method in report["methods"]
        if method["configured"] or not method["detail"].startswith("set ")
    ]
    return report


def _placed(content: Any, place: Callable[[str], str]) -> Any:
    return place(content) if isinstance(content, str) else content


_RUNNERS: dict[str, dict[str, Callable[[dict[str, Any]], Any]]] = {
    "llm_requests.json": {"requests": _request},
    "llm_rules.json": {
        "families": _family,
        "settings": _setting,
        "callable": lambda case: _raised(
            lambda: require_callable_model_route(case["model"], require_provider=False)
        ),
        "secrets": lambda case: factory._redact_secrets(case["text"]),
        "urls": lambda case: _raised(lambda: factory._redact_url_credentials(case["url"])),
        "errors": _provider_error,
        "served": _served,
    },
    "llm_auth_cli.json": {"cases": _run_cli},
}


def _recorded(name: str) -> dict[str, Any]:
    recorded = read_fixture(_FIXTURES / name)
    if name == "llm_auth_cli.json" and recorded["python"] != list(sys.version_info[:2]):
        # argparse words its errors differently in other versions.
        recorded["cases"] = [case for case in recorded["cases"] if not case.get("usage")]
    return recorded


@pytest.mark.parametrize(
    ("name", "group"), [(name, group) for name, groups in _RUNNERS.items() for group in groups]
)
def test_python_still_gives_the_recorded_results(name: str, group: str) -> None:
    cases = _recorded(name)[group]
    assert cases
    for case in cases:
        actual = json.loads(json.dumps(_RUNNERS[name][group](case)))
        assert actual == case["expected"], case


def test_help_text_is_current() -> None:
    recorded = _FIXTURES.parents[1] / "src/cli/help/auth.txt"
    with _environment({}):
        text = auth_cli._build_parser().format_help()
    # Line breaks and spacing may change between Python versions.
    assert text.split() == recorded.read_text(encoding="utf-8").split()


def _record() -> None:
    for name, groups in _RUNNERS.items():
        path = _FIXTURES / name
        recorded = read_fixture(path)
        if "python" in recorded:
            recorded["python"] = list(sys.version_info[:2])
        for group, run in groups.items():
            for case in recorded[group]:
                case["expected"] = run(case)
        write_fixture(path, recorded)


if __name__ == "__main__":
    _record()
