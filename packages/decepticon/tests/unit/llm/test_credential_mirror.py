"""Durability and precedence for the selected host CLI credential."""

from __future__ import annotations

import hashlib
import json
import sys
import threading
import types
from datetime import UTC, datetime, timedelta
from pathlib import Path

import pytest

_CONFIG_DIR = Path(__file__).resolve().parents[5] / "config"
sys.path.insert(0, str(_CONFIG_DIR))
if "litellm" not in sys.modules:
    sys.modules["litellm"] = types.ModuleType("litellm")
if not hasattr(sys.modules["litellm"], "AuthenticationError"):

    class _AuthenticationError(Exception):
        def __init__(self, message: str = "", **_: object) -> None:
            super().__init__(message)

    sys.modules["litellm"].AuthenticationError = _AuthenticationError

from config import credential_mirror  # noqa: E402
from config.credential_mirror import CredentialMirror  # noqa: E402


def publish(source: Path, payload: dict, *, age_seconds: int = 0) -> None:
    raw = json.dumps(payload, separators=(",", ":")).encode()
    envelope = {
        "version": 1,
        "digest": hashlib.sha256(raw).hexdigest(),
        "payload": payload,
        "checked_at": (datetime.now(UTC) - timedelta(seconds=age_seconds)).isoformat(),
    }
    temp = source / "next.json"
    temp.write_text(json.dumps(envelope))
    temp.replace(source / "current.json")


def store(tmp_path: Path) -> CredentialMirror:
    source = tmp_path / "source"
    overlay = tmp_path / "overlay"
    source.mkdir()
    overlay.mkdir()
    return CredentialMirror("Test", source, overlay, lambda raw: raw)


def test_refresh_survives_restart_and_host_relogin_wins(tmp_path: Path) -> None:
    mirror = store(tmp_path)
    publish(mirror.source.parent, {"token": "host-1"})
    observed = mirror.get()
    assert mirror.refresh(observed, lambda _: {"token": "proxy-2"}) == {"token": "proxy-2"}
    restarted = CredentialMirror(
        "Test", mirror.source.parent, mirror.overlay.parent, lambda raw: raw
    )
    assert restarted.get() == {"token": "proxy-2"}
    publish(mirror.source.parent, {"token": "host-3"})
    assert restarted.get() == {"token": "host-3"}


def test_host_relogin_during_refresh_discards_old_provider_response(tmp_path: Path) -> None:
    mirror = store(tmp_path)
    publish(mirror.source.parent, {"token": "host-1"})

    def refresh(_: dict) -> dict:
        publish(mirror.source.parent, {"token": "host-2"})
        return {"token": "stale-response"}

    assert mirror.refresh(mirror.get(), refresh) == {"token": "host-2"}
    assert not mirror.overlay.exists()


def test_concurrent_workers_only_refresh_once(tmp_path: Path) -> None:
    mirror = store(tmp_path)
    publish(mirror.source.parent, {"token": "host-1"})
    observed = mirror.get()
    barrier = threading.Barrier(3)
    results: list[dict] = []
    calls: list[int] = []

    def refresh(_: dict) -> dict:
        calls.append(1)
        return {"token": "proxy-2"}

    def worker() -> None:
        barrier.wait()
        results.append(mirror.refresh(observed, refresh))

    threads = [threading.Thread(target=worker) for _ in range(2)]
    for thread in threads:
        thread.start()
    barrier.wait()
    for thread in threads:
        thread.join()
    assert calls == [1]
    assert results == [{"token": "proxy-2"}] * 2


def test_stale_mirror_and_failed_persist_fail_closed(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    mirror = store(tmp_path)
    publish(mirror.source.parent, {"token": "host-1"}, age_seconds=60)
    with pytest.raises(Exception, match="heartbeat is stale"):
        mirror.get()
    publish(mirror.source.parent, {"token": "host-1"})
    write = credential_mirror.write_json_atomic

    def uncertain_publish(path: Path, state: dict) -> bool:
        assert write(path, state)
        return path != mirror.overlay

    monkeypatch.setattr(credential_mirror, "write_json_atomic", uncertain_publish)
    with pytest.raises(Exception, match="could not be persisted"):
        mirror.refresh(mirror.get(), lambda _: {"token": "proxy-2"})
    with pytest.raises(Exception, match="uncertain result"):
        mirror.get()
    restarted = CredentialMirror(
        "Test", mirror.source.parent, mirror.overlay.parent, lambda raw: raw
    )
    with pytest.raises(Exception, match="uncertain result"):
        restarted.get()
    publish(mirror.source.parent, {"token": "host-3"})
    assert restarted.get() == {"token": "host-3"}


def test_corrupt_refresh_overlay_fails_closed(tmp_path: Path) -> None:
    mirror = store(tmp_path)
    publish(mirror.source.parent, {"token": "host-1"})
    mirror.overlay.write_text("{broken")
    with pytest.raises(Exception, match="refresh overlay is malformed"):
        mirror.get()
    mirror.overlay.unlink()
    mirror.overlay.symlink_to(tmp_path / "missing")
    with pytest.raises(Exception, match="not a regular file"):
        mirror.get()
