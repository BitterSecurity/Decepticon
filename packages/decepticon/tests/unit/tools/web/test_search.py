"""Unit tests for the web_search / web_fetch management-side tool wrappers."""

from __future__ import annotations

import json

import pytest

from decepticon.middleware.untrusted_output import UNTRUSTED_TOOL_NAMES
from decepticon.tools.web import search


def _patch_sandbox(monkeypatch: pytest.MonkeyPatch, output: str) -> list[tuple]:
    calls: list[tuple] = []

    def _execute(argv, *, workspace_path, timeout):
        calls.append((list(argv), workspace_path, timeout))
        return output

    monkeypatch.setattr(search, "execute_public_web", _execute)
    monkeypatch.setattr(search, "_workspace_path_from_config", lambda _c: "/workspace/eng1")
    return calls


# --- JSON extraction (robust to parent-import log noise) ---------------------


def test_extract_json_clean() -> None:
    assert search._extract_json('{"ok": true}') == {"ok": True}


def test_extract_json_last_line_amid_noise() -> None:
    noisy = 'INFO factory: blah\nWARNING something\n{"ok": false, "verdict": "challenge"}'
    assert search._extract_json(noisy) == {"ok": False, "verdict": "challenge"}


def test_extract_json_none_when_absent() -> None:
    assert search._extract_json("just logs, no json") is None


# --- web_fetch ---------------------------------------------------------------


async def test_web_fetch_ok(monkeypatch: pytest.MonkeyPatch) -> None:
    payload = json.dumps(
        {
            "ok": True,
            "verdict": "strong_ok",
            "final_url": "https://x.test/a",
            "content": "<h1>hi</h1>",
            "content_length": 11,
            "content_truncated": False,
        }
    )
    calls = _patch_sandbox(monkeypatch, "noise\n" + payload)
    out = await search.web_fetch.ainvoke({"url": "https://x.test/a", "selector": "h1"})
    assert "web_fetch OK" in out
    assert "strong_ok" in out
    assert "<h1>hi</h1>" in out
    argv, workspace, timeout = calls[0]
    assert argv == ["fetch", "https://x.test/a", "--selector", "h1"]
    assert workspace == "/workspace/eng1"
    assert timeout == search._FETCH_TIMEOUT


async def test_web_fetch_keeps_url_as_one_argument(monkeypatch: pytest.MonkeyPatch) -> None:
    calls = _patch_sandbox(monkeypatch, '{"ok": true, "content": "ok"}')
    url = "https://example.com/a?x=$(touch /tmp/unwanted)&y='quote'"
    await search.web_fetch.ainvoke({"url": url})
    assert calls[0][0] == ["fetch", url]


async def test_web_fetch_failure_verdict(monkeypatch: pytest.MonkeyPatch) -> None:
    payload = json.dumps({"ok": False, "verdict": "challenge", "summary": "all blocked"})
    _patch_sandbox(monkeypatch, payload)
    out = await search.web_fetch.ainvoke({"url": "https://x.test/a"})
    assert "web_fetch FAILED" in out
    assert "challenge" in out


async def test_web_fetch_ssrf_refusal_is_not_reported_as_login(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    payload = json.dumps(
        {"ok": False, "verdict": "blocked", "stop_reason": "ssrf_blocked", "summary": "blocked"}
    )
    _patch_sandbox(monkeypatch, payload)
    out = await search.web_fetch.ainvoke({"url": "https://outside.test/"})

    assert "Safety policy refused this destination" in out
    assert "TERMINAL (login/paywall/404)" not in out


async def test_web_fetch_trace_refusal_overrides_retry_guidance(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    payload = json.dumps(
        {
            "ok": False,
            "verdict": "unknown",
            "stop_reason": "budget",
            "summary": "redirect refused",
            "trace": [
                {"executor": "curl_cffi", "error": "ssrf_redirect_blocked:ip_blocked:127.0.0.1"}
            ],
        }
    )
    _patch_sandbox(monkeypatch, payload)
    out = await search.web_fetch.ainvoke({"url": "https://x.test/a"})

    assert "Safety policy refused" in out
    assert "Retry with" not in out


async def test_web_fetch_no_sandbox(monkeypatch: pytest.MonkeyPatch) -> None:
    def _fail(*args, **kwargs):
        raise RuntimeError("gateway unavailable")

    monkeypatch.setattr(search, "execute_public_web", _fail)
    monkeypatch.setattr(search, "_workspace_path_from_config", lambda _c: "/workspace/eng1")
    out = await search.web_fetch.ainvoke({"url": "https://x.test/a"})
    assert "gateway unavailable" in out


# --- web_search --------------------------------------------------------------


async def test_web_search_hits(monkeypatch: pytest.MonkeyPatch) -> None:
    payload = json.dumps(
        {
            "provider": "duckduckgo",
            "query": "q",
            "count": 2,
            "hits": [
                {"title": "A", "url": "https://a.test", "snippet": "sa"},
                {"title": "B", "url": "https://b.test", "snippet": ""},
            ],
        }
    )
    calls = _patch_sandbox(monkeypatch, payload)
    out = await search.web_search.ainvoke({"query": "q"})
    assert "2 results" in out
    # Exact-equality match per line (== is complete sanitization — avoids
    # CodeQL's incomplete-url-substring-sanitization query, which fires on
    # any `<url-literal> in <expr>` membership test even in test asserts).
    lines = [ln.strip() for ln in out.splitlines()]
    assert any(ln == "https://a.test" for ln in lines)
    assert any(ln == "https://b.test" for ln in lines)
    assert calls[0][0] == ["search", "q", "--provider", "duckduckgo"]


async def test_web_search_provider_error(monkeypatch: pytest.MonkeyPatch) -> None:
    payload = json.dumps(
        {"provider": "google", "query": "q", "hits": [], "error": "not in allowlist"}
    )
    _patch_sandbox(monkeypatch, payload)
    out = await search.web_search.ainvoke({"query": "q", "provider": "google"})
    assert "web_search FAILED" in out
    assert "allowlist" in out


# --- middleware wiring -------------------------------------------------------


def test_tools_are_untrusted() -> None:
    assert "web_fetch" in UNTRUSTED_TOOL_NAMES
    assert "web_search" in UNTRUSTED_TOOL_NAMES
