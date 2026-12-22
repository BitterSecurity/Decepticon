"""Smoke tests for the runnable SDK examples under ``examples/library/``.

Each example builds an agent offline with a fake chat model: no API key and
no network are required.
"""

from __future__ import annotations

import importlib.util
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


def _tool_names(agent: Any) -> set[str]:
    tools_node = agent.nodes["tools"]
    return set(tools_node.bound._tools_by_name)


@pytest.mark.parametrize(
    ("example", "required_tools"),
    [
        ("prebuilt_agent", {"bash", "web_search", "web_fetch"}),
        ("factory_override", {"ask_user_question", "complete_engagement_planning"}),
        ("plugin_bundle", {"vendor_scope_guard", "bash"}),
    ],
)
def test_example_builds_agent_offline(example: str, required_tools: set[str]) -> None:
    module = _load_example(example)

    agent = module.build_agent()

    assert agent is not None
    assert required_tools <= _tool_names(agent)
