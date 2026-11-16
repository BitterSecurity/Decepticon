"""Shared fixtures for mcp_server unit tests."""

from __future__ import annotations

from pathlib import Path

import pytest

from decepticon_core.utils import engagement_workspace
# The bridge is built on the optional [mcp] extra. Skip the directory when it
# is absent (default local/dev lane) so collection does not error; the
# mcp-installed CI lane exercises these tests.
pytest.importorskip("mcp")


@pytest.fixture()
def runtime_root(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    """A stack that holds many engagements: ``tmp_path`` stands in for ``/workspace``."""
    monkeypatch.delenv(engagement_workspace.BOUND_ENGAGEMENT_ENV, raising=False)
    monkeypatch.setattr(engagement_workspace, "RUNTIME_ROOT", str(tmp_path))
    return tmp_path


@pytest.fixture()
def _roe_hermetic(runtime_root: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    """Keep the creation-time RoE gate hermetic for MCP-path tests.

    ``start_engagement`` now materializes ``plan/roe.json`` from the creation
    scope and passively enriches hostname targets via crt.sh. Tests that only
    exercise other tool behavior must neither touch the network nor write to
    the real runtime workspace. Returns the root the engagements are created under.
    """
    monkeypatch.setattr(
        "decepticon.roe_materialization.expand_targets",
        lambda targets, **_: list(targets),
    )
    return runtime_root
