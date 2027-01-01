"""Trusted host-only RoE state outside the agent-writable workspace."""

from __future__ import annotations

import json
import os
from pathlib import Path

import pytest

from decepticon.middleware.roe import _load_rules_for_workspace as load_machine_enforcement
from decepticon_core.utils.trusted_state import (
    MAX_ROE_BYTES,
    TrustedStateError,
    publish_trusted_roe,
    read_roe_bytes,
    trusted_state_dir,
)


def _write_workspace_roe(workspace: Path, payload: dict) -> bytes:
    plan = workspace / "plan"
    plan.mkdir(parents=True, exist_ok=True)
    raw = json.dumps(payload).encode()
    (plan / "roe.json").write_bytes(raw)
    return raw


def test_trusted_roe_is_authority_and_workspace_tamper_fails_closed(tmp_path, monkeypatch):
    workspace = tmp_path / "engagement"
    trusted = tmp_path / "trusted-engagement"
    monkeypatch.setenv("DECEPTICON_TRUSTED_STATE_DIR", str(trusted))
    raw = _write_workspace_roe(workspace, {"machine_enforcement": {"in_scope": ["in-scope.test"]}})
    publish_trusted_roe(str(workspace), raw)
    assert (trusted / "roe.json").read_bytes() == raw
    assert read_roe_bytes(str(workspace)) == raw
    assert load_machine_enforcement(str(workspace)).configured is True

    # The sandbox rewrites the shared workspace copy to widen scope.
    _write_workspace_roe(
        workspace,
        {"machine_enforcement": {"in_scope": ["in-scope.test", "169.254.169.254"]}},
    )
    with pytest.raises(TrustedStateError, match="differs from the trusted"):
        read_roe_bytes(str(workspace))
    assert load_machine_enforcement(str(workspace)).configured is False


def test_missing_trusted_roe_fails_closed(tmp_path, monkeypatch):
    workspace = tmp_path / "engagement"
    monkeypatch.setenv("DECEPTICON_TRUSTED_STATE_DIR", str(tmp_path / "trusted"))
    _write_workspace_roe(workspace, {"machine_enforcement": {"in_scope": ["a.test"]}})
    with pytest.raises(TrustedStateError, match="missing or unreadable"):
        read_roe_bytes(str(workspace))
    assert load_machine_enforcement(str(workspace)).configured is False


def test_publish_is_create_only_and_supports_overwrite(tmp_path, monkeypatch):
    workspace = tmp_path / "engagement"
    trusted = tmp_path / "trusted"
    monkeypatch.setenv("DECEPTICON_TRUSTED_STATE_DIR", str(trusted))
    first = b'{"machine_enforcement":{"in_scope":["a.test"]}}'
    second = b'{"machine_enforcement":{"in_scope":["b.test"]}}'
    publish_trusted_roe(str(workspace), first)
    publish_trusted_roe(str(workspace), first)  # identical replay is allowed
    with pytest.raises(TrustedStateError, match="already exists"):
        publish_trusted_roe(str(workspace), second)
    assert (trusted / "roe.json").read_bytes() == first
    publish_trusted_roe(str(workspace), second, overwrite=True)
    assert (trusted / "roe.json").read_bytes() == second


def test_root_maps_bound_engagement_and_workspace_contract(tmp_path, monkeypatch):
    monkeypatch.setenv("DECEPTICON_TRUSTED_STATE_ROOT", str(tmp_path))
    monkeypatch.setenv("DECEPTICON_RUNTIME_ENGAGEMENT", "eng-bound")
    assert trusted_state_dir("/workspace") == tmp_path / "eng-bound"
    assert trusted_state_dir("/workspace/eng-other") == tmp_path / "eng-bound"
    monkeypatch.delenv("DECEPTICON_RUNTIME_ENGAGEMENT")
    assert trusted_state_dir("/workspace/eng-other") == tmp_path / "eng-other"
    with pytest.raises(TrustedStateError, match="requires DECEPTICON_RUNTIME_ENGAGEMENT"):
        trusted_state_dir("/workspace")


def test_unconfigured_trusted_state_preserves_workspace_read(tmp_path, monkeypatch):
    monkeypatch.delenv("DECEPTICON_TRUSTED_STATE_ROOT", raising=False)
    monkeypatch.delenv("DECEPTICON_TRUSTED_STATE_DIR", raising=False)
    workspace = tmp_path / "engagement"
    raw = _write_workspace_roe(workspace, {"machine_enforcement": {"in_scope": ["a.test"]}})
    assert read_roe_bytes(str(workspace)) == raw
    assert trusted_state_dir(str(workspace)) is None


@pytest.mark.parametrize("value", ["", "  ", "relative/trusted"])
def test_configured_trusted_location_never_falls_back_to_workspace(tmp_path, monkeypatch, value):
    workspace = tmp_path / "engagement"
    _write_workspace_roe(workspace, {"machine_enforcement": {"in_scope": ["a.test"]}})
    monkeypatch.delenv("DECEPTICON_TRUSTED_STATE_DIR", raising=False)
    monkeypatch.setenv("DECEPTICON_TRUSTED_STATE_ROOT", value)
    with pytest.raises(TrustedStateError, match="nonempty absolute path"):
        read_roe_bytes(str(workspace))


@pytest.mark.skipif(not hasattr(os, "mkfifo"), reason="requires Unix FIFO")
def test_workspace_fifo_is_refused_without_waiting_for_writer(tmp_path, monkeypatch):
    workspace = tmp_path / "engagement"
    trusted = tmp_path / "trusted"
    monkeypatch.setenv("DECEPTICON_TRUSTED_STATE_DIR", str(trusted))
    raw = _write_workspace_roe(workspace, {"machine_enforcement": {"in_scope": ["a.test"]}})
    publish_trusted_roe(str(workspace), raw)
    path = workspace / "plan" / "roe.json"
    path.unlink()
    os.mkfifo(path)
    with pytest.raises(TrustedStateError, match="missing or unreadable"):
        read_roe_bytes(str(workspace))


def test_oversized_workspace_roe_is_refused_before_parsing(tmp_path, monkeypatch):
    workspace = tmp_path / "engagement"
    trusted = tmp_path / "trusted"
    monkeypatch.setenv("DECEPTICON_TRUSTED_STATE_DIR", str(trusted))
    raw = _write_workspace_roe(workspace, {"machine_enforcement": {"in_scope": ["a.test"]}})
    publish_trusted_roe(str(workspace), raw)
    (workspace / "plan" / "roe.json").write_bytes(b"x" * (MAX_ROE_BYTES + 1))
    with pytest.raises(TrustedStateError, match="1 MiB limit"):
        read_roe_bytes(str(workspace))
    assert load_machine_enforcement(str(workspace)).configured is False


def test_oversized_host_roe_is_rejected_at_publication(tmp_path, monkeypatch):
    monkeypatch.setenv("DECEPTICON_TRUSTED_STATE_DIR", str(tmp_path / "trusted"))
    with pytest.raises(TrustedStateError, match="1 MiB limit"):
        publish_trusted_roe(str(tmp_path / "engagement"), b"x" * (MAX_ROE_BYTES + 1))
