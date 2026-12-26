"""Smoke tests for the runnable SDK examples under ``examples/library/``.

Each example builds an agent offline with a fake chat model: no API key and
no network are required.
"""

from __future__ import annotations

import importlib.util
import logging
import sys
from pathlib import Path
from types import ModuleType
from typing import Any

import pytest

REPO_ROOT = Path(__file__).resolve().parents[5]
EXAMPLES_DIR = REPO_ROOT / "examples" / "library"


def _load_example(name: str) -> ModuleType:
    path = EXAMPLES_DIR / f"{name}.py"
    spec = importlib.util.spec_from_file_location(f"_example_{name}", path)
    assert spec and spec.loader, f"cannot load {path}"
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def _tool_names(tools: list[Any]) -> set[str]:
    # Assert through the public composition API (each example's
    # build_tool_list() returns build_tools(...) output), never through
    # private graph internals such as bound._tools_by_name.
    return {getattr(tool, "name", getattr(tool, "__name__", "")) for tool in tools}


@pytest.mark.parametrize(
    ("example", "required_tools"),
    [
        ("prebuilt_agent", {"bash", "web_search", "web_fetch"}),
        ("factory_override", {"ask_user_question", "complete_engagement_planning"}),
        ("plugin_bundle", {"vendor_scope_guard", "bash"}),
    ],
)
def test_example_builds_agent_offline(
    example: str, required_tools: set[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    if example == "plugin_bundle":
        monkeypatch.setenv("DECEPTICON_PLUGINS", "standard,vendor")
    module = _load_example(example)

    agent = module.build_agent()

    assert agent is not None
    assert required_tools <= _tool_names(module.build_tool_list())


def test_plugin_bundle_honors_decepticon_plugins_allowlist(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    module = _load_example("plugin_bundle")

    monkeypatch.setenv("DECEPTICON_PLUGINS", "standard")
    assert "vendor_scope_guard" not in _tool_names(module.build_tool_list())

    monkeypatch.setenv("DECEPTICON_PLUGINS", "standard,vendor")
    assert "vendor_scope_guard" in _tool_names(module.build_tool_list())


def test_vendor_scope_guard_checks_allowlisted_target(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    module = _load_example("plugin_bundle")
    monkeypatch.setenv("VENDOR_TARGET_ALLOWLIST", "static.example.com, api.example.com")

    with caplog.at_level(logging.INFO):
        result = module.vendor_scope_guard.func("static.example.com")

    assert result == "checked static.example.com"
    assert "vendor_scope_guard" in caplog.text
    assert "allowed=True" in caplog.text


def test_vendor_scope_guard_rejects_non_allowlisted_target(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    module = _load_example("plugin_bundle")
    monkeypatch.setenv("VENDOR_TARGET_ALLOWLIST", "static.example.com")

    with caplog.at_level(logging.INFO):
        result = module.vendor_scope_guard.func("evil.example.com")

    assert result == "rejected: target not in vendor allowlist: evil.example.com"
    assert "allowed=False" in caplog.text


def test_vendor_scope_guard_rejects_when_allowlist_unset(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    module = _load_example("plugin_bundle")
    monkeypatch.delenv("VENDOR_TARGET_ALLOWLIST", raising=False)

    assert module.vendor_scope_guard.func("static.example.com").startswith("rejected:")
