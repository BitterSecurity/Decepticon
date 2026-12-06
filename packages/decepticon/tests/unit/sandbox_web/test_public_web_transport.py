"""Public web requests bind each curl connection to its checked DNS answer."""

from __future__ import annotations

import socket
from types import SimpleNamespace

import pytest
from decepticon_sandbox.web import executor, fetch_chain, phase0, transport
from decepticon_sandbox.web.validators import Verdict


def _public_web(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("DECEPTICON_MANAGED_SESSION", "1")
    monkeypatch.setenv("DECEPTICON_OPEN_WEB_SESSION", "1")


def _dns(monkeypatch: pytest.MonkeyPatch, addresses: dict[str, str]) -> None:
    monkeypatch.setattr(
        socket,
        "getaddrinfo",
        lambda host, port, **kw: [
            (socket.AF_INET, socket.SOCK_STREAM, socket.IPPROTO_TCP, "", (addresses[host], port))
        ],
    )


def test_public_web_pins_each_redirect_and_disables_proxy(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from curl_cffi import CurlOpt

    _public_web(monkeypatch)
    _dns(monkeypatch, {"first.example": "8.8.8.8", "second.example": "1.1.1.1"})

    class Session:
        curl_options: dict = {}
        calls: list[tuple[str, dict]] = []

        def get(self, url: str, **kwargs):
            self.calls.append((url, dict(self.curl_options)))
            if len(self.calls) == 1:
                return SimpleNamespace(
                    status_code=302, headers={"Location": "http://second.example/final"}
                )
            return SimpleNamespace(status_code=200, headers={})

    session = Session()
    pool = transport.SessionPool()
    monkeypatch.setattr(pool, "get", lambda *args: transport._Entry(session=session))
    response, error = pool.request("http://first.example/start", impersonate="chrome")
    assert error is None and response.status_code == 200
    assert session.calls == [
        (
            "http://first.example/start",
            {CurlOpt.RESOLVE: ["first.example:80:8.8.8.8"], CurlOpt.PROXY: ""},
        ),
        (
            "http://second.example/final",
            {CurlOpt.RESOLVE: ["second.example:80:1.1.1.1"], CurlOpt.PROXY: ""},
        ),
    ]
    assert session.curl_options == {}


def test_public_web_pins_one_shot_request(monkeypatch: pytest.MonkeyPatch) -> None:
    from curl_cffi import CurlOpt, requests

    _public_web(monkeypatch)
    _dns(monkeypatch, {"public.example": "198.18.0.2"})
    pool = transport.SessionPool()
    monkeypatch.setattr(pool, "get", lambda *args: None)
    calls = []

    def fake_get(url: str, **kwargs):
        calls.append((url, kwargs["curl_options"]))
        return SimpleNamespace(status_code=200, headers={})

    monkeypatch.setattr(requests, "get", fake_get)
    response, error = pool.request("https://public.example/page", impersonate="chrome")
    assert error is None and response.status_code == 200
    assert calls == [
        (
            "https://public.example/page",
            {CurlOpt.RESOLVE: ["public.example:443:198.18.0.2"], CurlOpt.PROXY: ""},
        )
    ]


def test_public_web_pin_uses_curl_idna_host(monkeypatch: pytest.MonkeyPatch) -> None:
    from curl_cffi import CurlOpt, requests

    _public_web(monkeypatch)
    _dns(monkeypatch, {"bücher.invalid": "8.8.8.8"})
    pool = transport.SessionPool()
    monkeypatch.setattr(pool, "get", lambda *args: None)
    calls = []

    def fake_get(url: str, **kwargs):
        calls.append(kwargs["curl_options"])
        return SimpleNamespace(status_code=200, headers={})

    monkeypatch.setattr(requests, "get", fake_get)
    response, error = pool.request("https://bücher.invalid/page", impersonate="chrome")
    assert error is None and response.status_code == 200
    assert calls == [{CurlOpt.RESOLVE: ["xn--bcher-kva.invalid:443:8.8.8.8"], CurlOpt.PROXY: ""}]


def test_public_web_root_warmup_uses_pinned_address(monkeypatch: pytest.MonkeyPatch) -> None:
    from curl_cffi import CurlOpt

    _public_web(monkeypatch)
    _dns(monkeypatch, {"public.example": "8.8.8.8"})

    class Session:
        curl_options: dict = {}
        options_seen: dict | None = None

        def get(self, url: str, **kwargs):
            self.options_seen = dict(self.curl_options)
            return SimpleNamespace(status_code=200, headers={})

    session = Session()
    pool = transport.SessionPool()
    monkeypatch.setattr(pool, "get", lambda *args: transport._Entry(session=session))
    assert pool.warmup("public.example", "chrome", "https://public.example/")
    assert session.options_seen == {
        CurlOpt.RESOLVE: ["public.example:443:8.8.8.8"],
        CurlOpt.PROXY: "",
    }


@pytest.mark.parametrize(
    "url",
    [
        "https://www.reddit.com/r/rust/",
        "https://x.com/user/status/123",
        "https://github.com/owner/repo",
        "https://www.npmjs.com/package/react",
        "https://pypi.org/project/requests/",
    ],
)
def test_public_web_phase0_http_routes_use_pool(monkeypatch: pytest.MonkeyPatch, url: str) -> None:
    _public_web(monkeypatch)
    calls: list[str] = []

    def refused(candidate: str, **kwargs):
        calls.append(candidate)
        return None, "ssrf_blocked:fixture"

    monkeypatch.setattr(transport.POOL, "request", refused)
    result = phase0.route(url)
    assert result is not None and result["ok"] is False
    assert calls


@pytest.mark.parametrize("choice", ["playwright_real_chrome", "playwright_mobile_chrome"])
def test_public_web_browser_fallback_never_starts_node(
    monkeypatch: pytest.MonkeyPatch, choice: str
) -> None:
    _public_web(monkeypatch)
    monkeypatch.setattr(
        executor, "_chrome_channel_available", lambda: pytest.fail("browser must not start")
    )
    attempt, content = executor.run_playwright_fallback(
        "https://public.example/", profile_id="unknown_challenge", force_executor=choice
    )
    assert attempt.verdict == Verdict.BLOCKED.value
    assert attempt.error == "ssrf_blocked:public_web_browser_unavailable"
    assert content == ""


def test_public_web_youtube_does_not_start_ytdlp(monkeypatch: pytest.MonkeyPatch) -> None:
    _public_web(monkeypatch)
    monkeypatch.setattr(phase0.subprocess, "run", lambda *a, **k: pytest.fail("yt-dlp ran"))
    result = phase0.route("https://www.youtube.com/watch?v=abc")
    assert result is not None and result["ok"] is False
    assert result["attempts"][0]["note"] == "public_web_yt_dlp_unavailable"


def test_public_web_fetch_chain_never_uses_browser_or_advises_it(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _public_web(monkeypatch)
    monkeypatch.setenv("INSANE_NO_SESSION_POOL", "1")
    monkeypatch.setenv("INSANE_JITTER_MS_MIN", "0")
    monkeypatch.setenv("INSANE_JITTER_MS_MAX", "0")
    monkeypatch.setattr(fetch_chain, "_curl_probe", lambda *a, **k: (None, "timeout"))
    monkeypatch.setattr(
        executor,
        "run_playwright_fallback",
        lambda *a, **k: pytest.fail("browser fallback ran"),
    )
    result = fetch_chain.fetch(
        "https://public.example/",
        max_attempts=1,
        enable_phase0=False,
        enable_learning=False,
        enable_playwright=True,
    )
    assert not result.ok
    assert not result.needs_agent_browser
    assert all("browser" not in route for route in result.untried_routes)
