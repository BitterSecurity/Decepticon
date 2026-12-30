"""Tests for materialize_engagement_roe — creation-time enforced RoE gate."""

from __future__ import annotations

import json
import os
from collections.abc import Callable
from pathlib import Path

import pytest

from decepticon.roe_materialization import materialize_engagement_roe, provision_engagement
from decepticon_core.utils import engagement_workspace, trusted_state
from decepticon_core.utils.trusted_state import TrustedStateError


@pytest.fixture()
def workspace(tmp_path: Path) -> Path:
    """The run-state workspace_path the RoE must land at."""
    return tmp_path


def _roe_path(workspace: Path) -> Path:
    return workspace / "plan" / "roe.json"


def _no_discovery(url: str) -> str:
    return "[]"


def _static_ct(hosts: list[str]) -> Callable[[str], str]:
    body = json.dumps([{"name_value": "\n".join(hosts)}])

    def fetch(url: str) -> str:
        return body

    return fetch


def test_writes_always_enforced_roe(workspace: Path) -> None:
    materialize_engagement_roe(
        "eng1", ["elice.io"], workspace_path=str(workspace), fetch=_no_discovery
    )
    roe = json.loads(_roe_path(workspace).read_text())
    assert roe["engagement_name"] == "eng1"
    assert roe["machine_enforcement"]["in_scope"] == ["elice.io"]


def test_roe_lands_at_the_given_workspace_path_not_the_environment(
    workspace: Path, tmp_path_factory: pytest.TempPathFactory, monkeypatch: pytest.MonkeyPatch
) -> None:
    elsewhere = tmp_path_factory.mktemp("elsewhere")
    monkeypatch.setenv("DECEPTICON_ENGAGEMENT_WORKSPACE", str(elsewhere))
    materialize_engagement_roe(
        "eng0", ["elice.io"], workspace_path=str(workspace), fetch=_no_discovery
    )
    assert _roe_path(workspace).is_file()
    assert not _roe_path(elsewhere).exists()


def test_no_in_scope_target_fails_closed(workspace: Path) -> None:
    with pytest.raises(ValueError, match="in-scope"):
        materialize_engagement_roe(
            "eng2", ["", "   "], workspace_path=str(workspace), fetch=_no_discovery
        )
    assert not _roe_path(workspace).exists()


def test_never_overwrites_existing_roe(workspace: Path) -> None:
    destination = _roe_path(workspace)
    destination.parent.mkdir(parents=True)
    destination.write_text('{"reviewed": true}')
    materialize_engagement_roe(
        "eng3", ["elice.io"], workspace_path=str(workspace), fetch=_no_discovery
    )
    assert destination.read_text() == '{"reviewed": true}'


def test_existing_workspace_scope_is_not_silently_trusted(
    workspace: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    destination = _roe_path(workspace)
    destination.parent.mkdir(parents=True)
    destination.write_text('{"reviewed": true}')
    trusted = workspace.parent / "trusted"
    monkeypatch.setenv("DECEPTICON_TRUSTED_STATE_DIR", str(trusted))
    with pytest.raises(TrustedStateError, match="missing or unreadable"):
        materialize_engagement_roe(
            "eng3", ["elice.io"], workspace_path=str(workspace), fetch=_no_discovery
        )
    assert not (trusted / "roe.json").exists()


def test_trusted_publication_failure_leaves_no_workspace_scope(
    workspace: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("DECEPTICON_TRUSTED_STATE_DIR", str(workspace.parent / "trusted"))

    def refuse(_workspace: str, _payload: bytes) -> None:
        raise TrustedStateError("trusted mount is read-only")

    monkeypatch.setattr(trusted_state, "publish_trusted_roe", refuse)
    with pytest.raises(TrustedStateError, match="read-only"):
        materialize_engagement_roe(
            "eng-new", ["elice.io"], workspace_path=str(workspace), fetch=_no_discovery
        )
    assert not _roe_path(workspace).exists()


def test_workspace_write_retry_uses_identical_trusted_scope(
    workspace: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    trusted = workspace.parent / "trusted"
    monkeypatch.setenv("DECEPTICON_TRUSTED_STATE_DIR", str(trusted))
    real_link = os.link
    interrupted = False

    def fail_once(source: str | Path, destination: str | Path) -> None:
        nonlocal interrupted
        if Path(destination) == _roe_path(workspace) and not interrupted:
            interrupted = True
            raise OSError("workspace write interrupted")
        real_link(source, destination)

    monkeypatch.setattr(os, "link", fail_once)
    with pytest.raises(OSError, match="interrupted"):
        materialize_engagement_roe(
            "eng-new", ["elice.io"], workspace_path=str(workspace), fetch=_no_discovery
        )
    assert not _roe_path(workspace).exists()
    assert (trusted / "roe.json").is_file()
    materialize_engagement_roe(
        "eng-new", ["elice.io"], workspace_path=str(workspace), fetch=_no_discovery
    )
    assert _roe_path(workspace).read_bytes() == (trusted / "roe.json").read_bytes()


def test_symlinked_plan_directory_is_refused(workspace: Path) -> None:
    outside = workspace.parent / "outside"
    outside.mkdir()
    (workspace / "plan").symlink_to(outside, target_is_directory=True)
    with pytest.raises(ValueError, match="real directory"):
        materialize_engagement_roe(
            "eng-new", ["elice.io"], workspace_path=str(workspace), fetch=_no_discovery
        )
    assert not (outside / "roe.json").exists()


def test_passive_discovery_enriches_in_scope(workspace: Path) -> None:
    materialize_engagement_roe(
        "eng4",
        ["elice.io"],
        workspace_path=str(workspace),
        fetch=_static_ct(["app.elice.io", "evil.com"]),
    )
    roe = json.loads(_roe_path(workspace).read_text())
    assert roe["machine_enforcement"]["in_scope"] == ["elice.io", "app.elice.io"]


def test_wildcard_target_keeps_only_one_label_discovery(workspace: Path) -> None:
    materialize_engagement_roe(
        "eng5",
        ["*.elice.io"],
        workspace_path=str(workspace),
        fetch=_static_ct(["app.elice.io", "deep.app.elice.io", "elice.io"]),
    )
    roe = json.loads(_roe_path(workspace).read_text())
    assert roe["machine_enforcement"]["in_scope"] == [
        "*.elice.io",
        "app.elice.io",
    ]


def test_path_target_is_rejected_by_core_normalization(workspace: Path) -> None:
    """The SAST entry was removed (#1059): a filesystem path is just a
    fragment, and a path-only engagement fails closed — no empty in-scope
    RoE is ever written."""
    scan_root = workspace / "repo"
    scan_root.mkdir()
    (scan_root / "app.py").write_text("x")
    with pytest.raises(ValueError, match="in-scope"):
        materialize_engagement_roe(
            "eng6", [str(scan_root)], workspace_path=str(workspace), fetch=_no_discovery
        )
    assert not _roe_path(workspace).exists()


def test_mixed_path_and_host_targets_keep_network_scope(workspace: Path) -> None:
    scan_root = workspace / "repo-mixed"
    scan_root.mkdir()
    materialize_engagement_roe(
        "eng7", ["elice.io", str(scan_root)], workspace_path=str(workspace), fetch=_no_discovery
    )
    roe = json.loads(_roe_path(workspace).read_text())
    assert roe["machine_enforcement"]["in_scope"] == ["elice.io"]


def test_dead_network_targets_refuse_even_alongside_paths(workspace: Path) -> None:
    scan_root = workspace / "repo-dead"
    scan_root.mkdir()
    with pytest.raises(ValueError, match="in-scope"):
        materialize_engagement_roe(
            "eng8", ["*.", str(scan_root)], workspace_path=str(workspace), fetch=_no_discovery
        )
    assert not _roe_path(workspace).exists()


def test_nonexistent_absolute_path_is_not_a_path_target(workspace: Path) -> None:
    with pytest.raises(ValueError, match="in-scope"):
        materialize_engagement_roe(
            "eng9", ["/nonexistent/scan/dir"], workspace_path=str(workspace), fetch=_no_discovery
        )
    assert not _roe_path(workspace).exists()


def test_relative_dot_target_fails_closed(
    workspace: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.chdir(tmp_path)
    (tmp_path / "src").mkdir()
    with pytest.raises(ValueError, match="in-scope"):
        materialize_engagement_roe(
            "eng10", ["./"], workspace_path=str(workspace), fetch=_no_discovery
        )
    assert not _roe_path(workspace).exists()


def test_bare_existing_fragment_is_a_host_name(workspace: Path) -> None:
    """A bare label is no longer classified as a path (no path targets since
    #1059): it becomes an ordinary host entry like any other target."""
    materialize_engagement_roe("eng11", ["src"], workspace_path=str(workspace), fetch=_no_discovery)
    roe = json.loads(_roe_path(workspace).read_text())
    assert roe["machine_enforcement"]["in_scope"] == ["src"]


def test_nonexistent_hostname_stays_network_target(workspace: Path) -> None:
    materialize_engagement_roe(
        "eng12", ["unregistered-host.example"], workspace_path=str(workspace), fetch=_no_discovery
    )
    roe = json.loads(_roe_path(workspace).read_text())
    assert roe["machine_enforcement"]["in_scope"] == ["unregistered-host.example"]


@pytest.fixture()
def runtime_root(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    """``tmp_path`` stands in for the runtime's ``/workspace`` mount, nothing declared."""
    monkeypatch.delenv(engagement_workspace.BOUND_ENGAGEMENT_ENV, raising=False)
    monkeypatch.setattr(engagement_workspace, "RUNTIME_ROOT", str(tmp_path))
    return tmp_path


def test_provision_engagement_writes_the_roe_at_the_path_it_returns(runtime_root: Path) -> None:
    path = provision_engagement("eng-p", ["elice.io"], fetch=_no_discovery)
    assert path == f"{runtime_root}/eng-p"
    assert (Path(path) / "plan" / "roe.json").is_file()


def test_provision_engagement_with_a_declared_engagement_uses_the_mount_itself(
    runtime_root: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv(engagement_workspace.BOUND_ENGAGEMENT_ENV, "eng-p")
    path = provision_engagement("eng-p", ["elice.io"], fetch=_no_discovery)
    assert path == str(runtime_root)
    assert _roe_path(runtime_root).is_file()


def test_provision_engagement_refuses_a_foreign_name_before_writing(
    runtime_root: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv(engagement_workspace.BOUND_ENGAGEMENT_ENV, "eng-p")
    with pytest.raises(engagement_workspace.EngagementBindingError):
        provision_engagement("eng-other", ["elice.io"], fetch=_no_discovery)
    assert list(runtime_root.iterdir()) == []
