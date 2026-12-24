"""Path-safety tests for ``decepticon.runtime.event_log`` (issue #1789).

A symlink planted in a shared workspace must not let the event log append
outside its engagement root. These tests pin the containment guard: the
pure ``_is_within`` check, refusal at construction when a link already
redirects the path, and refusal on append when a link is planted after init.
"""

from __future__ import annotations

import os
from pathlib import Path

import pytest

from decepticon.runtime.event_log import (
    EventLog,
    EventLogPathError,
    EventType,
    _is_within,
)


def _symlinks_supported(tmp_path: Path) -> bool:
    try:
        (tmp_path / "_t").symlink_to(tmp_path)
    except (OSError, NotImplementedError):
        return False
    (tmp_path / "_t").unlink()
    return True


def test_is_within_lexical() -> None:
    root = Path("/ws/engagements/x").resolve()
    assert _is_within(root, root)
    assert _is_within(root, root / "events.jsonl")
    assert not _is_within(root, Path("/ws/other/events.jsonl").resolve())
    assert not _is_within(root, Path("/etc/passwd").resolve())


def test_append_inside_workspace_is_unaffected(tmp_path: Path) -> None:
    """The guard is transparent for the normal, link-free path."""
    log = EventLog(workspace_root=tmp_path, engagement_id="eng-ok")
    log.append(EventType.ENGAGEMENT_START, {"i": 0})
    log.append(EventType.ENGAGEMENT_END, {"i": 1})
    assert [e.payload["i"] for e in log.read()] == [0, 1]
    assert _is_within(Path(os.path.realpath(tmp_path)), Path(os.path.realpath(log.path)))


@pytest.mark.skipif(
    not _symlinks_supported(Path(os.environ.get("TEMP", "."))),
    reason="symlink creation not permitted on this platform/user",
)
def test_symlink_redirect_refused_at_init(tmp_path: Path) -> None:
    outside = tmp_path / "outside"
    outside.mkdir()
    ws = tmp_path / "ws"
    ws.mkdir()
    # Plant a symlink where the engagements/ directory would be created.
    (ws / "engagements").symlink_to(outside, target_is_directory=True)
    with pytest.raises(EventLogPathError):
        EventLog(workspace_root=ws, engagement_id="eng-x")
    # Nothing was written through the link.
    assert not any(outside.rglob("events.jsonl"))


def test_symlink_planted_after_init_refused_on_append(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """A link planted between construction and a write is still refused.

    Simulated by making ``os.path.realpath`` resolve the target outside the
    workspace, which is exactly what a freshly-planted symlink would do.
    """
    log = EventLog(workspace_root=tmp_path, engagement_id="eng-toctou")
    log.append(EventType.ENGAGEMENT_START, {})  # clean write succeeds

    escaped = str(tmp_path.parent / "evil" / "events.jsonl")
    target = str(log.path)
    real = os.path.realpath

    def fake_realpath(p, *a, **k):  # noqa: ANN001, ANN002, ANN003
        return escaped if str(p) == target else real(p, *a, **k)

    monkeypatch.setattr(os.path, "realpath", fake_realpath)
    with pytest.raises(EventLogPathError):
        log.append(EventType.AGENT_TURN, {})
