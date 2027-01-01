"""First-run provider selection: template placeholders, routes, clear errors."""

from __future__ import annotations

import importlib.util
import os
from pathlib import Path

import httpx
import pytest
import yaml
from langchain_core.messages import AIMessage, BaseMessage, HumanMessage, ToolMessage

from decepticon.llm.factory import (
    _API_METHOD_ENV,
    _KEY_PREFIX_HINTS,
    _OAUTH_CREDENTIAL_PATHS,
    _OAUTH_METHOD_ENV,
    LLMFactory,
    LLMTimeoutError,
    NoModelProviderError,
    _KimiThinkingChatOpenAI,
    _model_drops_temperature,
    _reraise_with_actionable_message,
    _resolve_credentials,
    _resolve_max_tokens,
    llm_error_category,
)
from decepticon_core.types.llm import (
    METHOD_MODELS,
    AuthMethod,
    Credentials,
    Tier,
    resolve_chain,
)

CONFIG_DIR = Path(__file__).resolve().parents[5] / "config"
_spec = importlib.util.spec_from_file_location(
    "first_run_dynamic_config",
    CONFIG_DIR / "litellm_dynamic_config.py",
)
assert _spec is not None and _spec.loader is not None
dynamic = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(dynamic)

STOCK_LMSTUDIO = {
    "LMSTUDIO_API_BASE": "http://host.docker.internal:1234/v1",
    "LMSTUDIO_MODEL": "your-lmstudio-model-here",
    "LMSTUDIO_API_KEY": "lm-studio",
}
STOCK_CUSTOM = {
    "CUSTOM_OPENAI_API_BASE": "your-custom-openai-base-here",
    "CUSTOM_OPENAI_API_KEY": "your-custom-openai-key-here",
    "CUSTOM_OPENAI_MODEL": "your-custom-openai-model-here",
}
REAL_KEY = "k9" * 20


@pytest.fixture(autouse=True)
def clean_env(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    markers = (
        "API_KEY",
        "API_BASE",
        "_MODEL",
        "DECEPTICON_AUTH",
        "_TOKEN",
        "AWS_",
        "GOOGLE_",
        "VERTEX",
    )
    for name in list(os.environ):
        if any(marker in name for marker in markers):
            monkeypatch.delenv(name)
    # Do not pick up the developer's real subscription credentials.
    monkeypatch.setenv("CODEX_AUTH_PATH", str(tmp_path / "missing-codex.json"))


def _set(monkeypatch: pytest.MonkeyPatch, env: dict[str, str]) -> None:
    for name, value in env.items():
        monkeypatch.setenv(name, value)


def _http_error(status: int, text: str = "") -> Exception:
    exc = type("ProviderError", (Exception,), {})(text or f"Error code: {status}")
    exc.status_code = status  # type: ignore[attr-defined]
    return exc


def test_stock_template_is_not_a_configured_provider(monkeypatch) -> None:
    _set(monkeypatch, STOCK_LMSTUDIO | STOCK_CUSTOM)
    methods = _resolve_credentials().methods
    assert AuthMethod.LMSTUDIO_LOCAL not in methods
    assert AuthMethod.CUSTOM_OPENAI_API not in methods
    assert dynamic.collect_requested_models(STOCK_LMSTUDIO | STOCK_CUSTOM) == set()


def test_custom_endpoint_with_stock_model_is_not_configured(monkeypatch) -> None:
    env = STOCK_CUSTOM | {
        "CUSTOM_OPENAI_API_BASE": "https://gateway.test/v1",
        "CUSTOM_OPENAI_API_KEY": REAL_KEY,
    }
    _set(monkeypatch, env)
    assert AuthMethod.CUSTOM_OPENAI_API not in _resolve_credentials().methods
    assert dynamic.collect_requested_models(env) == set()


@pytest.mark.parametrize("model", [None, "custom/", "CUSTOM/custom/", "custom/your-model"])
def test_custom_endpoint_without_model_names_the_missing_setting(
    monkeypatch, model: str | None
) -> None:
    env = {
        "CUSTOM_OPENAI_API_BASE": "https://gateway.internal.corp/v1",
        "CUSTOM_OPENAI_API_KEY": REAL_KEY,
    }
    if model is not None:
        env["CUSTOM_OPENAI_MODEL"] = model
    _set(monkeypatch, env)
    assert AuthMethod.CUSTOM_OPENAI_API not in _resolve_credentials().methods
    assert resolve_chain(Tier.HIGH, Credentials(methods=[AuthMethod.CUSTOM_OPENAI_API])) == []
    assert dynamic.collect_requested_models(env) == set()
    with pytest.raises(NoModelProviderError, match="CUSTOM_OPENAI_MODEL"):
        _reraise_with_actionable_message(_http_error(401), _default_model())


def test_custom_endpoint_with_explicit_legacy_model_stays_configured(monkeypatch) -> None:
    env = {
        "CUSTOM_OPENAI_API_BASE": "https://gateway.internal.corp/v1",
        "CUSTOM_OPENAI_API_KEY": REAL_KEY,
        "CUSTOM_OPENAI_MODEL": "gpt-4o-mini",
    }
    _set(monkeypatch, env)
    assert _resolve_credentials().methods == [AuthMethod.CUSTOM_OPENAI_API]
    assert resolve_chain(Tier.HIGH, Credentials(methods=[AuthMethod.CUSTOM_OPENAI_API])) == [
        "custom/gpt-4o-mini"
    ]
    assert "custom/gpt-4o-mini" in dynamic.collect_requested_models(env)


@pytest.mark.parametrize(
    ("method", "env"),
    [
        (AuthMethod.LMSTUDIO_LOCAL, STOCK_LMSTUDIO | {"LMSTUDIO_MODEL": "org/qwen-coder"}),
        (AuthMethod.LMSTUDIO_LOCAL, {"LMSTUDIO_MODEL": "lm_studio/qwen-coder"}),
        (AuthMethod.LMSTUDIO_LOCAL, {"LMSTUDIO_API_BASE": "http://h:1234/v1"}),
        (AuthMethod.LLAMACPP_LOCAL, {"LLAMACPP_API_BASE": "http://h:8080/v1"}),
        (AuthMethod.LLAMACPP_LOCAL, {"LLAMACPP_MODEL": "local-gguf"}),
        (AuthMethod.OLLAMA_CLOUD, {"OLLAMA_CLOUD_API_KEY": REAL_KEY}),
        (
            AuthMethod.OLLAMA_CLOUD,
            {"OLLAMA_API_KEY": REAL_KEY, "OLLAMA_CLOUD_MODEL": "gpt-oss:120b"},
        ),
        (
            AuthMethod.CUSTOM_OPENAI_API,
            {
                "CUSTOM_OPENAI_API_BASE": "http://h/v1",
                "CUSTOM_OPENAI_API_KEY": REAL_KEY,
                "CUSTOM_OPENAI_MODEL": "my-model",
            },
        ),
        (
            AuthMethod.CUSTOM_OPENAI_API,
            {
                "CUSTOM_OPENAI_API_BASE": "http://h/v1",
                "CUSTOM_OPENAI_API_KEY": REAL_KEY,
                "CUSTOM_OPENAI_MODEL": "custom/my-model",
            },
        ),
    ],
)
def test_requested_model_has_a_proxy_route(monkeypatch, method, env) -> None:
    """The agent and the proxy resolve ids separately; they must agree."""
    _set(monkeypatch, env)
    assert _resolve_credentials().methods == [method]
    chain = resolve_chain(Tier.HIGH, Credentials(methods=[method]))
    routes = {r["model_name"] for r in dynamic.merge_dynamic_models({}, env)["model_list"]}
    assert len(chain) == 1
    assert set(chain) <= routes


_PLATFORM_ENV = {
    AuthMethod.BEDROCK_API: {
        "AWS_ACCESS_KEY_ID": "AKIAABCDEFGHIJKLMNOP",
        "AWS_SECRET_ACCESS_KEY": REAL_KEY + REAL_KEY,
    },
    AuthMethod.VERTEX_API: {
        "GOOGLE_APPLICATION_CREDENTIALS": "/k/sa.json",
        "VERTEXAI_PROJECT": "my-project",
    },
    AuthMethod.AZURE_API: {
        "AZURE_API_KEY": REAL_KEY,
        "AZURE_API_BASE": "https://r.openai.azure.com",
    },
}


def _hosted_env(method: AuthMethod) -> dict[str, str]:
    if method in _PLATFORM_ENV:
        return _PLATFORM_ENV[method]
    if method in _OAUTH_METHOD_ENV:
        return {_OAUTH_METHOD_ENV[method]: "true"}
    return {_API_METHOD_ENV[method]: _KEY_PREFIX_HINTS.get(method, ("",))[0] + REAL_KEY}


@pytest.mark.parametrize(
    "method", [*_API_METHOD_ENV, *_OAUTH_METHOD_ENV], ids=lambda method: method.value
)
def test_every_default_model_has_a_proxy_route(monkeypatch, method) -> None:
    """Choosing any provider in onboarding must give it models the proxy knows."""
    env = _hosted_env(method)
    _set(monkeypatch, env)
    if method in _API_METHOD_ENV:
        assert _resolve_credentials().methods == [method]
    base = yaml.safe_load((CONFIG_DIR / "litellm.yaml").read_text(encoding="utf-8"))
    routes = {r["model_name"] for r in dynamic.merge_dynamic_models(base, env)["model_list"]}
    assert set(METHOD_MODELS[method].values()) <= routes


@pytest.mark.parametrize(
    "model",
    [
        "moonshot/kimi-k3",
        "moonshot/kimi-k2.7-code",
        "moonshot/kimi-k2.6",
        "vercel/moonshotai/kimi-k3",
        "azure/gpt-5-nano",
        "vertex_ai/claude-opus-4-7",
    ],
)
def test_fixed_temperature_models_get_no_temperature(model) -> None:
    assert _model_drops_temperature(model)


def test_retired_cerebras_model_is_not_a_default() -> None:
    # The old route still resolves, so the route check above cannot catch it.
    assert set(METHOD_MODELS[AuthMethod.CEREBRAS_API].values()) == {"cerebras/gpt-oss-120b"}


def test_kimi_tool_turns_carry_their_own_reasoning() -> None:
    def turn(n: int, reasoning: str | None) -> list[BaseMessage]:
        kwargs = {"reasoning_content": reasoning} if reasoning else {}
        call = {"name": "add", "args": {}, "id": f"c{n}"}
        return [
            AIMessage("", tool_calls=[call], additional_kwargs=kwargs),
            ToolMessage("ok", tool_call_id=f"c{n}"),
        ]

    model = LLMFactory()._create_chat_model("moonshot/kimi-k3", 0.3)
    assert isinstance(model, _KimiThinkingChatOpenAI)
    history = [HumanMessage("hi"), *turn(1, "first"), *turn(2, "second"), *turn(3, None)]
    payload = model._get_request_payload(history)
    sent = [m["reasoning_content"] for m in payload["messages"] if m["role"] == "assistant"]
    assert sent == ["first", "second", " "]
    assert "temperature" not in payload
    assert "extra_body" not in payload and "reasoning_effort" not in payload


@pytest.mark.parametrize("service", ["litellm", "langgraph"])
def test_every_subscription_file_is_mounted(service: str) -> None:
    compose = yaml.safe_load((CONFIG_DIR.parent / "docker-compose.yml").read_text(encoding="utf-8"))
    volumes = compose["services"][service]["volumes"]
    # The first entry with an override env var is the current path; others are legacy.
    for method, paths in _OAUTH_CREDENTIAL_PATHS.items():
        target = next(default for env, default in paths if env).replace("~", "/root")
        assert any(f":-/dev/null}}:{target}" in volume for volume in volumes), (method, target)


def test_vertex_sonnet_stays_within_its_output_limit(monkeypatch) -> None:
    monkeypatch.delenv("DECEPTICON_LLM_MAX_TOKENS", raising=False)
    assert _resolve_max_tokens("vertex_ai/claude-sonnet-4-6") == 64000
    assert _resolve_max_tokens("anthropic/claude-sonnet-4-6") == 128000


@pytest.mark.parametrize(
    ("method", "missing"),
    [
        (AuthMethod.BEDROCK_API, "AWS_SECRET_ACCESS_KEY"),
        (AuthMethod.VERTEX_API, "VERTEXAI_PROJECT"),
        (AuthMethod.AZURE_API, "AZURE_API_BASE"),
    ],
)
def test_cloud_platform_needs_all_its_settings(monkeypatch, method, missing) -> None:
    _set(monkeypatch, _PLATFORM_ENV[method] | {missing: "your-value-here"})
    assert method not in _resolve_credentials().methods
    with pytest.raises(NoModelProviderError, match=missing):
        _reraise_with_actionable_message(_http_error(401), _default_model())


def test_retired_github_models_is_ignored_and_explained(monkeypatch) -> None:
    env = {"GITHUB_TOKEN": "ghp_" + REAL_KEY, "DECEPTICON_AUTH_PRIORITY": "github_models_api"}
    _set(monkeypatch, env)
    assert AuthMethod.GITHUB_MODELS_API not in _resolve_credentials().methods
    with pytest.raises(NoModelProviderError, match="retired GitHub Models"):
        _reraise_with_actionable_message(_http_error(401), _default_model())


def test_lmstudio_route_pins_defaults_for_unset_env() -> None:
    merged = dynamic.merge_dynamic_models({}, {"LMSTUDIO_MODEL": "qwen-coder"})
    [route] = [r for r in merged["model_list"] if r["model_name"] == "lm_studio/qwen-coder"]
    assert route["litellm_params"]["api_base"] == "http://host.docker.internal:1234/v1"
    assert route["litellm_params"]["api_key"] == "lm-studio"


def _default_model() -> str:
    return resolve_chain(Tier.HIGH, Credentials.all_api_methods())[0]


def test_no_provider_error_names_the_missing_subscription_login(monkeypatch) -> None:
    _set(monkeypatch, STOCK_LMSTUDIO | {"DECEPTICON_AUTH_CHATGPT": "true"})
    with pytest.raises(NoModelProviderError) as caught:
        _reraise_with_actionable_message(_http_error(401), _default_model())
    message = str(caught.value)
    assert "DECEPTICON_AUTH_CHATGPT=true but no credential" in message
    assert "decepticon onboard" in message
    assert "non-retryable provider error" in message


def test_no_provider_error_keeps_the_specific_provider_guidance() -> None:
    with pytest.raises(NoModelProviderError, match=r"refused access \(403\)"):
        _reraise_with_actionable_message(
            _http_error(403, "Error code: 403 forbidden"), _default_model()
        )


def test_no_provider_error_names_a_rejected_key_without_echoing_it(monkeypatch) -> None:
    monkeypatch.setenv("ANTHROPIC_API_KEY", "sk-wrong-prefix-value-1234567890")
    with pytest.raises(NoModelProviderError) as caught:
        _reraise_with_actionable_message(_http_error(400, "Invalid model name"), _default_model())
    assert "ANTHROPIC_API_KEY is set but does not look like a valid key" in str(caught.value)
    assert "wrong-prefix" not in str(caught.value)


@pytest.mark.parametrize("case", ["configured", "explicit_model", "transient"])
def test_no_provider_error_is_not_raised_otherwise(monkeypatch, case) -> None:
    model, error = _default_model(), _http_error(401, "Error code: 401 invalid_api_key")
    if case == "configured":
        monkeypatch.setenv("ANTHROPIC_API_KEY", "sk-ant-" + REAL_KEY)
    elif case == "explicit_model":
        model = "hosted_vllm/my-model"
    else:
        error = _http_error(503)
    try:
        _reraise_with_actionable_message(error, model)
    except NoModelProviderError:
        pytest.fail("a specific provider failure was reported as a missing provider")
    except RuntimeError:
        pass


@pytest.mark.parametrize(
    ("error", "category"),
    [
        (_http_error(400), "bad-request"),
        (_http_error(400, "Invalid model name passed in model=x"), "model-not-registered"),
        (_http_error(401), "auth"),
        (_http_error(403), "forbidden"),
        (_http_error(404), "not-found"),
        (_http_error(429), "rate-limit"),
        (_http_error(429, "No deployments available for selected model"), "cooldown"),
        (_http_error(503), "upstream"),
        (_http_error(400, "content_policy_violation"), "policy"),
        (LLMTimeoutError("slow"), "timeout"),
        (httpx.ConnectError("refused"), "connection"),
        (NoModelProviderError("none"), "no-provider"),
        (ValueError("secret detail"), "other"),
    ],
)
def test_llm_error_category(error: Exception, category: str) -> None:
    assert llm_error_category(error) == category


def test_llm_error_category_reads_the_original_cause() -> None:
    try:
        _reraise_with_actionable_message(_http_error(401, "invalid_api_key"), "groq/some-model")
    except RuntimeError as wrapped:
        assert llm_error_category(wrapped) == "auth"
    else:
        pytest.fail("expected the 401 to be translated")


@pytest.mark.parametrize(
    ("method", "env"),
    [
        (AuthMethod.OLLAMA_CLOUD, {"OLLAMA_CLOUD_API_KEY": "your-ollama-cloud-key-here"}),
        (AuthMethod.OLLAMA_CLOUD, {"OLLAMA_API_KEY": " YOUR-KEY-HERE "}),
        (AuthMethod.OLLAMA_CLOUD, {"OLLAMA_CLOUD_MODEL": "your-cloud-model-here"}),
        (AuthMethod.OLLAMA_LOCAL, {"OLLAMA_MODEL": "your-ollama-model-here"}),
        (AuthMethod.OLLAMA_LOCAL, {"OLLAMA_API_BASE": "your-base-here"}),
        (AuthMethod.LLAMACPP_LOCAL, {"LLAMACPP_MODEL": "your-model-here"}),
        (AuthMethod.LLAMACPP_LOCAL, {"LLAMACPP_API_BASE": "your-base-here"}),
    ],
)
def test_endpoint_templates_never_opt_in(monkeypatch, method, env) -> None:
    _set(monkeypatch, env)
    assert method not in _resolve_credentials().methods
    assert not resolve_chain(Tier.HIGH, Credentials(methods=[method]))
    assert not dynamic.collect_requested_models(env)


def test_stock_template_does_not_enable_ollama_cloud() -> None:
    template = (CONFIG_DIR.parent / ".env.example").read_text(encoding="utf-8")
    assert not any(
        line.strip().startswith("OLLAMA_CLOUD_API_KEY=") for line in template.splitlines()
    )
