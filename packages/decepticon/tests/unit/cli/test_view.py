"""Tests for ``decepticon-cli view``."""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from decepticon.cli import view


def _envelope(workspace: Path) -> dict[str, object]:
    return {
        "url": "http://127.0.0.1:9999/?token=fixture",
        "host": "127.0.0.1",
        "port": 9999,
        "token": "fixture",
        "workspace": str(workspace),
    }


def test_view_json_prints_envelope(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    calls: list[dict[str, object]] = []

    def fake_start_viewer(**kwargs: object) -> dict[str, object]:
        calls.append(kwargs)
        return _envelope(tmp_path)

    monkeypatch.setattr(view, "start_viewer", fake_start_viewer)
    code = view.main([str(tmp_path), "--no-open", "--json"])
    assert code == 0
    assert calls == [
        {
            "workspace": str(tmp_path.resolve()),
            "host": "127.0.0.1",
            "port": 0,
            "open_browser": False,
        }
    ]
    assert json.loads(capsys.readouterr().out) == _envelope(tmp_path)


def test_view_rejects_missing_workspace(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    called = False

    def fake_start_viewer(**_kwargs: object) -> dict[str, object]:
        nonlocal called
        called = True
        return {}

    monkeypatch.setattr(view, "start_viewer", fake_start_viewer)
    missing = tmp_path / "missing"
    code = view.main([str(missing)])
    assert code == view.EXIT_CONFIG
    assert not called
    assert "workspace not found" in capsys.readouterr().err


def test_view_warns_when_binding_beyond_loopback(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    monkeypatch.setattr(view, "start_viewer", lambda **_kwargs: _envelope(tmp_path))
    code = view.main([str(tmp_path), "--host", "0.0.0.0", "--no-open"])
    assert code == 0
    captured = capsys.readouterr()
    assert "binding beyond loopback" in captured.err
    assert "Decepticon viewer:" in captured.out
