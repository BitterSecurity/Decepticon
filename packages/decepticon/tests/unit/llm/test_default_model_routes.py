"""Every provider the launcher offers must default to models the proxy routes."""

from __future__ import annotations

import importlib.util
import os
from pathlib import Path

import pytest
import yaml

from decepticon.llm.factory import (
    _API_METHOD_ENV,
    _KEY_PREFIX_HINTS,
    _OAUTH_METHOD_ENV,
    _model_max_output_tokens,
    _resolve_credentials,
)
from decepticon_core.types.llm import METHOD_MODELS, AuthMethod, Credentials, Tier, resolve_chain

ROOT = Path(__file__).resolve().parents[5]
_spec = importlib.util.spec_from_file_location(
    "default_route_dynamic_config", ROOT / "config" / "litellm_dynamic_config.py"
)
assert _spec is not None and _spec.loader is not None
dynamic = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(dynamic)

REAL_KEY = "k9" * 20
_MULTI_FIELD_ENV = {
    AuthMethod.BEDROCK_API: {
        "AWS_ACCESS_KEY_ID": "AKIAABCDEFGHIJKLMNOP",
        "AWS_SECRET_ACCESS_KEY": REAL_KEY,
    },
    # AZURE_API_VERSION and VERTEXAI_LOCATION are optional everywhere else.
    AuthMethod.VERTEX_API: {
        "GOOGLE_APPLICATION_CREDENTIALS": "/run/keys/service-account.json",
        "VERTEXAI_PROJECT": "my-project",
    },
    AuthMethod.AZURE_API: {
        "AZURE_API_KEY": REAL_KEY,
        "AZURE_API_BASE": "https://resource.openai.azure.com",
    },
    AuthMethod.CLOUDFLARE_GATEWAY_API: {
        "CLOUDFLARE_AI_GATEWAY_API_KEY": REAL_KEY,
        "CLOUDFLARE_AI_GATEWAY_API_BASE": "https://gateway.test/compat",
    },
}


@pytest.fixture(autouse=True)
def clean_env(monkeypatch: pytest.MonkeyPatch) -> None:
    markers = ("API_KEY", "API_BASE", "_MODEL", "DECEPTICON_AUTH", "_TOKEN", "AWS_", "GOOGLE_")
    for name in list(os.environ):
        if any(marker in name for marker in (*markers, "VERTEX", "AZURE")):
            monkeypatch.delenv(name)


def _routes(monkeypatch, tmp_path: Path, env: dict[str, str]) -> dict[str, dict]:
    """Routes the proxy starts with, after its unconfigured-route filter."""
    for name, value in env.items():
        monkeypatch.setenv(name, value)
    path = dynamic.write_dynamic_config(ROOT / "config" / "litellm.yaml", tmp_path / "out.yaml")
    rows = yaml.safe_load(path.read_text(encoding="utf-8"))["model_list"]
    return {row["model_name"]: row["litellm_params"] for row in rows}


def _hosted_env(method: AuthMethod) -> dict[str, str]:
    if method in _MULTI_FIELD_ENV:
        return _MULTI_FIELD_ENV[method]
    if method in _OAUTH_METHOD_ENV:
        return {_OAUTH_METHOD_ENV[method]: "true"}
    return {_API_METHOD_ENV[method]: _KEY_PREFIX_HINTS.get(method, ("",))[0] + REAL_KEY}


@pytest.mark.parametrize("method", [*_API_METHOD_ENV, *_OAUTH_METHOD_ENV], ids=lambda m: m.value)
def test_every_default_model_has_a_proxy_route(monkeypatch, tmp_path, method) -> None:
    routes = _routes(monkeypatch, tmp_path, _hosted_env(method))
    if method in _API_METHOD_ENV:
        assert _resolve_credentials().methods == [method]
    assert set(METHOD_MODELS[method].values()) <= set(routes)


@pytest.mark.parametrize(
    ("method", "env"),
    [
        (AuthMethod.LLAMACPP_LOCAL, {"LLAMACPP_API_BASE": "http://h:8080/v1"}),
        (AuthMethod.LLAMACPP_LOCAL, {"LLAMACPP_MODEL": "local-gguf"}),
        (AuthMethod.OLLAMA_CLOUD, {"OLLAMA_CLOUD_API_KEY": REAL_KEY}),
        (
            AuthMethod.OLLAMA_CLOUD,
            {"OLLAMA_API_KEY": REAL_KEY, "OLLAMA_CLOUD_MODEL": "gpt-oss:120b"},
        ),
    ],
)
def test_runtime_named_model_has_a_proxy_route(monkeypatch, tmp_path, method, env) -> None:
    routes = _routes(monkeypatch, tmp_path, env)
    assert _resolve_credentials().methods == [method]
    chain = resolve_chain(Tier.HIGH, Credentials(methods=[method]))
    assert len(chain) == 1 and set(chain) <= set(routes)


@pytest.mark.parametrize(
    "env",
    [
        {"LLAMACPP_API_BASE": "http://h:8080/v1", "LLAMACPP_MODEL": "your-llamacpp-model-here"},
        {"OLLAMA_CLOUD_API_KEY": "your-ollama-cloud-key-here"},
        {"AZURE_API_KEY": REAL_KEY, "AZURE_API_BASE": "your-azure-endpoint-here"},
        {"VERTEXAI_PROJECT": "your-gcp-project-id-here"},
    ],
)
def test_template_values_register_no_route(monkeypatch, tmp_path, env) -> None:
    prefixes = ("llamacpp/", "ollama_cloud/", "azure/", "vertex_ai/")
    assert not [name for name in _routes(monkeypatch, tmp_path, env) if name.startswith(prefixes)]


@pytest.mark.parametrize(
    ("method", "model"),
    [
        (AuthMethod.MOONSHOT_API, "moonshot/kimi-k3"),
        (AuthMethod.MOONSHOT_API, "moonshot/kimi-k2.7-code"),
        (AuthMethod.MOONSHOT_API, "moonshot/kimi-k2.6"),
        (AuthMethod.AZURE_API, "azure/gpt-5-nano"),
    ],
)
def test_fixed_temperature_routes_drop_temperature(monkeypatch, tmp_path, method, model) -> None:
    route = _routes(monkeypatch, tmp_path, _hosted_env(method))[model]
    assert "temperature" in route["additional_drop_params"]


def test_vertex_sonnet_stays_within_its_output_limit() -> None:
    assert _model_max_output_tokens("vertex_ai/claude-sonnet-4-6") == 64000
    assert _model_max_output_tokens("vertex_ai/claude-opus-4-7") == 128000


def test_retired_github_models_is_never_selected(monkeypatch) -> None:
    monkeypatch.setenv("DECEPTICON_AUTH_PRIORITY", "github_models_api,openai_api")
    monkeypatch.setenv("GITHUB_TOKEN", "github_pat_" + REAL_KEY)
    monkeypatch.setenv("OPENAI_API_KEY", "sk-" + REAL_KEY)
    assert _resolve_credentials().methods == [AuthMethod.OPENAI_API]
