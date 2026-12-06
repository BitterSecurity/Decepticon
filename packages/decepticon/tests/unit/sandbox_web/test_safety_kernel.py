"""Engine SSRF guard defers to the OpenShell policy inside managed sessions."""

from __future__ import annotations

import ipaddress
import socket

import pytest
from decepticon_sandbox.web import safety


def _resolve_to(monkeypatch: pytest.MonkeyPatch, ip: str) -> None:
    monkeypatch.setattr(
        safety.socket,
        "getaddrinfo",
        lambda *a, **k: [(2, 1, 6, "", (ip, 80))],
    )


def _public_doh_to(monkeypatch: pytest.MonkeyPatch, *ips: str) -> None:
    monkeypatch.setattr(
        safety,
        "_resolve_public_doh",
        lambda host: [ipaddress.IPv4Address(ip) for ip in ips],
    )


def test_policy_dns_synthetic_address_is_refused_without_kernel(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.delenv("DECEPTICON_MANAGED_SESSION", raising=False)
    monkeypatch.delenv("INSANE_ALLOW_PRIVATE", raising=False)
    _resolve_to(monkeypatch, "198.18.0.2")
    ok, reason = safety.classify_url("http://target.example/", safety.allow_private_default())
    assert not ok and reason.startswith("resolves_internal")


def test_managed_session_defers_address_checks_to_openshell(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("DECEPTICON_MANAGED_SESSION", "1")
    monkeypatch.delenv("INSANE_ALLOW_PRIVATE", raising=False)
    _resolve_to(monkeypatch, "198.18.0.2")
    assert safety.kernel_enforced()
    assert safety.classify_url("http://target.example/", safety.allow_private_default())[0]


def test_managed_session_still_enforces_schemes(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("DECEPTICON_MANAGED_SESSION", "1")
    ok, reason = safety.classify_url("file:///etc/passwd", safety.allow_private_default())
    assert not ok and reason.startswith("scheme:")


@pytest.mark.parametrize(
    "url",
    [
        "http://127.0.0.1/private",
        "http://169.254.169.254/latest/meta-data/",
        "http://10.1.2.3/internal",
        "http://localhost/admin",
        "http://app.localhost/admin",
    ],
)
def test_public_web_rejects_literal_internal_destinations_before_dns(
    monkeypatch: pytest.MonkeyPatch, url: str
) -> None:
    monkeypatch.setenv("DECEPTICON_MANAGED_SESSION", "1")
    monkeypatch.setenv("DECEPTICON_OPEN_WEB_SESSION", "1")
    monkeypatch.setattr(
        safety.socket, "getaddrinfo", lambda *a, **k: pytest.fail("DNS must not run")
    )
    assert not safety.classify_url(url, safety.allow_private_default())[0]


def test_public_web_rejects_doh_placeholder_for_public_hostname(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("DECEPTICON_MANAGED_SESSION", "1")
    monkeypatch.setenv("DECEPTICON_OPEN_WEB_SESSION", "1")
    _public_doh_to(monkeypatch, "198.18.0.2")
    assert not safety.classify_url("https://public.example/", safety.allow_private_default())[0]


def test_public_web_rejects_direct_policy_placeholder(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("DECEPTICON_MANAGED_SESSION", "1")
    monkeypatch.setenv("DECEPTICON_OPEN_WEB_SESSION", "1")
    assert not safety.classify_url("https://198.18.0.2/", safety.allow_private_default())[0]


@pytest.mark.parametrize("host", ["localhost.", "127.1", "2130706433", "0x7f000001"])
def test_public_web_rejects_loopback_aliases(monkeypatch: pytest.MonkeyPatch, host: str) -> None:
    monkeypatch.setenv("DECEPTICON_MANAGED_SESSION", "1")
    monkeypatch.setenv("DECEPTICON_OPEN_WEB_SESSION", "1")
    assert {info[4][0] for info in socket.getaddrinfo(host, 80)} <= {"127.0.0.1", "::1"}
    assert not safety.classify_url(f"http://{host}/", safety.allow_private_default())[0]


def test_public_web_rejects_private_dns_alias(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("DECEPTICON_MANAGED_SESSION", "1")
    monkeypatch.setenv("DECEPTICON_OPEN_WEB_SESSION", "1")
    _public_doh_to(monkeypatch, "10.1.2.3")
    assert not safety.classify_url("https://internal.example/", safety.allow_private_default())[0]


def test_public_web_rejects_private_answer_beside_policy_placeholder(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("DECEPTICON_MANAGED_SESSION", "1")
    monkeypatch.setenv("DECEPTICON_OPEN_WEB_SESSION", "1")
    _public_doh_to(monkeypatch, "8.8.8.8", "127.0.0.1")
    assert not safety.classify_url("https://mixed.example/", safety.allow_private_default())[0]


def test_public_web_refuses_unresolved_host_even_with_fail_open(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("DECEPTICON_MANAGED_SESSION", "1")
    monkeypatch.setenv("DECEPTICON_OPEN_WEB_SESSION", "1")
    monkeypatch.setenv("INSANE_RESOLVE_FAIL_OPEN", "1")

    def unresolved(*args: object, **kwargs: object) -> None:
        raise socket.gaierror("unresolved")

    monkeypatch.setattr(safety, "_resolve_public_doh", unresolved)
    assert not safety.classify_url("https://unresolved.example/", safety.allow_private_default())[0]


def test_public_web_refuses_malformed_port(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("DECEPTICON_MANAGED_SESSION", "1")
    monkeypatch.setenv("DECEPTICON_OPEN_WEB_SESSION", "1")
    assert not safety.classify_url(
        "https://public.example:invalid/", safety.allow_private_default()
    )[0]


def test_cleartext_requests_avoid_the_h2c_upgrade() -> None:
    curl_cffi = pytest.importorskip("curl_cffi")  # installed in the sandbox image only
    CurlHttpVersion = curl_cffi.CurlHttpVersion

    assert safety.http_version_for("http://target.example/a") == CurlHttpVersion.V1_1
    assert safety.http_version_for("HTTP://target.example/a") == CurlHttpVersion.V1_1
    assert safety.http_version_for("https://target.example/a") is None
