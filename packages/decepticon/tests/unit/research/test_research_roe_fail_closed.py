"""Regression tests: research tools refuse egress without a configured RoE."""

from __future__ import annotations

import json
from pathlib import Path
from unittest.mock import patch

import pytest

from decepticon.tools.research import ai_surface, subdomain_takeover


def _write_roe(root: Path, payload: object) -> None:
    plan = root / "plan"
    plan.mkdir(parents=True, exist_ok=True)
    path = plan / "roe.json"
    path.write_text(payload if isinstance(payload, str) else json.dumps(payload))


@pytest.fixture(autouse=True)
def _roe_workspace(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> Path:
    monkeypatch.setenv("DECEPTICON_WORKSPACE_PATH", str(tmp_path))
    monkeypatch.setenv("DECEPTICON_PLAN_DIR", str(tmp_path / "plan"))
    return tmp_path


def test_ai_surface_refuses_without_roe(_roe_workspace: Path) -> None:
    assert ai_surface._load_roe_rules().configured is False
    refusal = ai_surface._check_roe("8.8.8.8")
    assert refusal is not None
    assert refusal["reason_code"] == "ROE_CONFIG_MISSING"


def test_subdomain_takeover_refuses_without_roe(_roe_workspace: Path) -> None:
    assert subdomain_takeover._load_roe_rules().configured is False


def test_loaders_refuse_malformed_blockless_or_empty_roe(_roe_workspace: Path) -> None:
    for payload in (
        "{not json",
        {},
        {"scope": ["in-scope.test"]},
        {"machine_enforcement": {}},
        {"machine_enforcement": {"in_scope": []}},
    ):
        _write_roe(_roe_workspace, payload)
        assert ai_surface._load_roe_rules().configured is False, payload
        assert subdomain_takeover._load_roe_rules().configured is False, payload


def test_ai_surface_honors_configured_scope(_roe_workspace: Path) -> None:
    _write_roe(_roe_workspace, {"machine_enforcement": {"in_scope": ["in-scope.test"]}})
    assert ai_surface._check_roe("in-scope.test") is None
    refusal = ai_surface._check_roe("8.8.8.8")
    assert refusal is not None
    assert refusal["reason_code"] == "NOT_IN_SCOPE"


@pytest.mark.asyncio
async def test_subdomain_takeover_refuses_before_dns(_roe_workspace: Path) -> None:
    def _boom(_: str) -> list[str]:
        raise AssertionError("DNS resolution must not run when RoE is missing")

    with patch.object(subdomain_takeover, "_resolve_cname", _boom):
        out = json.loads(
            await subdomain_takeover.check_subdomain_takeover.ainvoke({"subdomain": "evil.test"})
        )
    assert out["scope"] == "refused"
    assert out["reason_code"] == "ROE_CONFIG_MISSING"


@pytest.mark.asyncio
async def test_ai_endpoint_classify_refuses_without_roe(_roe_workspace: Path) -> None:
    def _boom(*args: object, **kwargs: object) -> None:
        raise AssertionError("HTTP probe must not run when RoE is missing")

    with patch.object(ai_surface, "_http_probe", _boom):
        out = json.loads(
            await ai_surface.ai_endpoint_classify.ainvoke(
                {"urls_json": json.dumps(["http://8.8.8.8/v1/models"])}
            )
        )
    assert out["endpoints"][0]["type"] == "roe_refused"
    assert out["endpoints"][0]["reason_code"] == "ROE_CONFIG_MISSING"


@pytest.mark.asyncio
async def test_ai_endpoint_classify_rejects_hostless_url(_roe_workspace: Path) -> None:
    out = json.loads(
        await ai_surface.ai_endpoint_classify.ainvoke(
            {"urls_json": json.dumps(["http:///v1/models"])}
        )
    )
    assert out["endpoints"][0]["type"] == "invalid_url"
