"""Placeholder exclusion + model preflight regression tests.

Root cause of the first-response dropout: the stock .env shipped a
real LMSTUDIO_API_BASE next to LMSTUDIO_MODEL=your-lmstudio-model-here,
and "configured" only required a non-empty value, so unconfigured
installs resolved to lm_studio/your-lmstudio-model-here and died on
the first LLM call.
"""

from __future__ import annotations

from types import SimpleNamespace

import httpx
import pytest

from decepticon.llm.factory import _method_is_configured, auth_inventory
from decepticon.llm.preflight import (
    ModelPreflightError,
    preflight_model_configuration,
    validate_local_model,
)
from decepticon_core.types.llm import (
    AuthMethod,
    Credentials,
    Tier,
    is_placeholder_value,
    resolve_chain,
)

_LOCAL_ENV = (
    "OLLAMA_API_BASE",
    "OLLAMA_MODEL",
    "OLLAMA_CLOUD_API_BASE",
    "OLLAMA_CLOUD_MODEL",
    "OLLAMA_CLOUD_API_KEY",
    "OLLAMA_API_KEY",
    "LMSTUDIO_API_BASE",
    "LMSTUDIO_MODEL",
    "LLAMACPP_API_BASE",
    "LLAMACPP_MODEL",
    "CUSTOM_OPENAI_API_BASE",
    "CUSTOM_OPENAI_MODEL",
    "CUSTOM_OPENAI_API_KEY",
    "DECEPTICON_AUTH_PRIORITY",
    "DECEPTICON_SKIP_MODEL_PREFLIGHT",
)


@pytest.fixture(autouse=True)
def _clean_local_env(monkeypatch):
    for name in _LOCAL_ENV:
        monkeypatch.delenv(name, raising=False)


class TestPlaceholderPredicate:
    @pytest.mark.parametrize(
        "value",
        [
            "",
            "  ",
            None,
            "none",
            "null",
            "-",
            "na",
            "todo",
            "replace_me",
            "your-lmstudio-model-here",
            "YOUR-OPENAI-KEY-HERE",
            "__LMSTUDIO_MODEL__",
            "lm_studio/__MODEL__",
            "<your-model>",
            "https://<resource>.openai.azure.com",
            "placeholder-model",
            "sk-not-used-12345678901234567890",
            "https://gateway.example.com/v1",
            "changeme",
        ],
    )
    def test_placeholders(self, value):
        assert is_placeholder_value(value) is True

    @pytest.mark.parametrize(
        "value",
        [
            "qwen2.5-coder-7b-instruct",
            "http://host.docker.internal:1234/v1",
            "llama3.2",
            "gpt-4o-mini",
            "hf.co/author/model:q4",
        ],
    )
    def test_real_values(self, value):
        assert is_placeholder_value(value) is False


class TestStockTemplateState:
    def test_lmstudio_stock_template_is_not_configured(self, monkeypatch):
        monkeypatch.setenv("LMSTUDIO_API_BASE", "http://host.docker.internal:1234/v1")
        monkeypatch.setenv("LMSTUDIO_MODEL", "your-lmstudio-model-here")
        assert _method_is_configured(AuthMethod.LMSTUDIO_LOCAL) is False
        chain = resolve_chain(Tier.HIGH, Credentials(methods=[AuthMethod.LMSTUDIO_LOCAL]))
        assert chain == []

    def test_existing_user_env_recovers_without_migration(self, monkeypatch):
        # A pre-fix ~/.decepticon/.env: placeholder LM Studio next to a
        # real Anthropic key. The placeholder must drop out of the
        # chain on upgrade, leaving the real provider primary.
        monkeypatch.setenv("LMSTUDIO_API_BASE", "http://host.docker.internal:1234/v1")
        monkeypatch.setenv("LMSTUDIO_MODEL", "your-lmstudio-model-here")
        monkeypatch.setenv("ANTHROPIC_API_KEY", "sk-ant-" + "a" * 40)
        monkeypatch.setenv("DECEPTICON_AUTH_PRIORITY", "lmstudio_local,anthropic_api")
        inv = auth_inventory()
        assert inv.resolved_chain == (AuthMethod.ANTHROPIC_API,)

    @pytest.mark.parametrize(
        ("method", "env"),
        [
            (
                AuthMethod.OLLAMA_LOCAL,
                {
                    "OLLAMA_API_BASE": "http://localhost:11434",
                    "OLLAMA_MODEL": "your-ollama-model-here",
                },
            ),
            (
                AuthMethod.OLLAMA_CLOUD,
                {
                    "OLLAMA_CLOUD_API_KEY": "your-ollama-key-here",
                    "OLLAMA_CLOUD_MODEL": "llama3.3:70b",
                },
            ),
            (
                AuthMethod.LLAMACPP_LOCAL,
                {
                    "LLAMACPP_API_BASE": "http://localhost:8080/v1",
                    "LLAMACPP_MODEL": "__LLAMACPP_MODEL__",
                },
            ),
            (
                AuthMethod.CUSTOM_OPENAI_API,
                {
                    "CUSTOM_OPENAI_API_BASE": "https://gateway.example.com/v1",
                    "CUSTOM_OPENAI_API_KEY": "sk-" + "b" * 40,
                    "CUSTOM_OPENAI_MODEL": "gpt-4o-mini",
                },
            ),
            (
                AuthMethod.CUSTOM_OPENAI_API,
                {
                    "CUSTOM_OPENAI_API_BASE": "https://llm.internal.corp/v1",
                    "CUSTOM_OPENAI_API_KEY": "sk-" + "b" * 40,
                    "CUSTOM_OPENAI_MODEL": "your-custom-openai-model-here",
                },
            ),
        ],
    )
    def test_placeholder_field_disqualifies_provider(self, monkeypatch, method, env):
        for name, value in env.items():
            monkeypatch.setenv(name, value)
        assert _method_is_configured(method) is False
        assert resolve_chain(Tier.HIGH, Credentials(methods=[method])) == []

    @pytest.mark.parametrize(
        ("method", "env", "expected"),
        [
            (
                AuthMethod.LMSTUDIO_LOCAL,
                {"LMSTUDIO_API_BASE": "http://localhost:1234/v1", "LMSTUDIO_MODEL": "qwen-coder"},
                "lm_studio/qwen-coder",
            ),
            (
                AuthMethod.LMSTUDIO_LOCAL,
                {"LMSTUDIO_API_BASE": "http://localhost:1234/v1"},
                "lm_studio/qwen2.5-coder-7b-instruct",
            ),
            (
                AuthMethod.OLLAMA_LOCAL,
                {"OLLAMA_MODEL": "qwen3-coder:30b"},
                "ollama_chat/qwen3-coder:30b",
            ),
            (
                AuthMethod.CUSTOM_OPENAI_API,
                {
                    "CUSTOM_OPENAI_API_BASE": "https://llm.internal.corp/v1",
                    "CUSTOM_OPENAI_API_KEY": "sk-" + "b" * 40,
                    "CUSTOM_OPENAI_MODEL": "my-model",
                },
                "custom/my-model",
            ),
        ],
    )
    def test_real_local_config_still_configured(self, monkeypatch, method, env, expected):
        for name, value in env.items():
            monkeypatch.setenv(name, value)
        assert _method_is_configured(method) is True
        assert resolve_chain(Tier.HIGH, Credentials(methods=[method])) == [expected]

    def test_custom_endpoint_without_model_is_not_configured(self, monkeypatch):
        monkeypatch.setenv("CUSTOM_OPENAI_API_BASE", "https://llm.internal.corp/v1")
        monkeypatch.setenv("CUSTOM_OPENAI_API_KEY", "sk-" + "b" * 40)
        monkeypatch.delenv("CUSTOM_OPENAI_MODEL", raising=False)
        assert _method_is_configured(AuthMethod.CUSTOM_OPENAI_API) is False
        assert resolve_chain(Tier.HIGH, Credentials(methods=[AuthMethod.CUSTOM_OPENAI_API])) == []


def _transport(handler):
    return httpx.MockTransport(handler)


class TestPreflight:
    def test_explicit_remote_priority_does_not_block_on_local_fallback(self):
        def handler(request):
            return httpx.Response(503)

        inventory = SimpleNamespace(
            resolved_chain=[AuthMethod.OPENAI_API, AuthMethod.OLLAMA_LOCAL],
            priority_explicit=True,
        )
        report = preflight_model_configuration(
            transport=_transport(handler), inventory_fn=lambda: inventory
        )
        assert report.checked_methods == []
        assert len(report.warnings) == 1
        assert "Ollama fallback will likely fail" in report.warnings[0]

    def test_no_configured_method_fails_fast(self):
        with pytest.raises(ModelPreflightError, match="at least one model API key"):
            preflight_model_configuration(inventory_fn=lambda: SimpleNamespace(resolved_chain=()))

    def test_lmstudio_model_loaded_passes(self, monkeypatch):
        monkeypatch.setenv("LMSTUDIO_API_BASE", "http://localhost:1234/v1")
        monkeypatch.setenv("LMSTUDIO_MODEL", "qwen-coder")
        monkeypatch.setenv("DECEPTICON_AUTH_PRIORITY", "lmstudio_local")

        def handler(request):
            assert request.url.path == "/v1/models"
            return httpx.Response(200, json={"data": [{"id": "qwen-coder"}]})

        report = preflight_model_configuration(transport=_transport(handler))
        assert report.checked_methods == [AuthMethod.LMSTUDIO_LOCAL]
        assert report.discovered_models["lmstudio_local"] == ["qwen-coder"]

    def test_single_loaded_model_is_named_as_auto_select_hint(self):
        def handler(request):
            return httpx.Response(200, json={"data": [{"id": "only-model"}]})

        with pytest.raises(ModelPreflightError, match="Only one model is loaded: 'only-model'"):
            validate_local_model(
                AuthMethod.LMSTUDIO_LOCAL,
                base="http://localhost:1234/v1",
                model="missing-model",
                transport=_transport(handler),
            )

    def test_model_mismatch_lists_loaded_models(self):
        def handler(request):
            return httpx.Response(
                200, json={"models": [{"name": "llama3.2"}, {"name": "qwen3-coder:30b"}]}
            )

        with pytest.raises(ModelPreflightError, match="Loaded models: llama3.2, qwen3-coder:30b"):
            validate_local_model(
                AuthMethod.OLLAMA_LOCAL,
                base="http://localhost:11434",
                model="missing",
                transport=_transport(handler),
            )

    def test_server_unreachable_is_distinguished(self):
        def handler(request):
            raise httpx.ConnectError("refused", request=request)

        with pytest.raises(ModelPreflightError, match="server is not reachable"):
            validate_local_model(
                AuthMethod.LMSTUDIO_LOCAL,
                base="http://localhost:1234/v1",
                model="qwen-coder",
                transport=_transport(handler),
            )

    def test_skip_env_bypasses_endpoint_checks(self, monkeypatch):
        monkeypatch.setenv("DECEPTICON_SKIP_MODEL_PREFLIGHT", "1")
        report = preflight_model_configuration(
            inventory_fn=lambda: SimpleNamespace(resolved_chain=(AuthMethod.OLLAMA_LOCAL,))
        )
        assert report.warnings

    def test_skip_env_still_rejects_missing_provider(self, monkeypatch):
        monkeypatch.setenv("DECEPTICON_SKIP_MODEL_PREFLIGHT", "1")
        with pytest.raises(ModelPreflightError, match="No usable model provider"):
            preflight_model_configuration(inventory_fn=lambda: SimpleNamespace(resolved_chain=()))


class TestAuditFindings:
    def test_bedrock_real_akia_key_accepted(self, monkeypatch):
        monkeypatch.setenv("AWS_ACCESS_KEY_ID", "AKIA" + "A1" * 8)
        monkeypatch.setenv("AWS_SECRET_ACCESS_KEY", "s" * 40)
        assert _method_is_configured(AuthMethod.BEDROCK_API) is True

    def test_bedrock_placeholder_secret_rejected(self, monkeypatch):
        monkeypatch.setenv("AWS_ACCESS_KEY_ID", "AKIA" + "A1" * 8)
        monkeypatch.setenv("AWS_SECRET_ACCESS_KEY", "your-aws-secret-key-here")
        assert _method_is_configured(AuthMethod.BEDROCK_API) is False

    @pytest.mark.parametrize(
        ("method", "env"),
        [
            (
                AuthMethod.AZURE_API,
                {"AZURE_API_KEY": "k" * 40, "AZURE_API_BASE": "your-azure-endpoint-here"},
            ),
            (
                AuthMethod.AZURE_API,
                {
                    "AZURE_API_KEY": "k" * 40,
                    "AZURE_API_BASE": "https://<resource>.openai.azure.com",
                },
            ),
            (
                AuthMethod.VERTEX_API,
                {
                    "GOOGLE_APPLICATION_CREDENTIALS": "/home/user/.config/gcp/service-account.json",
                    "VERTEXAI_PROJECT": "your-gcp-project-id-here",
                },
            ),
            (
                AuthMethod.CLOUDFLARE_GATEWAY_API,
                {
                    "CLOUDFLARE_AI_GATEWAY_API_KEY": "k" * 40,
                    "CLOUDFLARE_AI_GATEWAY_API_BASE": "your-cloudflare-gateway-base-here",
                },
            ),
        ],
    )
    def test_placeholder_companion_field_disqualifies(self, monkeypatch, method, env):
        for name, value in env.items():
            monkeypatch.setenv(name, value)
        assert _method_is_configured(method) is False

    def test_oauth_placeholder_env_token_rejected(self, monkeypatch, tmp_path):
        monkeypatch.setenv("HOME", str(tmp_path))
        monkeypatch.setenv("DECEPTICON_AUTH_CLAUDE_CODE", "true")
        monkeypatch.setenv("ANTHROPIC_OAUTH_TOKEN", "your-claude-oauth-token-here")
        monkeypatch.setenv("CLAUDE_CODE_CREDENTIALS_PATH", str(tmp_path / "missing.json"))
        assert _method_is_configured(AuthMethod.ANTHROPIC_OAUTH) is False


@pytest.mark.parametrize("model", ["custom/", "CUSTOM/custom/", "custom/your-model"])
def test_custom_endpoint_rejects_empty_or_template_slug(monkeypatch, model: str) -> None:
    monkeypatch.setenv("CUSTOM_OPENAI_API_BASE", "https://llm.internal.corp/v1")
    monkeypatch.setenv("CUSTOM_OPENAI_API_KEY", "sk-" + "b" * 40)
    monkeypatch.setenv("CUSTOM_OPENAI_MODEL", model)
    assert not _method_is_configured(AuthMethod.CUSTOM_OPENAI_API)
    assert resolve_chain(Tier.HIGH, Credentials(methods=[AuthMethod.CUSTOM_OPENAI_API])) == []
