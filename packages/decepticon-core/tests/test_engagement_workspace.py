"""Where an engagement lives: one mapping from name to run-state ``workspace_path``."""

from __future__ import annotations

from pathlib import Path

import pytest

from decepticon_core.utils import engagement_workspace as ew


@pytest.fixture()
def root(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    """``tmp_path`` stands in for the runtime's ``/workspace`` mount."""
    monkeypatch.delenv(ew.BOUND_ENGAGEMENT_ENV, raising=False)
    monkeypatch.setattr(ew, "RUNTIME_ROOT", str(tmp_path))
    return tmp_path


def test_stack_holding_many_engagements_puts_each_under_the_root(root: Path) -> None:
    assert ew.resolve_workspace_path("eng-a") == f"{root}/eng-a"
    assert ew.resolve_workspace_path("eng-b") == f"{root}/eng-b"


def test_bound_stack_is_its_one_engagements_workspace(
    root: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv(ew.BOUND_ENGAGEMENT_ENV, "eng-a")
    assert ew.resolve_workspace_path("eng-a") == str(root)


def test_bound_stack_refuses_any_other_engagement(
    root: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv(ew.BOUND_ENGAGEMENT_ENV, "eng-a")
    with pytest.raises(ew.EngagementBindingError, match="bound to engagement 'eng-a'"):
        ew.resolve_workspace_path("eng-b")


def test_invalid_bound_label_is_rejected(root: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv(ew.BOUND_ENGAGEMENT_ENV, "../sibling")
    with pytest.raises(ValueError, match="Invalid launcher runtime engagement"):
        ew.resolve_workspace_path("eng-a")


@pytest.mark.parametrize("name", ["", "..", "../x", "/root/.ssh", "a/b", "with space", "x" * 129])
def test_unsafe_names_never_become_a_path(root: Path, name: str) -> None:
    with pytest.raises(ValueError, match="invalid engagement name"):
        ew.resolve_workspace_path(name)


def test_process_without_the_runtime_mount_fails_closed(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.delenv(ew.BOUND_ENGAGEMENT_ENV, raising=False)
    monkeypatch.setattr(ew, "RUNTIME_ROOT", str(tmp_path / "absent"))
    with pytest.raises(ew.EngagementBindingError, match="not available in this process"):
        ew.resolve_workspace_path("eng-a")


@pytest.mark.parametrize(
    "surface_env",
    [
        pytest.param({}, id="cli-tui-serve-mcp-scan: only the two contract lines"),
        pytest.param(
            {
                "DECEPTICON_DESKTOP_PROVIDER": "openai",
                "DECEPTICON_DESKTOP_MODEL": "openai/gpt-5",
                "DECEPTICON_DESKTOP_WORKSPACE_ID": "w" * 32,
                "DECEPTICON_DESKTOP_ENGAGEMENT_ID": "e" * 32,
            },
            id="desktop serve",
        ),
        pytest.param({"DECEPTICON_STACK_NAME": "side-by-side"}, id="named stack"),
        pytest.param({"DECEPTICON_ENGAGEMENT": "eng-a"}, id="cli container"),
    ],
)
def test_a_declared_engagement_resolves_the_same_for_every_surface(
    root: Path, monkeypatch: pytest.MonkeyPatch, surface_env: dict[str, str]
) -> None:
    for key, value in surface_env.items():
        monkeypatch.setenv(key, value)
    monkeypatch.setenv(ew.BOUND_ENGAGEMENT_ENV, "eng-a")
    assert ew.resolve_workspace_path("eng-a") == str(root)
    with pytest.raises(ew.EngagementBindingError):
        ew.resolve_workspace_path("eng-b")


def test_the_environment_override_of_the_old_model_is_ignored(
    root: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("DECEPTICON_ENGAGEMENT_WORKSPACE", "/somewhere/else")
    assert ew.resolve_workspace_path("eng-a") == f"{root}/eng-a"


@pytest.mark.parametrize(
    ("path", "expected"),
    [
        ("/workspace", True),
        ("/workspace/eng-a", True),
        ("/workspace/eng-b", False),
        ("/workspace/eng-a/sub", False),
        ("/elsewhere/eng-a", False),
    ],
)
def test_is_workspace_of_accepts_only_the_contract_paths(path: str, expected: bool) -> None:
    assert ew.is_workspace_of("eng-a", path) is expected


def test_run_workspace_is_bound_for_the_call_and_restored_after() -> None:
    with pytest.raises(ew.RunWorkspaceUnbound):
        ew.current_run_workspace()
    with ew.bind_run_workspace("/workspace/eng-a"):
        assert ew.current_run_workspace() == Path("/workspace/eng-a")
        with ew.bind_run_workspace("/workspace/eng-b"):
            assert ew.current_run_workspace() == Path("/workspace/eng-b")
        assert ew.current_run_workspace() == Path("/workspace/eng-a")
    with pytest.raises(ew.RunWorkspaceUnbound):
        ew.current_run_workspace()
