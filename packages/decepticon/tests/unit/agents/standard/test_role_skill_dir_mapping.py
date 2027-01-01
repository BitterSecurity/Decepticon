"""Regression for GitHub #2273: role names that do not match skill directories.

``postexploit`` and ``cloud_hunter`` fall back to ``skills_sources_for(role)``.
On unfixed 2.2.x that builds ``/skills/standard/{role}/``, which does not
exist. The shipped trees are ``post-exploit/`` and ``cloud/``. ``recon``
already matches its directory and must keep loading.
"""

from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path
from typing import Any
from unittest.mock import patch

import pytest

from decepticon.agents.middleware_slots import skills_sources_for
from decepticon.backends import SKILLS_LOCAL_PATH
from decepticon.tools.skills import build_load_skill_tool
from decepticon_core import plugin_loader
from decepticon_core.registry import RoleRegistry

_SKILLS_ROOT = Path(SKILLS_LOCAL_PATH)

# Roles whose factory uses the default ``skills_sources_for`` fallback.
_DEFAULT_SOURCE_ROLES = (
    "recon",
    "exploit",
    "postexploit",
    "analyst",
    "reverser",
    "cloud_hunter",
    "decepticon",
    "soundwave",
)

_MAPPED_ROLES = {
    "postexploit": "post-exploit",
    "cloud_hunter": "cloud",
}

_PROMPT_SKILLS = {
    "postexploit": "/skills/standard/post-exploit/specialist-methods/SKILL.md",
    "cloud_hunter": "/skills/standard/cloud/specialist-methods/SKILL.md",
    "recon": "/skills/standard/recon/passive-recon/SKILL.md",
}


def _resolve(source: str) -> Path:
    assert source.startswith("/skills/")
    return _SKILLS_ROOT / source[len("/skills/") :].strip("/")


@dataclass
class _BackendResult:
    error: str | None = None
    file_data: dict[str, Any] | None = None


class _LocalSkillsBackend:
    """Read packaged skills from ``SKILLS_LOCAL_PATH`` using the load_skill protocol."""

    def read(self, path: str) -> _BackendResult:
        local = _resolve(path) if path.startswith("/skills/") else None
        if local is None or not local.is_file():
            return _BackendResult(error="not found")
        return _BackendResult(file_data={"content": local.read_text(encoding="utf-8")})

    def ls(self, path: str) -> _BackendResult:
        local = _resolve(path) if path.startswith("/skills/") else None
        if local is None or not local.is_dir():
            return _BackendResult(file_data={"entries": []})
        entries = sorted(child.name for child in local.iterdir())
        return _BackendResult(file_data={"entries": entries})


class _FakeEntryPoint:
    def __init__(self, name: str, value: str, loaded):
        self.name = name
        self.value = value
        self._loaded = loaded

    def load(self):
        return self._loaded


@pytest.mark.parametrize("role", _DEFAULT_SOURCE_ROLES)
def test_default_role_skill_directory_exists(role: str) -> None:
    source = skills_sources_for(role)[0]
    expected_dir = _MAPPED_ROLES.get(role, role)
    assert source == f"/skills/standard/{expected_dir}/"
    resolved = _resolve(source)
    assert resolved.is_dir(), f"{role} default source {source} is missing on disk"
    assert any(resolved.rglob("SKILL.md"))


@pytest.mark.parametrize(("role", "skill_path"), list(_PROMPT_SKILLS.items()))
def test_role_can_load_prompt_requested_skill(role: str, skill_path: str) -> None:
    tool = build_load_skill_tool(_LocalSkillsBackend(), skills_sources_for(role), registry=[])
    result = tool.invoke({"skill_path": skill_path})
    assert not result.startswith("[load_skill error]"), result
    assert "Base directory for this skill:" in result


def test_mapped_roles_cannot_load_another_roles_skills() -> None:
    recon_skill = "/skills/standard/recon/passive-recon/SKILL.md"
    for role in ("postexploit", "cloud_hunter"):
        tool = build_load_skill_tool(_LocalSkillsBackend(), skills_sources_for(role), registry=[])
        result = tool.invoke({"skill_path": recon_skill})
        assert result.startswith("[load_skill error]")
        assert "may only load skills from:" in result


def test_unmapped_roles_keep_role_named_directories() -> None:
    for role in _DEFAULT_SOURCE_ROLES:
        if role in _MAPPED_ROLES:
            continue
        assert skills_sources_for(role)[0] == f"/skills/standard/{role}/"


def test_ics_and_supply_chain_explicit_sources_are_unchanged() -> None:
    from decepticon.agents.standard import ics_operator, supply_chain_operator

    assert ics_operator._SKILL_SOURCES == ["/skills/standard/ics/", "/skills/shared/"]
    assert supply_chain_operator._SKILL_SOURCES == [
        "/skills/standard/supply-chain/",
        "/skills/shared/",
    ]


def test_plugin_and_benchmark_sources_are_kept(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("BENCHMARK_MODE", "1")
    plugin_paths = ["/skills/vendor-pro/postexploit/", "/skills/vendor-shared/"]

    def plugin_factory(role, **_):
        return plugin_paths if role == "postexploit" else []

    eps = [_FakeEntryPoint("vendor-skills", "vendor:get_paths", plugin_factory)]
    with patch.object(plugin_loader, "entry_points", return_value=eps):
        sources = skills_sources_for("postexploit")

    assert sources[0] == "/skills/standard/post-exploit/"
    assert "/skills/shared/" in sources
    assert "/skills/benchmark/" in sources
    assert sources[-2:] == plugin_paths


def test_role_registry_matches_runtime_skill_directories() -> None:
    for role, skill_dir in (
        ("postexploit", "post-exploit"),
        ("cloud_hunter", "cloud"),
        ("recon", "recon"),
    ):
        spec = RoleRegistry.get(role)
        assert spec is not None
        assert spec.skill_sources[0] == f"/skills/standard/{skill_dir}/"
        assert spec.skill_sources[1] == "/skills/shared/"
