"""Target noise governor pacing, in-flight limits, and backoff."""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from decepticon.tools.research import noise
from decepticon.tools.research.noise import (
    acquire_request_slot,
    noise_status,
    release_request_slot,
    set_noise_profile,
)

from ._run_workspace import bind_run_workspace


def _json(raw: str) -> dict:
    return json.loads(raw)


def test_set_profile_and_status(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    bind_run_workspace(monkeypatch, tmp_path)
    monkeypatch.setattr(noise, "_now", lambda: 100.0)
    config = _json(set_noise_profile.invoke({"profile": "quiet"}))
    assert config["profile"] == "quiet"
    assert config["max_in_flight"] == 1
    assert "nmap" in config["scanner_flags"]
    status = _json(noise_status.invoke({}))
    assert status["profile"] == "quiet"
    bad = _json(set_noise_profile.invoke({"profile": "turbo"}))
    assert "unknown noise profile" in bad["error"]


def test_in_flight_limit_and_rate_refill(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    bind_run_workspace(monkeypatch, tmp_path)
    clock = [100.0]
    monkeypatch.setattr(noise, "_now", lambda: clock[0])
    set_noise_profile.invoke({"profile": "quiet"})
    first = _json(acquire_request_slot.invoke({"host": "https://api.example.com:8443/x"}))
    assert first["allowed"] is True
    assert first["host"] == "api.example.com:8443"
    blocked = _json(acquire_request_slot.invoke({"host": "api.example.com:8443"}))
    assert blocked["allowed"] is False
    assert "in-flight" in blocked["reason"]
    released = _json(
        release_request_slot.invoke(
            {"host": "api.example.com:8443", "status": 200, "profile": "quiet"}
        )
    )
    assert released["released"] is True
    rate_limited = _json(acquire_request_slot.invoke({"host": "api.example.com:8443"}))
    assert rate_limited["allowed"] is False
    assert rate_limited["reason"] == "per-host rate limit"
    clock[0] += 5.0
    retried = _json(acquire_request_slot.invoke({"host": "api.example.com:8443"}))
    assert retried["allowed"] is True


def test_429_backoff_is_per_host_and_uses_saved_profile(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    bind_run_workspace(monkeypatch, tmp_path)
    clock = [100.0]
    monkeypatch.setattr(noise, "_now", lambda: clock[0])
    set_noise_profile.invoke({"profile": "aggressive"})
    assert _json(acquire_request_slot.invoke({"host": "a.example.com"}))["profile"] == "aggressive"
    released = _json(
        release_request_slot.invoke(
            {"host": "a.example.com", "status": 429, "profile": "aggressive"}
        )
    )
    assert released["backoff_seconds"] == 0.25
    denied = _json(acquire_request_slot.invoke({"host": "a.example.com"}))
    assert denied["allowed"] is False
    assert "backing off" in denied["reason"]
    other_host = _json(acquire_request_slot.invoke({"host": "b.example.com"}))
    assert other_host["allowed"] is True
    clock[0] += 0.3
    assert _json(acquire_request_slot.invoke({"host": "a.example.com"}))["allowed"] is True
