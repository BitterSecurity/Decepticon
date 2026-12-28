"""Keep ``decepticon.llm`` and its Rust port on the same recorded results.

``runtime/quantum-agent/fixtures/parity-units/llm_*.json`` holds inputs with
what Python made of them: the exact requests a model client sends to a loopback
server, error messages and settings. The Rust runtime replays the same files. To re-record, run
``python -m tests.unit.llm.test_rust_llm_parity`` from ``packages/decepticon``.
"""

from __future__ import annotations

import contextlib
import copy
import json
import os
import re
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
}


@pytest.mark.parametrize(
    ("name", "group"), [(name, group) for name, groups in _RUNNERS.items() for group in groups]
)
def test_python_still_gives_the_recorded_results(name: str, group: str) -> None:
    cases = read_fixture(_FIXTURES / name)[group]
    assert cases
    for case in cases:
        actual = json.loads(json.dumps(_RUNNERS[name][group](case)))
        assert actual == case["expected"], case


def _record() -> None:
    for name, groups in _RUNNERS.items():
        path = _FIXTURES / name
        recorded = read_fixture(path)
        for group, run in groups.items():
            for case in recorded[group]:
                case["expected"] = run(case)
        write_fixture(path, recorded)


if __name__ == "__main__":
    _record()
