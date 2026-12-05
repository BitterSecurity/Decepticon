import json
from http.cookiejar import CookieJar
from types import SimpleNamespace

import pytest
from decepticon_sandbox.web import executor, transport
from decepticon_sandbox.web.transport import SessionPool, _Entry
from decepticon_sandbox.web.validators import SMALL_BODY_THRESHOLD, Verdict


def _pool(host="shop.example.com"):
    jar = CookieJar()
    session = SimpleNamespace(cookies=SimpleNamespace(jar=jar))
    pool = SessionPool()
    pool._entries[(host, "chrome")] = _Entry(session=session)
    return pool, jar


def test_inject_preserves_host_only_domain_path_and_secure():
    pool, jar = _pool()
    assert pool.inject_cookies(
        "shop.example.com",
        "chrome",
        [
            {
                "name": "host",
                "value": "1",
                "domain": "shop.example.com",
                "hostOnly": True,
                "path": "/account",
                "secure": True,
            },
            {
                "name": "shared",
                "value": "2",
                "domain": ".example.com",
                "hostOnly": False,
                "path": "/cart",
                "secure": False,
            },
            {"name": "legacy", "value": "3", "domain": "shop.example.com"},
        ],
        user_agent="browser UA",
    )
    cookies = {cookie.name: cookie for cookie in jar}
    assert set(cookies) == {"host", "shared", "legacy"}
    assert (
        cookies["host"].domain,
        cookies["host"].domain_specified,
        cookies["host"].path,
        cookies["host"].secure,
    ) == ("shop.example.com", False, "/account", True)
    assert (
        cookies["shared"].domain,
        cookies["shared"].domain_specified,
        cookies["shared"].path,
        cookies["shared"].secure,
    ) == (".example.com", True, "/cart", False)
    assert cookies["legacy"].domain_specified is False
    assert cookies["legacy"].path == "/"
    entry = pool.get("shop.example.com", "chrome")
    assert entry is not None
    assert entry.injected_ua == "browser UA"


def test_curl_morsel_keeps_host_only_scope():
    CurlMorsel = pytest.importorskip("curl_cffi.requests.cookies").CurlMorsel
    pool, jar = _pool()
    assert pool.inject_cookies(
        "shop.example.com",
        "chrome",
        [
            {"name": "host", "value": "1", "domain": "shop.example.com"},
            {"name": "shared", "value": "1", "domain": ".example.com"},
        ],
    )
    cookies = {cookie.name: cookie for cookie in jar}
    assert CurlMorsel.from_cookiejar_cookie(cookies["host"]).subdomains is False
    assert CurlMorsel.from_cookiejar_cookie(cookies["shared"]).subdomains is True


def test_inject_rejects_cross_host_and_invalid_host_prefix_without_fallback():
    pool, jar = _pool()
    assert not pool.inject_cookies(
        "shop.example.com",
        "chrome",
        [
            {
                "name": "foreign",
                "value": "1",
                "domain": "other.example.com",
                "hostOnly": True,
                "path": "/",
                "secure": False,
            },
            {
                "name": "foreign_parent",
                "value": "1",
                "domain": ".other.example.com",
                "hostOnly": False,
                "path": "/",
                "secure": False,
            },
            {
                "name": "__Host-wrong",
                "value": "1",
                "domain": ".example.com",
                "hostOnly": False,
                "path": "/",
                "secure": True,
            },
            {
                "name": "__Host-path",
                "value": "1",
                "domain": "shop.example.com",
                "hostOnly": True,
                "path": "/account",
                "secure": True,
            },
            {
                "name": "partial",
                "value": "1",
                "domain": "shop.example.com",
                "hostOnly": True,
                "secure": True,
            },
            {
                "name": "partial_secure",
                "value": "1",
                "domain": "shop.example.com",
                "hostOnly": True,
                "path": "/",
            },
            {
                "name": "malformed_domain",
                "value": "1",
                "domain": "..shop.example.com",
                "hostOnly": True,
                "path": "/",
                "secure": False,
            },
        ],
    )
    assert list(jar) == []

    assert pool.inject_cookies(
        "shop.example.com",
        "chrome",
        [
            {
                "name": "__Host-valid",
                "value": "ok",
                "domain": "shop.example.com",
                "hostOnly": True,
                "path": "/",
                "secure": False,
            },
            {
                "name": "__Secure-valid",
                "value": "ok",
                "domain": "shop.example.com",
                "hostOnly": True,
                "path": "/account",
                "secure": False,
            },
        ],
    )
    cookies = {cookie.name: cookie for cookie in jar}
    assert cookies["__Host-valid"].domain_specified is False
    assert cookies["__Host-valid"].secure is True
    assert cookies["__Host-valid"].path == "/"
    assert cookies["__Secure-valid"].secure is True
    assert cookies["__Secure-valid"].path == "/account"


def test_inject_rejects_public_suffix_domain():
    pool, jar = _pool("shop.co.uk")
    assert not pool.inject_cookies(
        "shop.co.uk",
        "chrome",
        [
            {
                "name": "public_suffix",
                "value": "1",
                "domain": ".co.uk",
                "hostOnly": False,
                "path": "/",
                "secure": False,
            }
        ],
    )
    assert list(jar) == []


def test_browser_redirect_keeps_final_host_cookie_in_original_session(monkeypatch):
    pool, jar = _pool("example.com")
    monkeypatch.setattr(transport, "POOL", pool)
    monkeypatch.setattr(transport, "pool_enabled", lambda: True)
    monkeypatch.setattr(executor, "_chrome_channel_available", lambda: True)
    html = "x" * (SMALL_BODY_THRESHOLD + 50) + "<article id='ok'>ready</article>"
    envelope = json.dumps(
        {
            "html": html,
            "finalUrl": "https://www.example.com/final",
            "status": 200,
            "cookies": [
                {
                    "name": "waf",
                    "value": "ok",
                    "domain": "www.example.com",
                    "hostOnly": True,
                    "path": "/",
                    "secure": True,
                },
                {
                    "name": "foreign",
                    "value": "no",
                    "domain": "other.example.net",
                    "hostOnly": True,
                    "path": "/",
                    "secure": True,
                },
            ],
            "userAgent": "browser UA",
        }
    )
    monkeypatch.setattr(executor, "_run_node_template", lambda *args, **kwargs: (0, envelope, ""))

    attempt, content = executor.run_playwright_fallback(
        "https://example.com/start",
        profile_id="unknown_challenge",
        success_selectors=["article#ok"],
        force_executor="playwright_real_chrome",
    )

    assert attempt.verdict == Verdict.STRONG_OK.value
    assert content == html
    assert [(cookie.name, cookie.domain, cookie.domain_specified) for cookie in jar] == [
        ("waf", "www.example.com", False)
    ]
    entry = pool.get("example.com", "chrome")
    assert entry is not None
    assert entry.injected_ua == "browser UA"
