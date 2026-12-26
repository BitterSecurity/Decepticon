"""Unit tests for the LiteLLM custom OAuth handlers under ``config/``.

These modules live in the LiteLLM container's ``/app`` and import ``litellm``
at module level. The dev test env does not install LiteLLM (a runtime container
dep), so a minimal stub is injected before the handlers are loaded. The
handlers also do ``from oauth_token_store import ...`` by bare name, so the
``config/`` directory is placed on ``sys.path``.

Covered fixes:
  * B9  — codex refresh error must not leak raw token fields
  * B10 — copilot streaming must emit tool_calls + preserve finish_reason
  * B11 — grok streaming must emit tool_calls + preserve finish_reason
  * B13 — gemini must map ``finishReason`` instead of hardcoding ``"stop"``
"""

from __future__ import annotations

import importlib
import importlib.util
import json
import sys
import types
from pathlib import Path
from types import SimpleNamespace
from typing import Any

import pytest

_CONFIG_DIR = Path(__file__).resolve().parents[5] / "config"


# ── litellm stub ────────────────────────────────────────────────────────


class _StubLLMError(Exception):
    """Mimics litellm's exception API: keyword ``message`` becomes ``str()``."""

    def __init__(self, message: str = "", **kwargs: Any) -> None:
        self.message = message
        self.model = kwargs.get("model")
        self.llm_provider = kwargs.get("llm_provider")
        self.status_code = kwargs.get("status_code")
        super().__init__(message)


def _ensure_litellm_stub() -> Any:
    litellm = sys.modules.get("litellm")
    if litellm is None:
        litellm = types.ModuleType("litellm")
        sys.modules["litellm"] = litellm
    # Always (re)install the attributes the handlers need — a prior test module
    # may have registered a thinner stub.
    litellm.AuthenticationError = _StubLLMError
    litellm.RateLimitError = _StubLLMError
    litellm.APIError = _StubLLMError
    if not hasattr(litellm, "CustomLLM"):
        litellm.CustomLLM = type("CustomLLM", (object,), {})
    if not hasattr(litellm, "ModelResponse"):
        litellm.ModelResponse = type("ModelResponse", (object,), {})
    return litellm


_ensure_litellm_stub()
if str(_CONFIG_DIR) not in sys.path:
    sys.path.insert(0, str(_CONFIG_DIR))


def _ensure_real_oauth_token_store() -> None:
    # The handlers do ``from oauth_token_store import ...`` by bare name. Another
    # test module (test_claude_code_handler_cache_dedup) registers a *partial*
    # stub under that same bare name via ``sys.modules.setdefault``; under
    # ``pytest -n auto`` that stub can land in this worker first and shadow the
    # real module, so symbols like ``DEFAULT_JWT_SKEW_SECONDS`` go missing. Load
    # the real config module from file (it only needs the litellm stub above and
    # the installed httpx) so the handlers resolve against the complete module
    # regardless of collection order.
    existing = sys.modules.get("oauth_token_store")
    if existing is not None and getattr(existing, "__file__", None):
        return
    fake_httpx = sys.modules.get("httpx")
    if fake_httpx is not None and not getattr(fake_httpx, "__file__", None):
        del sys.modules["httpx"]
    spec = importlib.util.spec_from_file_location(
        "oauth_token_store", _CONFIG_DIR / "oauth_token_store.py"
    )
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules["oauth_token_store"] = module
    spec.loader.exec_module(module)


_ensure_real_oauth_token_store()


def _load(name: str) -> Any:
    _ensure_litellm_stub()
    _ensure_real_oauth_token_store()
    return importlib.import_module(name)


codex = _load("codex_chatgpt_handler")
claude = _load("claude_code_handler")
copilot = _load("copilot_handler")
grok = _load("grok_handler")
gemini = _load("gemini_handler")
perplexity = _load("perplexity_handler")


def _response(message: dict[str, Any], finish_reason: str = "stop") -> Any:
    """Build a minimal ModelResponse-like object for ``_response_to_chunks``."""
    usage = SimpleNamespace(prompt_tokens=3, completion_tokens=5, total_tokens=8)
    choice = {"index": 0, "message": message, "finish_reason": finish_reason}
    return SimpleNamespace(choices=[choice], usage=usage)


_TOOL_CALL = {
    "id": "call_1",
    "type": "function",
    "function": {"name": "run_shell", "arguments": '{"cmd": "ls"}'},
}


# ── B9: codex refresh must not leak raw token data ──────────────────────


class TestCodexRefreshNoSecretLeak:
    def test_missing_fields_message_lists_names_not_values(self, monkeypatch) -> None:
        # Response is missing access_token / id_token but carries a secret
        # refresh_token. The error must name the missing fields only.
        secret = "SECRET-REFRESH-VALUE-do-not-leak"
        monkeypatch.setattr(
            codex,
            "oauth_refresh_request",
            lambda *a, **k: {"refresh_token": secret, "scope": "openid"},
        )
        with pytest.raises(codex.litellm.AuthenticationError) as exc:
            codex._refresh_tokens({"tokens": {"refresh_token": "old-refresh"}})
        message = exc.value.message
        assert "access_token" in message
        assert "id_token" in message
        assert secret not in message
        assert "refresh_token" not in message

    def test_partial_response_names_only_the_absent_field(self, monkeypatch) -> None:
        # access_token present, id_token missing → only id_token reported.
        monkeypatch.setattr(
            codex,
            "oauth_refresh_request",
            lambda *a, **k: {"access_token": "AT", "refresh_token": "SECRET"},
        )
        with pytest.raises(codex.litellm.AuthenticationError) as exc:
            codex._refresh_tokens({"tokens": {"refresh_token": "old"}})
        message = exc.value.message
        assert "id_token" in message
        assert "access_token" not in message
        assert "SECRET" not in message


# ── B10 / B11: streaming must preserve tool calls + finish_reason ───────


@pytest.mark.parametrize(
    "handler", [copilot.copilot_handler_instance, grok.grok_sub_handler_instance]
)
class TestStreamingToolCalls:
    def test_tool_calls_are_emitted_not_dropped(self, handler) -> None:
        resp = _response(
            {"role": "assistant", "content": "", "tool_calls": [_TOOL_CALL]},
            finish_reason="tool_calls",
        )
        chunks = handler._response_to_chunks(resp)
        tool_chunks = [c for c in chunks if c["tool_use"] is not None]
        assert len(tool_chunks) == 1
        assert tool_chunks[0]["tool_use"]["function"]["name"] == "run_shell"
        assert tool_chunks[0]["finish_reason"] == "tool_calls"
        assert tool_chunks[0]["is_finished"] is True

    def test_text_then_tool_call_ordering(self, handler) -> None:
        resp = _response(
            {"role": "assistant", "content": "thinking", "tool_calls": [_TOOL_CALL]},
            finish_reason="tool_calls",
        )
        chunks = handler._response_to_chunks(resp)
        assert chunks[0]["text"] == "thinking"
        assert chunks[0]["tool_use"] is None
        assert chunks[0]["is_finished"] is False
        assert chunks[-1]["tool_use"] is not None

    def test_finish_reason_is_preserved_for_plain_text(self, handler) -> None:
        # A truncated completion must not be reported as a clean "stop".
        resp = _response({"role": "assistant", "content": "partial"}, finish_reason="length")
        chunks = handler._response_to_chunks(resp)
        assert len(chunks) == 1
        assert chunks[0]["finish_reason"] == "length"
        assert chunks[0]["text"] == "partial"
        assert chunks[0]["tool_use"] is None


# ── B13: gemini finishReason mapping ────────────────────────────────────


class TestGeminiFinishReason:
    @pytest.mark.parametrize(
        ("reason", "expected"),
        [
            ("STOP", "stop"),
            ("MAX_TOKENS", "length"),
            ("SAFETY", "content_filter"),
            ("RECITATION", "content_filter"),
            ("OTHER", "stop"),
            (None, "stop"),
            ("", "stop"),
        ],
    )
    def test_map_finish_reason(self, reason, expected) -> None:
        assert gemini._map_finish_reason(reason) == expected


# ── error-proofing: brittle provider-response parsing ───────────────────


class _ParseResp:
    """Minimal httpx.Response stand-in for handler parsing paths."""

    def __init__(self, status_code=200, json_data=None, text="", raise_json=False):
        self.status_code = status_code
        self._json_data = json_data
        self.text = text
        self._raise_json = raise_json

    def raise_for_status(self):
        if self.status_code >= 400:
            import httpx

            raise httpx.HTTPStatusError(
                "err", request=httpx.Request("GET", "https://example.test"), response=self
            )

    def json(self):
        if self._raise_json:
            raise ValueError("Expecting value")
        return self._json_data


class TestCopilotMintHardening:
    def test_missing_token_raises_actionable_error_without_leaking_source(self, monkeypatch):
        secret = "gho_SUPER_SECRET_SOURCE_TOKEN"
        monkeypatch.setattr(
            copilot, "_http_post", lambda *a, **k: _ParseResp(200, {"expires_at": 123})
        )
        with pytest.raises(copilot.litellm.AuthenticationError) as exc:
            copilot._mint_copilot_token(secret)
        assert "subscription" in exc.value.message.lower()
        assert secret not in exc.value.message

    def test_non_json_mint_response_degrades_cleanly(self, monkeypatch):
        monkeypatch.setattr(
            copilot,
            "_http_post",
            lambda *a, **k: _ParseResp(200, raise_json=True, text="<html>gateway</html>"),
        )
        with pytest.raises(copilot.litellm.AuthenticationError):
            copilot._mint_copilot_token("gho_x")

    def test_garbage_expires_at_does_not_crash(self, monkeypatch):
        monkeypatch.setattr(
            copilot,
            "_http_post",
            lambda *a, **k: _ParseResp(200, {"token": "ct", "expires_at": "not-a-number"}),
        )
        minted = copilot._mint_copilot_token("gho_x")
        assert minted["copilot_token"] == "ct"
        assert minted["expires_at"] == 0


class TestGeminiRefreshHardening:
    def test_missing_access_token_raises_without_leaking_refresh(self, monkeypatch):
        secret = "REFRESH-SECRET-do-not-leak"
        monkeypatch.setattr(
            gemini, "oauth_refresh_request", lambda *a, **k: {"expires_in": 3600, "scope": "x"}
        )
        with pytest.raises(gemini.litellm.AuthenticationError) as exc:
            gemini._refresh_google_token({"refreshToken": secret})
        assert "access_token" in exc.value.message
        assert secret not in exc.value.message


@pytest.mark.parametrize(
    ("mod", "fn"),
    [
        (grok, "_exchange_session_for_access"),
        (perplexity, "_exchange_session_for_access"),
    ],
)
class TestSessionExchangeHardening:
    def test_rejected_cookie_raises_auth_error_not_raw_traceback(self, monkeypatch, mod, fn):
        session = "SESSION-COOKIE-SECRET"
        monkeypatch.setattr(mod.httpx, "get", lambda *a, **k: _ParseResp(401, text="unauthorized"))
        with pytest.raises(mod.litellm.AuthenticationError) as exc:
            getattr(mod, fn)(session)
        assert "401" in exc.value.message
        assert session not in exc.value.message

    def test_non_json_session_response_degrades_cleanly(self, monkeypatch, mod, fn):
        monkeypatch.setattr(
            mod.httpx, "get", lambda *a, **k: _ParseResp(200, raise_json=True, text="not json")
        )
        with pytest.raises(mod.litellm.AuthenticationError):
            getattr(mod, fn)("SESSION")


@pytest.mark.parametrize(
    ("mod", "handler", "model"),
    [
        (copilot, copilot.copilot_handler_instance, "copilot/gpt-5"),
        (grok, grok.grok_sub_handler_instance, "grok-sub/grok-4.3"),
        (gemini, gemini.gemini_sub_handler_instance, "gemini-sub/gemini-2.5-pro"),
        (perplexity, perplexity.perplexity_sub_handler_instance, "pplx-sub/sonar-pro"),
    ],
)
class TestCompletionMalformedResponse:
    def test_non_json_200_raises_api_error(self, monkeypatch, mod, handler, model):
        monkeypatch.setattr(
            mod,
            "with_retry_on_401",
            lambda send, **k: _ParseResp(200, raise_json=True, text="<html>oops</html>"),
        )
        with pytest.raises(mod.litellm.APIError):
            handler.completion(model=model, messages=[{"role": "user", "content": "hi"}])

    def test_non_dict_json_200_raises_api_error(self, monkeypatch, mod, handler, model):
        monkeypatch.setattr(
            mod,
            "with_retry_on_401",
            lambda send, **k: _ParseResp(200, json_data=["not", "an", "object"]),
        )
        with pytest.raises(mod.litellm.APIError):
            handler.completion(model=model, messages=[{"role": "user", "content": "hi"}])


# ── Claude refresh hardening: malformed refresh response ────────────────


class _FakeResp:
    def __init__(self, status_code: int, payload: Any = None, text: str = "") -> None:
        self.status_code = status_code
        self._payload = payload
        self.text = text
        self.headers: dict[str, str] = {}

    def json(self) -> Any:
        if isinstance(self._payload, Exception):
            raise self._payload
        return self._payload


class TestClaudeRefreshHardening:
    def test_preserves_host_credential_document(self, tmp_path, monkeypatch) -> None:
        path = tmp_path / "credentials.json"
        original = {"accessToken": "sk-ant-oat01-original", "refreshToken": "original"}
        document = {
            "claudeAiOauth": {**original, "subscriptionType": "test"},
            "other": {"keep": True},
        }
        path.write_text(json.dumps(document))
        monkeypatch.setattr(claude, "CREDENTIALS_PATH", path)
        monkeypatch.setattr(claude._credentials_cache, "replace", lambda *_: None)
        monkeypatch.setattr(
            claude,
            "oauth_refresh_request",
            lambda *_a, **_kw: {"access_token": "sk-ant-oat01-updated", "refresh_token": "updated"},
        )

        refreshed = claude._refresh_token(original)
        assert refreshed["expiresAt"] > 10**12
        reread = json.loads(path.read_text())
        assert reread == {
            "claudeAiOauth": {"subscriptionType": "test", **refreshed},
            "other": {"keep": True},
        }
        assert claude._load_credentials_from_disk(path)["refreshToken"] == "updated"

    @pytest.mark.parametrize("removed", [False, True])
    def test_changed_visible_login_is_not_overwritten(self, tmp_path, monkeypatch, removed) -> None:
        path = tmp_path / "credentials.json"
        original = {"accessToken": "sk-ant-oat01-original", "refreshToken": "original"}
        replacement = {"accessToken": "sk-ant-oat01-relogin", "refreshToken": "relogin"}
        path.write_text(json.dumps({"claudeAiOauth": original}))
        monkeypatch.setattr(claude, "CREDENTIALS_PATH", path)
        monkeypatch.setattr(
            claude,
            "_credentials_cache",
            claude.FileBackedCache(path, claude._load_credentials_from_disk),
        )
        assert claude._credentials_cache.get() == original

        def refresh(*_args, **_kwargs):
            if removed:
                path.unlink()
            else:
                updated = tmp_path / "new-login.json"
                updated.write_text(json.dumps({"claudeAiOauth": replacement}))
                updated.replace(path)
            return {"access_token": "sk-ant-oat01-stale", "refresh_token": "stale"}

        monkeypatch.setattr(claude, "oauth_refresh_request", refresh)
        if removed:
            with pytest.raises(claude.litellm.AuthenticationError, match="changed during refresh"):
                claude._refresh_token(original)
            assert not path.exists()
        else:
            assert claude._refresh_token(original) == replacement
            assert claude._credentials_cache.get() == replacement
            assert json.loads(path.read_text()) == {"claudeAiOauth": replacement}

    def test_missing_access_token_raises_clean_auth_error(self, tmp_path, monkeypatch) -> None:
        monkeypatch.setattr(claude, "CREDENTIALS_PATH", tmp_path / "absent.json")
        # A refresh response without access_token must not blow up with a
        # raw KeyError, and must never echo the token payload back.
        secret = "sk-ant-oat01-LEAKED-REFRESH"
        monkeypatch.setattr(
            claude,
            "oauth_refresh_request",
            lambda *a, **k: {"refresh_token": secret, "expires_in": 3600},
        )
        with pytest.raises(claude.litellm.AuthenticationError) as exc:
            claude._refresh_token({"refreshToken": "old"})
        message = exc.value.message
        assert "access_token" in message
        assert secret not in message

    def test_null_expires_in_and_scope_do_not_crash(self, tmp_path, monkeypatch) -> None:
        monkeypatch.setattr(claude, "CREDENTIALS_PATH", tmp_path / "absent.json")
        # expires_in / scope arriving as null must not raise TypeError /
        # AttributeError; defaults apply.
        monkeypatch.setattr(
            claude,
            "oauth_refresh_request",
            lambda *a, **k: {
                "access_token": "sk-ant-oat01-new",
                "expires_in": None,
                "scope": None,
            },
        )
        monkeypatch.setattr(claude, "write_json_atomic", lambda *a, **k: True)
        monkeypatch.setattr(claude._credentials_cache, "replace", lambda *a, **k: None)
        new = claude._refresh_token({"refreshToken": "old"})
        assert new["accessToken"] == "sk-ant-oat01-new"
        assert new["scopes"] == []
        assert isinstance(new["expiresAt"], int)
        # refreshToken falls back to the prior value when absent from response.
        assert new["refreshToken"] == "old"


# ── Claude completion: brittle provider-response parsing ─────────────────


class TestClaudeCompletionParsing:
    def _patch_send(self, monkeypatch, resp) -> None:
        monkeypatch.setattr(claude, "with_retry_on_401", lambda send: resp)

    def test_non_json_200_body_raises_api_error_not_traceback(self, monkeypatch) -> None:
        import json as _json

        resp = _FakeResp(
            200, payload=_json.JSONDecodeError("x", "<html>", 0), text="<html>oops</html>"
        )
        self._patch_send(monkeypatch, resp)
        with pytest.raises(claude.litellm.APIError):
            claude.claude_code_handler_instance.completion(
                model="auth/claude-x", messages=[{"role": "user", "content": "hi"}]
            )

    def test_null_content_and_usage_do_not_crash(self, monkeypatch) -> None:
        # content/usage explicitly null must not raise TypeError on iteration
        # or token arithmetic.
        captured: dict[str, Any] = {}

        class _DummyModelResponse:
            def __init__(self, **kwargs: Any) -> None:
                captured.update(kwargs)

        monkeypatch.setattr(claude, "ModelResponse", _DummyModelResponse)
        resp = _FakeResp(
            200,
            payload={"content": None, "usage": None, "stop_reason": "end_turn", "id": "msg_1"},
        )
        self._patch_send(monkeypatch, resp)
        claude.claude_code_handler_instance.completion(
            model="auth/claude-x", messages=[{"role": "user", "content": "hi"}]
        )
        assert captured["usage"]["total_tokens"] == 0
        assert captured["choices"][0]["message"]["content"] is None

    def test_tool_use_block_missing_name_does_not_keyerror(self, monkeypatch) -> None:
        captured: dict[str, Any] = {}

        class _DummyModelResponse:
            def __init__(self, **kwargs: Any) -> None:
                captured.update(kwargs)

        monkeypatch.setattr(claude, "ModelResponse", _DummyModelResponse)
        resp = _FakeResp(
            200,
            payload={
                "content": [{"type": "tool_use", "id": "t1", "input": {"a": 1}}],
                "usage": {"input_tokens": 2, "output_tokens": 3},
                "stop_reason": "tool_use",
            },
        )
        self._patch_send(monkeypatch, resp)
        claude.claude_code_handler_instance.completion(
            model="auth/claude-x", messages=[{"role": "user", "content": "hi"}]
        )
        tool_calls = captured["choices"][0]["message"]["tool_calls"]
        assert tool_calls[0]["function"]["name"] == ""
        assert captured["choices"][0]["finish_reason"] == "tool_calls"

    def test_refusal_surfaces_as_content_filter_with_stop_details(self, monkeypatch) -> None:
        captured: dict[str, Any] = {}

        class _DummyModelResponse:
            def __init__(self, **kwargs: Any) -> None:
                captured.update(kwargs)

        monkeypatch.setattr(claude, "ModelResponse", _DummyModelResponse)
        stop_details = {"type": "refusal", "category": "cyber", "explanation": "declined"}
        resp = _FakeResp(
            200,
            payload={
                "content": [],
                "usage": {"input_tokens": 2, "output_tokens": 0},
                "stop_reason": "refusal",
                "stop_details": stop_details,
            },
        )
        self._patch_send(monkeypatch, resp)
        claude.claude_code_handler_instance.completion(
            model="auth/claude-x", messages=[{"role": "user", "content": "hi"}]
        )
        choice = captured["choices"][0]
        assert choice["finish_reason"] == "content_filter"
        assert choice["provider_specific_fields"] == {"stop_details": stop_details}


# ── Codex input parsing: object-form tool_calls ─────────────────────────


class TestCodexResponsesInput:
    def test_object_form_tool_call_does_not_attributeerror(self) -> None:
        class _Fn:
            name = "run_shell"
            arguments = '{"cmd": "ls"}'

        class _TC:
            id = "call_obj"
            function = _Fn()

        msg = {"role": "assistant", "tool_calls": [_TC()]}
        items, _instr = codex._responses_input([msg])
        fc = [i for i in items if i.get("type") == "function_call"]
        assert len(fc) == 1
        assert fc[0]["call_id"] == "call_obj"
        assert fc[0]["name"] == "run_shell"
        assert fc[0]["arguments"] == '{"cmd": "ls"}'


# ── Codex stream error classification ───────────────────────────────────


class TestCodexCompletedPayloadErrors:
    def test_null_error_does_not_surface_literal_none(self) -> None:
        sse = 'data: {"type": "error", "error": null}\n'
        resp = _FakeResp(200, text=sse)
        with pytest.raises(codex.litellm.APIError) as exc:
            codex._completed_payload(resp)
        assert exc.value.message != "None"

    def test_error_dict_without_message_is_serialized(self) -> None:
        sse = 'data: {"type": "response.failed", "response": {"error": {"code": "boom"}}}\n'
        resp = _FakeResp(200, text=sse)
        with pytest.raises(codex.litellm.APIError) as exc:
            codex._completed_payload(resp)
        assert "boom" in exc.value.message

    def test_empty_stream_uses_fallback_message(self) -> None:
        resp = _FakeResp(200, text="")
        with pytest.raises(codex.litellm.APIError) as exc:
            codex._completed_payload(resp)
        assert "completed" in exc.value.message.lower()


# ── Reasoning params: adaptive thinking + effort + output caps ──────────


class TestClaudeReasoningParams:
    def test_opus_default_adaptive_xhigh(self) -> None:
        out = claude._reasoning_params("claude-opus-4-8", {})
        assert out["thinking"] == {"type": "adaptive"}
        assert out["output_config"] == {"effort": "xhigh"}

    def test_sonnet5_default_adaptive_medium(self) -> None:
        out = claude._reasoning_params("claude-sonnet-5", {})
        assert out["thinking"] == {"type": "adaptive"}
        assert out["output_config"] == {"effort": "medium"}

    def test_non_reasoner_gets_nothing(self) -> None:
        # haiku errors on output_config.effort — must stay thinking-off.
        assert claude._reasoning_params("claude-haiku-4-5", {}) == {}

    def test_caller_thinking_wins(self) -> None:
        out = claude._reasoning_params("claude-sonnet-5", {"thinking": {"type": "disabled"}})
        assert out["thinking"] == {"type": "disabled"}

    def test_reasoning_effort_alias_overrides_default(self) -> None:
        out = claude._reasoning_params("claude-opus-4-8", {"reasoning_effort": "low"})
        assert out["output_config"] == {"effort": "low"}

    def test_output_config_effort_overrides_default(self) -> None:
        out = claude._reasoning_params("claude-sonnet-5", {"output_config": {"effort": "high"}})
        assert out["output_config"] == {"effort": "high"}

    def test_env_override(self, monkeypatch) -> None:
        monkeypatch.setenv("DECEPTICON_CLAUDE_EFFORT_CLAUDE_SONNET_5", "high")
        out = claude._reasoning_params("claude-sonnet-5", {})
        assert out["output_config"] == {"effort": "high"}

    def test_caller_thinking_on_non_reasoner_sets_effort_default_absent(self) -> None:
        # An explicit thinking on a non-mapped model: thinking honored, no
        # per-model effort default to apply.
        out = claude._reasoning_params("claude-sonnet-4-6", {"thinking": {"type": "adaptive"}})
        assert out["thinking"] == {"type": "adaptive"}
        assert "output_config" not in out


class TestCodexReasoningBody:
    def _body(self, opts):
        return codex._request_body("auth/gpt-5.5", [{"role": "user", "content": "hi"}], opts)

    def test_default_reasoning_medium(self) -> None:
        body = self._body({})
        assert body["reasoning"] == {"effort": "medium"}

    def test_no_max_output_tokens(self) -> None:
        # The ChatGPT Codex backend rejects ``max_output_tokens`` (400
        # "Unsupported parameter", verified 2026-07-13) — the handler must
        # never send it, even when the caller supplies ``max_tokens``.
        assert "max_output_tokens" not in self._body({})
        assert "max_output_tokens" not in self._body({"max_tokens": 8000})

    def test_caller_reasoning_object_wins(self) -> None:
        body = self._body({"reasoning": {"effort": "high"}})
        assert body["reasoning"] == {"effort": "high"}

    def test_reasoning_effort_alias(self) -> None:
        body = self._body({"reasoning_effort": "xhigh"})
        assert body["reasoning"] == {"effort": "xhigh"}

    def test_env_effort_override(self, monkeypatch) -> None:
        monkeypatch.setenv("DECEPTICON_GPT_EFFORT", "low")
        assert self._body({})["reasoning"] == {"effort": "low"}


class TestGrokCLISubscription:
    def test_cli_store_prefers_subscription_key(self, tmp_path, monkeypatch) -> None:
        path = tmp_path / "auth.json"
        path.write_text(
            json.dumps(
                {
                    "xai::api_key": {"key": "api-key-should-be-skipped", "auth_mode": "api_key"},
                    "https://auth.x.ai::b1a00492-073a-47ea-816f-4c329264a828": {
                        "key": "subscription-session",
                        "refresh_token": "refresh",
                        "expires_at": "2099-01-01T00:00:00Z",
                    },
                }
            )
        )
        monkeypatch.setenv("GROK_AUTH_PATH", str(path))
        monkeypatch.delenv("GROK_ACCESS_TOKEN", raising=False)
        monkeypatch.delenv("GROK_SESSION_TOKEN", raising=False)
        grok._cli_auth_cache.invalidate()
        grok._refreshed_cli = None
        assert grok.get_grok_access_token() == "subscription-session"

    def _expired_store(self, tmp_path, monkeypatch) -> None:
        path = tmp_path / "auth.json"
        entry = {"key": "old", "refresh_token": "r1", "expires_at": "2000-01-01T00:00:00Z"}
        path.write_text(json.dumps({grok.GROK_CLI_SCOPE: entry}))
        monkeypatch.setenv("GROK_AUTH_PATH", str(path))
        monkeypatch.delenv("GROK_ACCESS_TOKEN", raising=False)
        monkeypatch.delenv("GROK_SESSION_TOKEN", raising=False)
        # Stands in for the read-only mount.
        monkeypatch.setattr(grok, "write_json_atomic", lambda *_args: False)
        monkeypatch.setattr(grok, "_refreshed_cli", None)
        grok._cli_auth_cache.invalidate()

    def test_forced_refresh_uses_the_rotated_token(self, tmp_path, monkeypatch) -> None:
        self._expired_store(tmp_path, monkeypatch)
        sent: list[str] = []

        def fake_refresh(_url: str, payload: dict[str, str], **_kwargs: Any) -> dict[str, Any]:
            sent.append(payload["refresh_token"])
            return {"access_token": "new", "refresh_token": "r2", "expires_in": 3600}

        monkeypatch.setattr(grok, "oauth_refresh_request", fake_refresh)
        grok.get_grok_access_token()
        grok.get_grok_access_token(force_refresh=True)
        assert sent == ["r1", "r2"]

    def test_failed_cli_refresh_falls_back_to_env_token(self, tmp_path, monkeypatch) -> None:
        self._expired_store(tmp_path, monkeypatch)
        monkeypatch.setenv("GROK_ACCESS_TOKEN", "from-env")

        def reject(*_args: Any, **_kwargs: Any) -> dict[str, Any]:
            raise grok.litellm.AuthenticationError(
                message="invalid_grant", model="grok-sub", llm_provider="grok-sub"
            )

        monkeypatch.setattr(grok, "oauth_refresh_request", reject)
        assert grok.get_grok_access_token() == "from-env"

    def test_proxy_request_uses_cli_headers_and_stream(self, monkeypatch) -> None:
        captured: dict[str, Any] = {}

        def fake_post(url: str, **kwargs: Any) -> Any:
            captured["url"] = url
            captured["headers"] = kwargs.get("headers")
            captured["json"] = kwargs.get("json")
            return _ParseResp(
                200,
                {
                    "id": "chatcmpl-test",
                    "choices": [
                        {
                            "index": 0,
                            "message": {"role": "assistant", "content": "ok"},
                            "finish_reason": "stop",
                        }
                    ],
                    "usage": {},
                },
            )

        class _ModelResponse:
            def __init__(self, **kwargs: Any) -> None:
                self.__dict__.update(kwargs)

        monkeypatch.setattr(grok, "get_grok_access_token", lambda force_refresh=False: "session")
        monkeypatch.setattr(grok, "_http_post", fake_post)
        monkeypatch.setattr(grok, "ModelResponse", _ModelResponse)
        monkeypatch.setattr(
            grok,
            "with_retry_on_401",
            lambda send, **k: send(False),
        )
        grok.grok_sub_handler_instance.completion(
            model="grok-sub/grok-4.3",
            messages=[{"role": "user", "content": "hi"}],
            api_base="https://api.x.ai",
        )
        assert captured["url"] == "https://cli-chat-proxy.grok.com/v1/chat/completions"
        assert captured["headers"]["X-XAI-Token-Auth"] == "xai-grok-cli"
        assert captured["headers"]["x-grok-model-override"] == "grok-4.3"
        assert captured["json"]["stream"] is True
        assert "api.x.ai" not in captured["url"]

    def test_stream_chunks_assemble_text(self) -> None:
        payload = grok._completion_from_sse(
            "\n".join(
                [
                    'data: {"id":"chatcmpl-1","choices":[{"delta":{"content":"Hel"}}]}',
                    'data: {"choices":[{"delta":{"content":"lo"},"finish_reason":"stop"}]}',
                    "data: [DONE]",
                ]
            ),
            "grok-4.3",
            200,
        )
        assert payload["choices"][0]["message"]["content"] == "Hello"
