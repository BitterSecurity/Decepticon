"""Test helper: bind a run-state workspace the way ``EngagementContextMiddleware`` does."""

from __future__ import annotations

import contextvars
from pathlib import Path

import pytest

from decepticon_core.utils import engagement_workspace


def bind_run_workspace(monkeypatch: pytest.MonkeyPatch, path: Path) -> None:
    """Make ``current_run_workspace()`` return ``path`` until the test ends."""
    monkeypatch.setattr(
        engagement_workspace,
        "_run_workspace",
        contextvars.ContextVar("test_run_workspace", default=str(path)),
    )
