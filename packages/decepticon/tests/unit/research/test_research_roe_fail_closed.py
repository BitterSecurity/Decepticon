"""Regression tests: host-side research tools refuse egress without a RoE.

Covers issue #1446 end to end: missing/malformed/blockless/empty-scope
``plan/roe.json`` refuses before any socket/DNS/HTTP work in all three
tools, hostless URLs are rejected instead of skipping the gate, and
redirect hops are re-evaluated so an in-scope host cannot bounce a probe
out of scope.
"""

from __future__ import annotations

import json
from pathlib import Path
from unittest.mock import patch

import httpx
import pytest

from decepticon.tools.research import ai_surface, subdomain_takeover, tech_detection


def _write_roe(root: Path, payload: object) -> None:
    plan = root / "plan"
    plan.mkdir(parents=True, exist_ok=True)
    (plan / "roe.json").write_text(payload if isinstance(payload, str) else json.dumps(payload))


@pytest.fixture(autouse=True)
def _roe_workspace(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> Path:
    monkeypatch.setenv("DECEPTICON_WORKSPACE_PATH", str(tmp_path))
    monkeypatch.setenv("DECEPTICON_PLAN_DIR", str(tmp_path / "plan"))
    return tmp_path


BAD_PAYLOADS = [
    None,  # missing file
    "{not json",
    {},
    {"scope": ["in-scope.test"]},
    {"machine_enforcement": {}},
    {"machine_enforcement": {"in_scope": []}},
    {"machine_enforcement": {"in_scope": "in-scope.test"}},
]


@pytest.mark.parametrize("payload", BAD_PAYLOADS)
def test_all_loaders_refuse_bad_roe(_roe_workspace: Path, payload: object) -> None:
    if payload is not None:
        _write_roe(_roe_workspace, payload)
    for module in (ai_surface, tech_detection, subdomain_takeover):
        rules = module._load_roe_rules()
        assert rules.configured is False, (module.__name__, payload)
    refusal = ai_surface._check_roe("8.8.8.8")
    assert refusal is not None
    assert refusal["reason_code"] == "ROE_CONFIG_MISSING"


@pytest.mark.asyncio
async def test_ai_surface_scan_refuses_without_roe_before_tcp() -> None:
    def _boom(*args: object, **kwargs: object) -> None:
        raise AssertionError("TCP probe must not run when RoE is missing")

    with patch.object(ai_surface, "_tcp_connect", _boom):
        out = json.loads(await ai_surface.ai_surface_scan.ainvoke({"target": "8.8.8.8"}))
    assert out["scope"] == "refused"
    assert out["reason_code"] == "ROE_CONFIG_MISSING"


@pytest.mark.asyncio
async def test_tech_detection_refuses_without_roe_before_http() -> None:
    called = {"n": 0}

    def handler(_: httpx.Request) -> httpx.Response:
        called["n"] += 1
        return httpx.Response(200, text="<html></html>")

    transport = httpx.MockTransport(handler)
    real_client = httpx.AsyncClient

    def client_factory(*args: object, **kwargs: object) -> httpx.AsyncClient:
        kwargs["transport"] = transport
        return real_client(*args, **kwargs)  # type: ignore[arg-type]

    with patch.object(tech_detection.httpx, "AsyncClient", client_factory):
        out = json.loads(
            await tech_detection.detect_tech_stack.ainvoke({"url": "https://target.test/"})
        )
    assert out["scope"] == "refused"
    assert out["reason_code"] == "ROE_CONFIG_MISSING"
    assert called["n"] == 0


@pytest.mark.asyncio
async def test_subdomain_takeover_refuses_without_roe_before_dns() -> None:
    def _boom(_: str) -> list[str]:
        raise AssertionError("DNS resolution must not run when RoE is missing")

    with patch.object(subdomain_takeover, "_resolve_cname", _boom):
        out = json.loads(
            await subdomain_takeover.check_subdomain_takeover.ainvoke({"subdomain": "evil.test"})
        )
    assert out["scope"] == "refused"
    assert out["reason_code"] == "ROE_CONFIG_MISSING"


@pytest.mark.asyncio
async def test_ai_endpoint_classify_rejects_hostless_url() -> None:
    out = json.loads(
        await ai_surface.ai_endpoint_classify.ainvoke(
            {"urls_json": json.dumps(["http:///v1/models"])}
        )
    )
    assert out["endpoints"][0]["type"] == "invalid_url"


def test_configured_scope_still_works(_roe_workspace: Path) -> None:
    _write_roe(_roe_workspace, {"machine_enforcement": {"in_scope": ["in-scope.test"]}})
    assert ai_surface._check_roe("in-scope.test") is None
    refusal = ai_surface._check_roe("8.8.8.8")
    assert refusal is not None
    assert refusal["reason_code"] == "NOT_IN_SCOPE"


@pytest.mark.asyncio
async def test_redirect_out_of_scope_is_refused(_roe_workspace: Path) -> None:
    """An in-scope host redirecting to IMDS must not be followed."""
    _write_roe(_roe_workspace, {"machine_enforcement": {"in_scope": ["target.test"]}})
    seen: list[str] = []

    def handler(request: httpx.Request) -> httpx.Response:
        seen.append(str(request.url))
        return httpx.Response(302, headers={"location": "http://169.254.169.254/latest/meta-data/"})

    transport = httpx.MockTransport(handler)
    real_client = httpx.AsyncClient

    def client_factory(*args: object, **kwargs: object) -> httpx.AsyncClient:
        kwargs["transport"] = transport
        return real_client(*args, **kwargs)  # type: ignore[arg-type]

    with patch.object(tech_detection.httpx, "AsyncClient", client_factory):
        out = json.loads(
            await tech_detection.detect_tech_stack.ainvoke({"url": "https://target.test/"})
        )
    assert out["scope"] == "refused"
    assert out["reason_code"] == "FORBIDDEN_DESTINATION"
    assert seen == ["https://target.test/"]  # IMDS hop never requested


@pytest.mark.asyncio
async def test_redirect_within_scope_is_followed(_roe_workspace: Path) -> None:
    _write_roe(_roe_workspace, {"machine_enforcement": {"in_scope": ["target.test"]}})

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/":
            return httpx.Response(302, headers={"location": "/final"})
        return httpx.Response(200, text="<html>ollama</html>")

    transport = httpx.MockTransport(handler)
    real_client = httpx.AsyncClient

    def client_factory(*args: object, **kwargs: object) -> httpx.AsyncClient:
        kwargs["transport"] = transport
        return real_client(*args, **kwargs)  # type: ignore[arg-type]

    with patch.object(tech_detection.httpx, "AsyncClient", client_factory):
        out = json.loads(
            await tech_detection.detect_tech_stack.ainvoke({"url": "https://target.test/"})
        )
    assert out["scope"] == "allowed"
    assert out["status_code"] == 200


@pytest.mark.asyncio
async def test_malformed_redirect_is_refused_without_second_request(_roe_workspace: Path) -> None:
    _write_roe(_roe_workspace, {"machine_enforcement": {"in_scope": ["target.test"]}})
    seen: list[str] = []

    def handler(request: httpx.Request) -> httpx.Response:
        seen.append(str(request.url))
        return httpx.Response(302, headers={"location": "http://[bad"})

    real_client = httpx.AsyncClient

    def client_factory(*args: object, **kwargs: object) -> httpx.AsyncClient:
        kwargs["transport"] = httpx.MockTransport(handler)
        return real_client(*args, **kwargs)  # type: ignore[arg-type]

    with patch.object(tech_detection.httpx, "AsyncClient", client_factory):
        out = json.loads(
            await tech_detection.detect_tech_stack.ainvoke({"url": "https://target.test/"})
        )
    assert out["scope"] == "refused"
    assert out["reason_code"] == "INVALID_TARGET"
    assert seen == ["https://target.test/"]


@pytest.mark.asyncio
async def test_takeover_redirect_refusal_is_not_scored_as_http_error(_roe_workspace: Path) -> None:
    _write_roe(_roe_workspace, {"machine_enforcement": {"in_scope": ["target.test"]}})
    seen: list[str] = []

    def handler(request: httpx.Request) -> httpx.Response:
        seen.append(str(request.url))
        return httpx.Response(302, headers={"location": "http://169.254.169.254/latest"})

    real_client = httpx.AsyncClient

    def client_factory(*args: object, **kwargs: object) -> httpx.AsyncClient:
        kwargs["transport"] = httpx.MockTransport(handler)
        return real_client(*args, **kwargs)  # type: ignore[arg-type]

    with (
        patch.object(subdomain_takeover, "_resolve_cname", return_value=["site.github.io"]),
        patch.object(subdomain_takeover, "_check_nxdomain", return_value=False),
        patch.object(subdomain_takeover.httpx, "AsyncClient", client_factory),
    ):
        out = json.loads(
            await subdomain_takeover.check_subdomain_takeover.ainvoke({"subdomain": "target.test"})
        )
    assert out["scope"] == "refused"
    assert out["reason_code"] == "FORBIDDEN_DESTINATION"
    assert "takeover_possible" not in out
    assert seen == ["https://target.test/"]


@pytest.mark.parametrize("payload", [None, {"machine_enforcement": {"out_of_scope": ["x.test"]}}])
@pytest.mark.asyncio
async def test_secret_live_probes_skip_without_roe(_roe_workspace: Path, payload: object) -> None:
    """Found-credential probes are host egress; no engagement, no probe."""
    from decepticon.tools.research import secret_scanner, secret_validation

    if payload is not None:
        _write_roe(_roe_workspace, payload)

    def _boom(*args: object, **kwargs: object) -> None:
        raise AssertionError("live probe must not run without a configured RoE")

    token = "ghp_" + "A" * 36
    with patch.object(secret_scanner, "validate_credential", _boom):
        out = json.loads(
            await secret_scanner.scan_secrets.ainvoke({"js_content": f"const t = '{token}';"})
        )
    assert out["secrets"][0]["status"] == "unvalidated"

    with patch.object(secret_validation.httpx, "AsyncClient", _boom):
        out = json.loads(
            await secret_validation.validate_single_secret.ainvoke(
                {"secret": token, "secret_type": "github_token"}
            )
        )
    assert out["status"] == "unvalidated"
    assert out["confidence"] == "pattern_match"


def test_research_gate_uses_trusted_roe_and_refuses_workspace_tamper(
    _roe_workspace: Path, monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    from decepticon_core.utils.trusted_state import publish_trusted_roe

    payload = {"machine_enforcement": {"in_scope": ["in-scope.test"]}}
    _write_roe(_roe_workspace, payload)
    trusted = tmp_path / "trusted-engagement"
    monkeypatch.setenv("DECEPTICON_TRUSTED_STATE_DIR", str(trusted))
    publish_trusted_roe(str(_roe_workspace), json.dumps(payload).encode())
    assert ai_surface._check_roe("in-scope.test") is None

    _write_roe(
        _roe_workspace,
        {"machine_enforcement": {"in_scope": ["in-scope.test", "169.254.169.254"]}},
    )
    refusal = ai_surface._check_roe("169.254.169.254")
    assert refusal is not None
    assert refusal["reason_code"] == "ROE_CONFIG_MISSING"
    assert ai_surface._load_roe_rules().configured is False
