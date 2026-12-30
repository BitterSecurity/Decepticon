"""First-run provider selection: template placeholders, routes, clear errors."""

from __future__ import annotations

import importlib.util
import os
from pathlib import Path

import httpx
import pytest

from decepticon.llm.factory import (
    LLMTimeoutError,
    NoModelProviderError,
    _reraise_with_actionable_message,
    _resolve_credentials,
    llm_error_category,
)
from decepticon_core.types.llm import AuthMethod, Credentials, Tier, resolve_chain

_spec = importlib.util.spec_from_file_location(
    "first_run_dynamic_config",
    Path(__file__).resolve().parents[5] / "config" / "litellm_dynamic_config.py",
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
    markers = ("API_KEY", "API_BASE", "_MODEL", "DECEPTICON_AUTH", "_TOKEN", "AWS_", "GOOGLE_")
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
            {"CUSTOM_OPENAI_API_BASE": "http://h/v1", "CUSTOM_OPENAI_API_KEY": REAL_KEY},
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
