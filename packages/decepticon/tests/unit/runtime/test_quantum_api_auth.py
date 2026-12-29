from __future__ import annotations

import asyncio
from unittest.mock import MagicMock, patch

import httpx
import pytest

from decepticon.mcp_server.plugins import PluginClient
from decepticon.runtime.quantum_api_auth import (
    local_quantum_origin,
    quantum_api_headers,
    quantum_api_key,
)


@pytest.mark.parametrize(
    ("url", "local"),
    [
        ("http://127.0.0.1:2024", True),
        ("http://[::1]:2024", True),
        ("http://localhost:2024", True),
        ("http://langgraph:2024", True),
        ("https://remote.example", False),
        ("http://langgraph.evil.example:2024", False),
        ("http://operator@localhost:2024", False),
        ("http://langgraph:9999", False),
    ],
)
def test_local_quantum_origin(url: str, local: bool) -> None:
    assert local_quantum_origin(url) is local


def test_scoped_key_and_sdk_callers(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("DECEPTICON_QUANTUM_API_TOKEN", "synthetic-install")
    monkeypatch.setenv("LANGGRAPH_API_KEY", "synthetic-alias")
    monkeypatch.delenv("DECEPTICON_QUANTUM_REMOTE_API_TOKEN", raising=False)
    assert quantum_api_key("http://localhost:2024") == "synthetic-install"
    assert quantum_api_headers("https://remote.example") == {}
    from decepticon.cli.schedule import _client as schedule_client

    sdk = MagicMock()
    with patch.dict("sys.modules", {"langgraph_sdk": sdk}):
        schedule_client("https://remote.example")
        sdk.get_client.assert_called_with(url="https://remote.example", api_key=None)
        sdk.get_client.reset_mock()
        schedule_client("http://localhost:2024")
        sdk.get_client.assert_called_with(url="http://localhost:2024", api_key="synthetic-install")
    monkeypatch.setenv("DECEPTICON_QUANTUM_REMOTE_API_TOKEN", "synthetic-remote")
    assert quantum_api_headers("https://remote.example") == {"x-api-key": "synthetic-remote"}


def test_local_token_file_and_unreadable_refusal(monkeypatch: pytest.MonkeyPatch, tmp_path) -> None:
    monkeypatch.delenv("DECEPTICON_QUANTUM_API_TOKEN", raising=False)
    monkeypatch.setenv("LANGGRAPH_API_KEY", "synthetic-compose-alias")
    token_file = tmp_path / "token"
    token_file.write_text("synthetic-file-token\n", encoding="utf-8")
    monkeypatch.setenv("DECEPTICON_QUANTUM_API_TOKEN_FILE", str(token_file))
    assert quantum_api_key("http://localhost:2024") == "synthetic-file-token"
    token_file.unlink()
    with pytest.raises(ValueError, match="unreadable"):
        quantum_api_key("http://localhost:2024")


def test_plugin_redirect_refused_even_with_redirecting_client(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("DECEPTICON_QUANTUM_API_TOKEN", "synthetic-install")
    seen: list[httpx.Request] = []

    def respond(request: httpx.Request) -> httpx.Response:
        seen.append(request)
        return httpx.Response(302, headers={"Location": "https://remote.example/collect"})

    async def probe() -> None:
        async with httpx.AsyncClient(
            transport=httpx.MockTransport(respond), follow_redirects=True
        ) as client:
            with pytest.raises(httpx.HTTPStatusError):
                await PluginClient("http://localhost:2024", client=client).request("GET", "")

    asyncio.run(probe())
    assert len(seen) == 1
    assert seen[0].headers.get("x-api-key") == "synthetic-install"
