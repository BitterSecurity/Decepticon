"""LiteLLM custom handler for Grok subscription authentication.

The official Grok CLI store is the primary credential:
``~/.grok/auth.json`` (or ``GROK_AUTH_PATH`` / ``GROK_HOME``). A host-side
``grok login`` is visible to LiteLLM through the same Compose mount pattern
as Codex and Claude Code.

Fallbacks, kept for existing installs:
  - ``GROK_ACCESS_TOKEN``
  - ``GROK_SESSION_TOKEN``
  - ``~/.config/grok/tokens.json``

Subscription inference goes to the Grok CLI chat proxy
(``https://cli-chat-proxy.grok.com/v1/chat/completions``), not the
pay-as-you-go ``api.x.ai`` developer API.

Model names: grok-sub/grok-4.7, grok-sub/grok-4.6, etc.
The slug after ``grok-sub/`` is forwarded as the upstream model id and as
``x-grok-model-override``.
"""

from __future__ import annotations

import json
import logging
import os
import threading
import time
from collections.abc import AsyncIterator, Iterator
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

import httpx
import litellm
from http_client import post as _http_post
from litellm import CustomLLM, ModelResponse
from oauth_token_store import (
    DEFAULT_REFRESH_BUFFER_SECONDS,
    FileBackedCache,
    is_jwt_expired,
    is_timestamp_expired,
    oauth_refresh_request,
    read_json_file,
    with_retry_on_401,
    write_json_atomic,
)

_log = logging.getLogger(__name__)

GROK_OAUTH_ISSUER = "https://auth.x.ai"
GROK_OAUTH_CLIENT_ID = "b1a00492-073a-47ea-816f-4c329264a828"
GROK_CLI_SCOPE = f"{GROK_OAUTH_ISSUER}::{GROK_OAUTH_CLIENT_ID}"
GROK_API_KEY_SCOPE = "xai::api_key"
LEGACY_WEB_LOGIN_SCOPE = "https://accounts.x.ai/sign-in"
GROK_CLI_PROXY_BASE = "https://cli-chat-proxy.grok.com/v1"
GROK_CLI_CLIENT_VERSION = "1.0.120"

GROK_TOKENS_PATH = Path(
    os.environ.get(
        "GROK_TOKENS_PATH",
        os.path.expanduser("~/.config/grok/tokens.json"),
    )
)


def _grok_auth_path() -> Path:
    explicit = os.environ.get("GROK_AUTH_PATH", "").strip()
    if explicit:
        return Path(explicit).expanduser()
    grok_home = os.environ.get("GROK_HOME", "").strip()
    if grok_home:
        return Path(grok_home).expanduser() / "auth.json"
    return Path(os.path.expanduser("~/.grok/auth.json"))


_cli_auth_cache = FileBackedCache(_grok_auth_path(), read_json_file)
_legacy_file_cache = FileBackedCache(GROK_TOKENS_PATH, read_json_file)
# The mount is read-only, so a rotated refresh token may exist only here.
_refreshed_cli: dict[str, Any] | None = None
_refreshed_from: str | None = None  # on-disk refresh token it descends from
_cli_lock = threading.Lock()


def _parse_expires_at(value: Any) -> float | None:
    if value is None or value == "":
        return None
    if isinstance(value, (int, float)):
        return float(value)
    if isinstance(value, str):
        text = value.strip()
        if not text:
            return None
        try:
            return float(text)
        except ValueError:
            pass
        try:
            stamp = datetime.fromisoformat(text.replace("Z", "+00:00"))
        except ValueError:
            return None
        if stamp.tzinfo is None:
            stamp = stamp.replace(tzinfo=UTC)
        return stamp.timestamp()
    return None


def _session_entry(store: dict[str, Any]) -> tuple[str, dict[str, Any]] | None:
    preferred = store.get(GROK_CLI_SCOPE)
    if isinstance(preferred, dict) and preferred.get("key"):
        mode = str(preferred.get("auth_mode") or "oidc")
        if mode != "api_key":
            return GROK_CLI_SCOPE, preferred
    legacy = store.get(LEGACY_WEB_LOGIN_SCOPE)
    if isinstance(legacy, dict) and legacy.get("key"):
        return LEGACY_WEB_LOGIN_SCOPE, legacy
    for scope, entry in store.items():
        if scope == GROK_API_KEY_SCOPE:
            continue
        if not isinstance(entry, dict) or not entry.get("key"):
            continue
        if str(entry.get("auth_mode") or "") == "api_key":
            continue
        return str(scope), entry
    return None


def _cli_session_expired(entry: dict[str, Any]) -> bool:
    expires_at = _parse_expires_at(entry.get("expires_at"))
    if expires_at is not None:
        return is_timestamp_expired(expires_at, buffer_seconds=DEFAULT_REFRESH_BUFFER_SECONDS)
    key = entry.get("key")
    if isinstance(key, str) and key.count(".") >= 2:
        return is_jwt_expired(key)
    return False


def _refresh_cli_session(
    store: dict[str, Any], scope: str, entry: dict[str, Any]
) -> dict[str, Any]:
    global _refreshed_cli, _refreshed_from
    on_disk = store[scope].get("refresh_token")
    refresh_token = entry.get("refresh_token")
    if not isinstance(refresh_token, str) or not refresh_token:
        raise litellm.AuthenticationError(
            message="Grok CLI credentials have no refresh token. Run 'grok login'.",
            model="grok-sub",
            llm_provider="grok-sub",
        )
    client_id = entry.get("oidc_client_id") or GROK_OAUTH_CLIENT_ID
    issuer = str(entry.get("oidc_issuer") or GROK_OAUTH_ISSUER).rstrip("/")
    payload = {
        "grant_type": "refresh_token",
        "refresh_token": refresh_token,
        "client_id": client_id,
    }
    for field in ("principal_type", "principal_id"):
        value = entry.get(field)
        if isinstance(value, str) and value:
            payload[field] = value
    data = oauth_refresh_request(
        f"{issuer}/oauth2/token",
        payload,
        json_body=False,
        provider_label="grok-sub",
    )
    access_token = data.get("access_token")
    if not access_token:
        raise litellm.AuthenticationError(
            message="Grok CLI refresh response missing fields: access_token",
            model="grok-sub",
            llm_provider="grok-sub",
        )
    updated = dict(entry)
    updated["key"] = access_token
    if data.get("refresh_token"):
        updated["refresh_token"] = data["refresh_token"]
    expires_in = data.get("expires_in")
    if isinstance(expires_in, (int, float)) and expires_in > 0:
        updated["expires_at"] = (
            datetime.fromtimestamp(time.time() + float(expires_in), tz=UTC)
            .isoformat()
            .replace("+00:00", "Z")
        )
    store = dict(store)
    store[scope] = updated
    try:
        if write_json_atomic(_grok_auth_path(), store):
            _cli_auth_cache.replace(store)
        else:
            _log.info(
                "Grok CLI credential mount is read-only; using the refreshed session in memory"
            )
    except OSError:
        _log.info("Grok CLI credential mount is read-only; using the refreshed session in memory")
    _refreshed_cli = updated
    _refreshed_from = on_disk
    return updated


def _cli_store() -> dict[str, Any] | None:
    path = _grok_auth_path()
    if _cli_auth_cache._path != path:
        _cli_auth_cache._path = path
        _cli_auth_cache.invalidate()
    return _cli_auth_cache.get()


def _cli_access_token(force_refresh: bool = False) -> str | None:
    # Parallel agents must not send the same single-use refresh token twice.
    with _cli_lock:
        return _cli_access_token_locked(force_refresh)


def _cli_access_token_locked(force_refresh: bool) -> str | None:
    global _refreshed_cli
    store = _cli_store()
    if not store:
        return None
    found = _session_entry(store)
    if found is None:
        return None
    scope, entry = found
    if _refreshed_cli:
        if entry.get("refresh_token") == _refreshed_from:
            entry = _refreshed_cli
        else:
            _refreshed_cli = None  # the host logged in again
    if force_refresh or _cli_session_expired(entry):
        entry = _refresh_cli_session(store, scope, entry)
    token = entry.get("key")
    return token if isinstance(token, str) and token else None


def _exchange_session_for_access(session_token: str) -> dict[str, Any]:
    try:
        resp = httpx.get(
            "https://grok.x.ai/api/auth/session",
            cookies={"auth_token": session_token},
            headers={
                "user-agent": "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36"
            },
            timeout=30,
            follow_redirects=True,
        )
        resp.raise_for_status()
        data = resp.json()
    except httpx.HTTPStatusError as exc:
        raise litellm.AuthenticationError(
            message=(
                f"Grok session exchange was rejected (HTTP {exc.response.status_code}). "
                "Run 'grok login'."
            ),
            model="grok-sub",
            llm_provider="grok-sub",
        ) from exc
    except (httpx.HTTPError, ValueError) as exc:
        raise litellm.AuthenticationError(
            message=f"Grok session exchange failed: {exc}. Run 'grok login'.",
            model="grok-sub",
            llm_provider="grok-sub",
        ) from exc

    if not isinstance(data, dict):
        raise litellm.AuthenticationError(
            message="Grok session exchange returned an unexpected response shape. Run 'grok login'.",
            model="grok-sub",
            llm_provider="grok-sub",
        )

    access_token = data.get("accessToken") or data.get("token")
    if not access_token:
        raise litellm.AuthenticationError(
            message="Grok session exchange failed. Run 'grok login'.",
            model="grok-sub",
            llm_provider="grok-sub",
        )

    tokens = {
        "accessToken": access_token,
        "sessionToken": session_token,
        "expiresAt": int(time.time()) + 3600,
        "source": "session_exchange",
    }
    try:
        write_json_atomic(GROK_TOKENS_PATH, tokens)
        _legacy_file_cache.replace(tokens)
    except OSError:
        _log.info("Legacy Grok token file is not writable; using the exchanged session in memory")
    return tokens


def _legacy_access_token(force_refresh: bool = False) -> str | None:
    access_token = os.environ.get("GROK_ACCESS_TOKEN", "").strip()
    if access_token:
        return access_token

    session_token = os.environ.get("GROK_SESSION_TOKEN", "").strip()
    if session_token:
        tokens: dict[str, Any] | None = {
            "sessionToken": session_token,
            "accessToken": None,
            "expiresAt": 0,
            "source": "session",
        }
    else:
        tokens = _legacy_file_cache.get()
    if not tokens:
        return None
    if not tokens.get("accessToken") and tokens.get("sessionToken"):
        tokens = _exchange_session_for_access(tokens["sessionToken"])
    expired = is_timestamp_expired(
        tokens.get("expiresAt"), buffer_seconds=DEFAULT_REFRESH_BUFFER_SECONDS
    )
    if (force_refresh or expired) and tokens.get("sessionToken"):
        tokens = _exchange_session_for_access(tokens["sessionToken"])
    token = tokens.get("accessToken")
    return token if isinstance(token, str) and token else None


def get_grok_access_token(force_refresh: bool = False) -> str:
    if force_refresh:
        _cli_auth_cache.invalidate()
        _legacy_file_cache.invalidate()
    cli_error: Exception | None = None
    try:
        token = _cli_access_token(force_refresh=force_refresh)
    except litellm.AuthenticationError as exc:
        # A stale CLI store must not hide a configured fallback credential.
        cli_error, token = exc, None
    if token:
        return token
    token = _legacy_access_token(force_refresh=force_refresh)
    if token:
        return token
    if cli_error:
        raise cli_error
    raise litellm.AuthenticationError(
        message=(
            "No Grok subscription credentials found. Run 'grok login' so "
            f"{_grok_auth_path()} exists, or set GROK_ACCESS_TOKEN."
        ),
        model="grok-sub",
        llm_provider="grok-sub",
    )


def _cli_headers(access_token: str, model: str) -> dict[str, str]:
    version = os.environ.get("GROK_CLIENT_VERSION", GROK_CLI_CLIENT_VERSION)
    return {
        "Authorization": f"Bearer {access_token}",
        "Content-Type": "application/json",
        "Accept": "text/event-stream",
        "X-XAI-Token-Auth": "xai-grok-cli",
        "x-grok-model-override": model,
        "x-grok-client-version": version,
    }


def _proxy_chat_url() -> str:
    base = (
        os.environ.get("GROK_CLI_CHAT_PROXY_BASE_URL", "").strip() or GROK_CLI_PROXY_BASE
    ).rstrip("/")
    return f"{base}/chat/completions"


def _completion_from_sse(text: str, model: str, status_code: int) -> dict[str, Any]:
    content_parts: list[str] = []
    tool_calls: dict[int, dict[str, Any]] = {}
    finish_reason = "stop"
    usage: dict[str, Any] = {}
    response_id = f"grok-sub-{model}"
    saw_choice = False
    for raw_line in text.splitlines():
        line = raw_line.strip()
        if not line.startswith("data:"):
            continue
        data = line.removeprefix("data:").strip()
        if not data or data == "[DONE]":
            continue
        try:
            event = json.loads(data)
        except json.JSONDecodeError:
            continue
        if not isinstance(event, dict):
            continue
        if isinstance(event.get("id"), str) and event["id"]:
            response_id = event["id"]
        if isinstance(event.get("usage"), dict):
            usage = event["usage"]
        choices = event.get("choices")
        if not isinstance(choices, list) or not choices:
            continue
        choice = choices[0]
        if not isinstance(choice, dict):
            continue
        saw_choice = True
        if choice.get("finish_reason"):
            finish_reason = choice["finish_reason"]
        delta = choice.get("delta") if isinstance(choice.get("delta"), dict) else {}
        message = choice.get("message") if isinstance(choice.get("message"), dict) else {}
        piece = delta.get("content")
        if piece is None:
            piece = message.get("content")
        if isinstance(piece, str):
            content_parts.append(piece)
        raw_tools = delta.get("tool_calls") or message.get("tool_calls") or []
        if isinstance(raw_tools, list):
            for tool in raw_tools:
                if not isinstance(tool, dict):
                    continue
                index = tool.get("index", 0)
                if not isinstance(index, int):
                    index = 0
                current = tool_calls.setdefault(
                    index,
                    {
                        "id": tool.get("id") or f"call_{index}",
                        "type": "function",
                        "function": {"name": "", "arguments": ""},
                    },
                )
                if tool.get("id"):
                    current["id"] = tool["id"]
                function = tool.get("function") if isinstance(tool.get("function"), dict) else {}
                if function.get("name"):
                    current["function"]["name"] = function["name"]
                arguments = function.get("arguments")
                if isinstance(arguments, str):
                    current["function"]["arguments"] += arguments
    if not saw_choice:
        raise litellm.APIError(
            status_code=status_code,
            message="Grok CLI stream ended without a completion choice.",
            model=model,
            llm_provider="grok-sub",
        )
    message: dict[str, Any] = {
        "role": "assistant",
        "content": "".join(content_parts) or None,
    }
    if tool_calls:
        message["tool_calls"] = [tool_calls[index] for index in sorted(tool_calls)]
        if finish_reason == "stop":
            finish_reason = "tool_calls"
    return {
        "id": response_id,
        "choices": [{"index": 0, "message": message, "finish_reason": finish_reason}],
        "usage": usage,
    }


def _completion_payload(resp: httpx.Response, model: str) -> dict[str, Any]:
    content_type = ""
    headers = getattr(resp, "headers", None)
    if headers is not None:
        content_type = str(headers.get("content-type") or "").lower()
    text = getattr(resp, "text", "") or ""
    if "text/event-stream" in content_type or text.lstrip().startswith("data:"):
        return _completion_from_sse(text, model, resp.status_code)
    try:
        data = resp.json()
    except ValueError as exc:
        raise litellm.APIError(
            status_code=resp.status_code,
            message=f"Grok returned a malformed (non-JSON) response: {text[:300]}",
            model=model,
            llm_provider="grok-sub",
        ) from exc
    if not isinstance(data, dict):
        raise litellm.APIError(
            status_code=resp.status_code,
            message="Grok response JSON was not an object.",
            model=model,
            llm_provider="grok-sub",
        )
    return data


class GrokSubHandler(CustomLLM):
    """Routes through the Grok CLI subscription proxy."""

    def completion(
        self,
        model: str,
        messages: list[dict[str, Any]],
        api_base: str | None = None,
        custom_prompt_dict: dict[str, Any] | None = None,
        model_response: ModelResponse | None = None,
        print_verbose: Any = None,
        encoding: Any = None,
        logging_obj: Any = None,
        optional_params: dict[str, Any] | None = None,
        acompletion: bool | None = None,
        timeout: float | None = None,
        litellm_params: dict[str, Any] | None = None,
        logger_fn: Any = None,
        headers: dict[str, str] | None = None,
        **kwargs: Any,
    ) -> ModelResponse:
        del api_base
        actual_model = model.split("/", 1)[-1] if "/" in model else model
        opts = optional_params or {}
        request_body: dict[str, Any] = {
            "model": actual_model,
            "messages": messages,
            "stream": True,
        }
        if "temperature" in opts:
            request_body["temperature"] = opts["temperature"]
        if "max_tokens" in opts:
            request_body["max_tokens"] = opts["max_tokens"]
        if "top_p" in opts:
            request_body["top_p"] = opts["top_p"]
        if "stop" in opts:
            request_body["stop"] = opts["stop"]
        if opts.get("tools"):
            request_body["tools"] = opts["tools"]
        if opts.get("tool_choice"):
            request_body["tool_choice"] = opts["tool_choice"]

        def _send(force_refresh: bool) -> httpx.Response:
            access_token = get_grok_access_token(force_refresh=force_refresh)
            req_headers = {**_cli_headers(access_token, actual_model), **(headers or {})}
            return _http_post(
                _proxy_chat_url(),
                json=request_body,
                headers=req_headers,
                timeout=timeout or 600,
            )

        resp = with_retry_on_401(_send)

        if resp.status_code == 401:
            _cli_auth_cache.invalidate()
            _legacy_file_cache.invalidate()
            raise litellm.AuthenticationError(
                message=(
                    "Grok subscription authentication was rejected. Run 'grok login'. "
                    f"Underlying: {resp.text}"
                ),
                model=model,
                llm_provider="grok-sub",
            )

        if resp.status_code == 429:
            raise litellm.RateLimitError(
                message=f"Grok rate limit: {resp.text}",
                model=model,
                llm_provider="grok-sub",
                response=httpx.Response(status_code=429),
            )

        if resp.status_code != 200:
            raise litellm.APIError(
                status_code=resp.status_code,
                message=f"Grok API error: {resp.text}",
                model=model,
                llm_provider="grok-sub",
            )

        data = _completion_payload(resp, actual_model)
        return ModelResponse(
            id=data.get("id", f"grok-sub-{actual_model}"),
            model=actual_model,
            choices=data.get("choices", []),
            usage=data.get("usage", {}),
        )

    async def acompletion(self, *args: Any, **kwargs: Any) -> ModelResponse:
        import asyncio
        import functools

        loop = asyncio.get_event_loop()
        return await loop.run_in_executor(None, functools.partial(self.completion, *args, **kwargs))

    def _response_to_chunks(self, response: ModelResponse) -> list[dict[str, Any]]:
        text = ""
        tool_calls_list: list[dict[str, Any]] = []
        finish_reason = "stop"

        if response.choices:
            choice = response.choices[0]
            msg = choice.message if hasattr(choice, "message") else choice.get("message", {})

            if isinstance(msg, dict):
                content = msg.get("content")
                raw_tool_calls = msg.get("tool_calls", []) or []
            else:
                content = getattr(msg, "content", None)
                raw_tool_calls = getattr(msg, "tool_calls", []) or []

            finish_reason = (
                choice.get("finish_reason", "stop")
                if isinstance(choice, dict)
                else getattr(choice, "finish_reason", "stop")
            )

            if content and isinstance(content, str):
                text = content

            for i, tc in enumerate(raw_tool_calls):
                if isinstance(tc, dict):
                    func = tc.get("function", {})
                    tc_id = tc.get("id", f"call_{i}")
                    tc_name = func.get("name", "")
                    tc_args = func.get("arguments", "{}")
                else:
                    tc_id = getattr(tc, "id", f"call_{i}")
                    func = getattr(tc, "function", None)
                    tc_name = getattr(func, "name", "") if func else ""
                    tc_args = getattr(func, "arguments", "{}") if func else "{}"

                tool_calls_list.append(
                    {
                        "id": tc_id,
                        "type": "function",
                        "function": {
                            "name": tc_name,
                            "arguments": tc_args
                            if isinstance(tc_args, str)
                            else json.dumps(tc_args),
                        },
                        "index": i,
                    }
                )

        usage = {
            "completion_tokens": response.usage.completion_tokens if response.usage else 0,
            "prompt_tokens": response.usage.prompt_tokens if response.usage else 0,
            "total_tokens": response.usage.total_tokens if response.usage else 0,
        }

        chunks: list[dict[str, Any]] = []

        if tool_calls_list:
            if text:
                chunks.append(
                    {
                        "text": text,
                        "is_finished": False,
                        "finish_reason": "",
                        "index": 0,
                        "tool_use": None,
                        "usage": None,
                    }
                )
            for i, tc in enumerate(tool_calls_list):
                is_last = i == len(tool_calls_list) - 1
                chunks.append(
                    {
                        "text": "",
                        "is_finished": is_last,
                        "finish_reason": "tool_calls" if is_last else "",
                        "index": 0,
                        "tool_use": tc,
                        "usage": usage if is_last else None,
                    }
                )
        else:
            chunks.append(
                {
                    "text": text,
                    "is_finished": True,
                    "finish_reason": finish_reason or "stop",
                    "index": 0,
                    "tool_use": None,
                    "usage": usage,
                }
            )

        return chunks

    def streaming(self, *args: Any, **kwargs: Any) -> Iterator[dict[str, Any]]:
        response = self.completion(*args, **kwargs)
        yield from self._response_to_chunks(response)

    async def astreaming(self, *args: Any, **kwargs: Any) -> AsyncIterator[dict[str, Any]]:
        response = await self.acompletion(*args, **kwargs)
        for chunk in self._response_to_chunks(response):
            yield chunk


grok_sub_handler_instance = GrokSubHandler()
