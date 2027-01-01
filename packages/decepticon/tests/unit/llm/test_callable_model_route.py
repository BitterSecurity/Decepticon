"""Fail-fast admission for empty, placeholder, or unconfigured model routes."""

from __future__ import annotations

import ast
import json
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import pytest
from langchain_core.messages import HumanMessage
from pydantic import SecretStr

from decepticon.llm.factory import LLMFactory, _ProxiedChatOpenAI
from decepticon.llm.preflight import (
    ModelPreflightError,
    admit_bound_model_route,
    require_callable_model_route,
)
from decepticon.middleware.event_logging import EventLogMiddleware
from decepticon.middleware.model_override import ModelOverrideMiddleware
from decepticon.middleware.run_controls import VisibleModelFallbackMiddleware
from decepticon_core.types.llm import LLMModelMapping, ProxyConfig

_REAL_OPENAI = "sk-proj-realopenaitokenfortestingauthrouting12345"
_REAL_ANTHROPIC = "sk-ant-api03-realtokenfortestingauthrouting12345"


@pytest.fixture(autouse=True)
def _clean_provider_env(monkeypatch: pytest.MonkeyPatch) -> None:
    for name in (
        "ANTHROPIC_API_KEY",
        "OPENAI_API_KEY",
        "GEMINI_API_KEY",
        "MINIMAX_API_KEY",
        "DEEPSEEK_API_KEY",
        "XAI_API_KEY",
        "MISTRAL_API_KEY",
        "OPENROUTER_API_KEY",
        "NVIDIA_API_KEY",
        "OLLAMA_API_BASE",
        "OLLAMA_MODEL",
        "LMSTUDIO_API_BASE",
        "LMSTUDIO_MODEL",
        "CUSTOM_OPENAI_API_BASE",
        "CUSTOM_OPENAI_API_KEY",
        "CUSTOM_OPENAI_MODEL",
        "DECEPTICON_AUTH_PRIORITY",
        "DECEPTICON_FORCED_MODEL",
        "DECEPTICON_DESKTOP_MODEL",
    ):
        monkeypatch.delenv(name, raising=False)


@pytest.mark.parametrize(
    "model",
    ["", "  ", None, "none", "your-lmstudio-model-here", "lm_studio/your-lmstudio-model-here"],
)
def test_empty_or_placeholder_model_is_rejected(model: str | None) -> None:
    with pytest.raises(ModelPreflightError, match="missing or a placeholder"):
        require_callable_model_route(model, require_provider=False)


@pytest.mark.parametrize(
    "model",
    [
        "openai/gpt-5.5",
        "ollama_chat/qwen3-coder:30b",
        "openrouter/anthropic/claude-opus-4-8",
        "vertex_ai/claude-opus-4-7@latest",
        "custom/my-model",
        "hosted_vllm/Qwen2.5-Coder",
    ],
)
def test_real_model_ids_including_tag_and_slash_are_accepted(model: str) -> None:
    require_callable_model_route(model, require_provider=False)


def test_unconfigured_provider_is_rejected_even_with_a_default_model_id() -> None:
    with pytest.raises(ModelPreflightError, match="No usable model provider"):
        require_callable_model_route("anthropic/claude-opus-4-8")


def test_custom_endpoint_without_model_names_the_missing_setting(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("CUSTOM_OPENAI_API_BASE", "https://gateway.internal.corp/v1")
    monkeypatch.setenv("CUSTOM_OPENAI_API_KEY", "gateway-key-without-vendor-prefix")
    monkeypatch.delenv("CUSTOM_OPENAI_MODEL", raising=False)
    with pytest.raises(ModelPreflightError, match="CUSTOM_OPENAI_MODEL"):
        require_callable_model_route("custom/gpt-4o-mini")
    with pytest.raises(ModelPreflightError, match="CUSTOM_OPENAI_MODEL"):
        require_callable_model_route(None)


def test_preflight_does_not_import_factory() -> None:
    source = Path(__file__).resolve().parents[3] / "decepticon" / "llm" / "preflight.py"
    tree = ast.parse(source.read_text())
    imported = {
        alias.name
        for node in ast.walk(tree)
        if isinstance(node, ast.Import)
        for alias in node.names
    }
    imported.update(
        node.module for node in ast.walk(tree) if isinstance(node, ast.ImportFrom) and node.module
    )
    assert "decepticon.llm.factory" not in imported


def test_scripted_fake_without_a_model_id_stays_callable() -> None:
    from langchain_core.language_models.fake_chat_models import FakeMessagesListChatModel
    from langchain_core.messages import AIMessage

    admit_bound_model_route(FakeMessagesListChatModel(responses=[AIMessage(content="ok")]))


def test_bound_chat_openai_without_provider_is_rejected() -> None:
    model = _ProxiedChatOpenAI(
        model="anthropic/claude-opus-4-8",
        base_url="http://127.0.0.1:9/v1",
        api_key=SecretStr("sk-test"),
    )
    with pytest.raises(ModelPreflightError, match="No usable model provider"):
        admit_bound_model_route(model)


def test_configured_local_ollama_colon_tag_is_accepted(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("OLLAMA_API_BASE", "http://127.0.0.1:11434")
    monkeypatch.setenv("OLLAMA_MODEL", "qwen3-coder:30b")
    require_callable_model_route("ollama_chat/qwen3-coder:30b")


def test_unconfigured_invoke_fails_before_http(monkeypatch: pytest.MonkeyPatch) -> None:
    hits = {"count": 0}

    class Handler(BaseHTTPRequestHandler):
        def do_POST(self) -> None:
            hits["count"] += 1
            self.send_response(500)
            self.end_headers()

        def log_message(self, format: str, *args: object) -> None:
            pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        model = _ProxiedChatOpenAI(
            model="anthropic/claude-opus-4-8",
            base_url=f"http://127.0.0.1:{server.server_port}/v1",
            api_key=SecretStr("sk-test"),
            max_retries=0,
        )
        with pytest.raises(ModelPreflightError, match="No usable model provider"):
            model.invoke([HumanMessage(content="ping")])
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=2)
    assert hits["count"] == 0


def test_configured_invoke_still_reaches_proxy(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("OPENAI_API_KEY", _REAL_OPENAI)
    monkeypatch.setenv("DECEPTICON_LLM_DISABLE_STREAMING", "true")
    requests: list[dict] = []

    class Handler(BaseHTTPRequestHandler):
        def do_POST(self) -> None:
            requests.append(json.loads(self.rfile.read(int(self.headers["Content-Length"]))))
            body = json.dumps(
                {
                    "id": "chatcmpl-fixture",
                    "object": "chat.completion",
                    "created": 0,
                    "model": "openai/gpt-5.5",
                    "choices": [
                        {
                            "index": 0,
                            "message": {"role": "assistant", "content": "ok"},
                            "finish_reason": "stop",
                        }
                    ],
                    "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
                }
            ).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, format: str, *args: object) -> None:
            pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        factory = LLMFactory(
            ProxyConfig(
                url=f"http://127.0.0.1:{server.server_port}/v1",
                api_key="test-key",
                max_retries=0,
            ),
            mapping=LLMModelMapping(),
        )
        model = factory._create_chat_model("openai/gpt-5.5", 0.2)
        assert model.invoke([HumanMessage(content="ping")]).content == "ok"
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=2)
    assert requests and requests[0]["model"] == "openai/gpt-5.5"


def test_placeholder_forced_model_never_constructs(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("ANTHROPIC_API_KEY", _REAL_ANTHROPIC)
    factory = LLMFactory(
        ProxyConfig(url="http://localhost:4000", api_key="test-key"),
        mapping=LLMModelMapping(),
    )
    with pytest.raises(ModelPreflightError, match="missing or a placeholder"):
        factory._create_chat_model("lm_studio/your-lmstudio-model-here", 0.2)


def test_event_log_refuses_unconfigured_chat_model_before_llm_call(
    tmp_path, monkeypatch: pytest.MonkeyPatch
) -> None:
    recorded: list[str] = []
    model = _ProxiedChatOpenAI(
        model="anthropic/claude-opus-4-8",
        base_url="http://127.0.0.1:9/v1",
        api_key=SecretStr("sk-test"),
        max_retries=0,
    )

    class _Req:
        def __init__(self) -> None:
            self.state = {"workspace_path": str(tmp_path), "engagement_name": "eng-gate"}
            self.runtime = type("R", (), {"agent_name": "recon"})()
            self.messages = ["a"]
            self.model = model

    mw = EventLogMiddleware()
    with pytest.raises(ModelPreflightError, match="No usable model provider"):
        mw.wrap_model_call(_Req(), lambda _r: recorded.append("called"))
    assert recorded == []
    assert not (tmp_path / "events.jsonl").exists()


def test_placeholder_override_does_not_fall_back(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("OPENAI_API_KEY", _REAL_OPENAI)
    original = _ProxiedChatOpenAI(
        model="openai/gpt-5.5",
        base_url="http://localhost:4000",
        api_key=SecretStr("sk-test"),
    )

    class _Req:
        class runtime:
            context = {"model_override": "lm_studio/your-lmstudio-model-here"}

        state: dict[str, str] = {}
        model = original

        def override(self, *, model: object) -> "_Req":
            raise AssertionError("placeholder override must not bind")

    with pytest.raises(ModelPreflightError, match="missing or a placeholder"):
        ModelOverrideMiddleware().wrap_model_call(_Req(), lambda _r: "FALLBACK")


def test_fallback_middleware_does_not_walk_unconfigured_chain() -> None:
    primary = _ProxiedChatOpenAI(
        model="anthropic/claude-opus-4-8",
        base_url="http://localhost:4000",
        api_key=SecretStr("sk-test"),
    )
    fallback = _ProxiedChatOpenAI(
        model="openai/gpt-5.5",
        base_url="http://localhost:4000",
        api_key=SecretStr("sk-test"),
    )
    calls: list[str] = []

    class _Req:
        def __init__(self, model: _ProxiedChatOpenAI) -> None:
            self.model = model
            self.messages = [HumanMessage(content="ping")]
            self.state: dict[str, str] = {}
            self.runtime = None

        def override(self, *, model: _ProxiedChatOpenAI) -> "_Req":
            return _Req(model)

    def handler(request: _Req) -> str:
        calls.append(request.model.model_name)
        return request.model.invoke(request.messages)

    with pytest.raises(ModelPreflightError, match="No usable model provider"):
        VisibleModelFallbackMiddleware(fallback).wrap_model_call(_Req(primary), handler)
    assert calls == []
