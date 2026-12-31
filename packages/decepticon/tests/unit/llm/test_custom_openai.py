"""Cross-runtime custom OpenAI route and credential contract."""

from __future__ import annotations

import json
import runpy
import shutil
import sys
from pathlib import Path
from unittest.mock import patch

import pytest

from decepticon.llm.factory import _method_is_configured
from decepticon_core.types.llm import AuthMethod, Credentials, Tier, resolve_chain

_ROOT = Path(__file__).resolve().parents[5]
_CASES = json.loads((_ROOT / "runtime/quantum-agent/fixtures/custom_openai_cases.json").read_text())
_GENERATOR = _ROOT / "config/litellm_dynamic_config.py"
_generator = runpy.run_path(str(_GENERATOR))
_collect = _generator["collect_requested_models"]


@pytest.mark.parametrize("case", _CASES)
def test_custom_openai_parity(case, monkeypatch: pytest.MonkeyPatch) -> None:
    env, route = case["env"], case["route"]
    monkeypatch.delenv("CUSTOM_OPENAI_MODEL", raising=False)
    for key, value in env.items():
        monkeypatch.setenv(key, value)
    method = AuthMethod.CUSTOM_OPENAI_API
    # Core also supports a caller that already selected credentials.
    core = case.get("core", route)
    assert resolve_chain(Tier.HIGH, Credentials(methods=[method])) == ([core] if core else [])
    assert _method_is_configured(method) == (route is not None)
    assert _collect(env) == ({route} if route else set())


def test_standalone_litellm_generator(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """Reproduce the two files copied into /app without the installed package."""
    shutil.copy(_GENERATOR, tmp_path)
    shutil.copy(_ROOT / "packages/decepticon-core/decepticon_core/types/custom_openai.py", tmp_path)
    monkeypatch.setattr(sys, "path", [str(tmp_path)])
    with patch.dict(sys.modules):
        sys.modules.pop("decepticon_core", None)
        sys.modules.pop("decepticon_core.types.custom_openai", None)
        sys.modules.pop("decepticon_core.types", None)
        sys.modules.pop("custom_openai", None)
        collect = runpy.run_path(str(tmp_path / _GENERATOR.name))["collect_requested_models"]
        assert "custom_openai" in sys.modules
        assert "decepticon_core" not in sys.modules
    for case in _CASES:
        route = case["route"]
        assert collect(case["env"]) == ({route} if route else set())


def test_short_keys_do_not_enable_vendors_or_compat(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("OPENAI_API_KEY", "sk-local")
    monkeypatch.setenv("ANTHROPIC_API_KEY", "sk-ant-local")
    monkeypatch.setenv("OPENAI_COMPAT_GATEWAY_API_BASE", "http://localhost:9000/v1")
    monkeypatch.setenv("OPENAI_COMPAT_GATEWAY_API_KEY", "sk-local")
    monkeypatch.setenv("OPENAI_COMPAT_GATEWAY_MODEL", "qwen")
    assert not _method_is_configured(AuthMethod.OPENAI_API)
    assert not _method_is_configured(AuthMethod.ANTHROPIC_API)
    assert not _method_is_configured(AuthMethod.OPENAI_COMPAT_GATEWAY_API)


def test_generic_litellm_marker_handling_is_unchanged() -> None:
    # Generic routes historically allow embedded markers. Custom endpoints
    # use the stricter core predicate even when running in the proxy image.
    for value in ("model__v2__", "token-<id>"):
        assert _generator["_clean_model"](value) == value
        assert _generator["_configured_credential"](value)
        assert not _collect(
            {"CUSTOM_OPENAI_API_BASE": "http://localhost:9000/v1", "CUSTOM_OPENAI_API_KEY": value}
        )
    assert _generator["_clean_model"]("<>") is None
    assert not _generator["_configured_credential"]("<>")
