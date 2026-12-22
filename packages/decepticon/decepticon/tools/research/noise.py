"""Target noise governor: deterministic per-host pacing policy.

Returns a wait/deny decision and scanner-safe flags for quiet, balanced, and
aggressive engagement profiles. Agents must not treat this as permission to
exceed the approved RoE; scope and authorization remain enforced elsewhere.
"""

from __future__ import annotations

import json
import math
import random
import re
import threading
import time
import uuid
from dataclasses import dataclass
from pathlib import Path
from typing import Any
from urllib.parse import urlsplit

from langchain_core.tools import tool

from decepticon_core.utils.engagement_workspace import current_run_workspace

_SAFE_HOST = re.compile(r"^[A-Za-z0-9._:\[\]-]{1,255}$")
_LOCK = threading.Lock()


@dataclass(frozen=True, slots=True)
class NoiseProfile:
    name: str
    rate_per_second: float
    burst: float
    max_in_flight: int
    jitter_min_ms: int
    jitter_max_ms: int
    backoff_base_ms: int
    backoff_max_ms: int
    scanner_flags: dict[str, str]


_PROFILES: dict[str, NoiseProfile] = {
    "quiet": NoiseProfile(
        name="quiet",
        rate_per_second=0.25,
        burst=1.0,
        max_in_flight=1,
        jitter_min_ms=750,
        jitter_max_ms=2500,
        backoff_base_ms=5000,
        backoff_max_ms=300000,
        scanner_flags={
            "nmap": "-T2 --max-rate 20 --max-retries 2",
            "nuclei": "-rl 5 -c 1 -bs 1",
            "ffuf": "-rate 5 -t 1 -p 0.5-1.5",
            "sqlmap": "--delay=2 --threads=1 --timeout=30",
        },
    ),
    "balanced": NoiseProfile(
        name="balanced",
        rate_per_second=2.0,
        burst=4.0,
        max_in_flight=4,
        jitter_min_ms=50,
        jitter_max_ms=400,
        backoff_base_ms=1000,
        backoff_max_ms=60000,
        scanner_flags={
            "nmap": "-T3 --max-rate 200",
            "nuclei": "-rl 50 -c 10",
            "ffuf": "-rate 50 -t 10",
            "sqlmap": "--delay=0 --threads=4",
        },
    ),
    "aggressive": NoiseProfile(
        name="aggressive",
        rate_per_second=10.0,
        burst=20.0,
        max_in_flight=16,
        jitter_min_ms=0,
        jitter_max_ms=75,
        backoff_base_ms=250,
        backoff_max_ms=15000,
        scanner_flags={
            "nmap": "-T4 --min-rate 500",
            "nuclei": "-rl 300 -c 50",
            "ffuf": "-rate 300 -t 40",
            "sqlmap": "--threads=10",
        },
    ),
}


def _json(data: Any) -> str:
    return json.dumps(data, indent=2, default=str, ensure_ascii=False)


def _workspace() -> Path:
    return current_run_workspace()


def _profile_path() -> Path:
    return _workspace() / "noise" / "profile.json"


def _state_path() -> Path:
    return _workspace() / "noise" / "state.json"


def _now() -> float:
    return time.time()


def _profile(name: str) -> NoiseProfile:
    key = name.strip().lower()
    aliases = {
        "low-and-slow": "quiet",
        "low_and_slow": "quiet",
        "fast": "aggressive",
        "": "balanced",
    }
    key = aliases.get(key, key)
    if key not in _PROFILES:
        raise ValueError(f"unknown noise profile: {name!r} (valid: quiet, balanced, aggressive)")
    return _PROFILES[key]


def _config(profile: NoiseProfile) -> dict[str, Any]:
    return {
        "profile": profile.name,
        "rate_per_second": profile.rate_per_second,
        "burst": profile.burst,
        "max_in_flight": profile.max_in_flight,
        "jitter_ms": [profile.jitter_min_ms, profile.jitter_max_ms],
        "backoff_ms": [profile.backoff_base_ms, profile.backoff_max_ms],
        "retry_on_status": [429, 503],
        "scanner_flags": profile.scanner_flags,
    }


def _read_json(path: Path) -> dict[str, Any] | None:
    if not path.is_file():
        return None
    try:
        loaded = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        raise ValueError(f"noise state is unreadable: {exc}") from exc
    if not isinstance(loaded, dict):
        raise ValueError("noise state is malformed")
    return loaded


def _write_json(path: Path, value: dict[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(f".{path.name}.{uuid.uuid4().hex}.tmp")
    tmp.write_text(json.dumps(value, indent=2, sort_keys=True, default=str), encoding="utf-8")
    tmp.replace(path)


def _active_profile(workspace: Path) -> NoiseProfile:
    saved = _read_json(workspace / "noise" / "profile.json")
    name = saved.get("profile") if isinstance(saved, dict) else None
    return _profile(str(name) if isinstance(name, str) else "balanced")


def _host_key(raw: str) -> str:
    raw = raw.strip()
    if not raw:
        raise ValueError("host or url is required")
    parsed = urlsplit(raw if "://" in raw else f"http://{raw}")
    host = (parsed.hostname or "").lower()
    if not host:
        raise ValueError("host or url is invalid")
    key = f"{host}:{parsed.port}" if parsed.port is not None else host
    if not _SAFE_HOST.match(key):
        raise ValueError("host contains unsupported characters")
    return key


def _host_entry(
    state: dict[str, Any], host: str, profile: NoiseProfile, now: float
) -> dict[str, Any]:
    hosts = state.setdefault("hosts", {})
    if not isinstance(hosts, dict):
        raise ValueError("noise host state is malformed")
    entry = hosts.get(host)
    if not isinstance(entry, dict):
        entry = {
            "tokens": profile.burst,
            "updated_at": now,
            "in_flight": 0,
            "consecutive_failures": 0,
            "blocked_until": 0.0,
        }
        hosts[host] = entry
    elapsed = max(0.0, now - float(entry.get("updated_at", now)))
    tokens = float(entry.get("tokens", profile.burst))
    entry["tokens"] = min(profile.burst, tokens + elapsed * profile.rate_per_second)
    entry["updated_at"] = now
    return entry


@tool
def set_noise_profile(profile: str = "balanced") -> str:
    """Set the engagement target-noise profile and return scanner-safe flags."""
    try:
        selected = _profile(profile)
        config = _config(selected)
        config["updated_at"] = _now()
        _write_json(_profile_path(), config)
        return _json(config)
    except (OSError, ValueError) as exc:
        return _json({"error": str(exc)})


@tool
def acquire_request_slot(host: str, profile: str = "") -> str:
    """Ask the target-noise governor for a per-host request slot.

    Honors per-host token rate, in-flight limit, jitter, and 429/503 backoff.
    A denied result includes ``wait_seconds``; wait before retrying.
    """
    try:
        workspace = _workspace()
        host_key = _host_key(host)
        selected = _profile(profile) if profile.strip() else _active_profile(workspace)
        now = _now()
        with _LOCK:
            state = _read_json(workspace / "noise" / "state.json") or {"hosts": {}}
            entry = _host_entry(state, host_key, selected, now)
            blocked_until = float(entry.get("blocked_until", 0.0))
            if blocked_until > now:
                _write_json(workspace / "noise" / "state.json", state)
                return _json(
                    {
                        "allowed": False,
                        "host": host_key,
                        "profile": selected.name,
                        "wait_seconds": math.ceil(blocked_until - now),
                        "jitter_ms": 0,
                        "reason": "backing off after 429/503 responses",
                    }
                )
            in_flight = int(entry.get("in_flight", 0))
            if in_flight >= selected.max_in_flight:
                return _json(
                    {
                        "allowed": False,
                        "host": host_key,
                        "profile": selected.name,
                        "wait_seconds": 1,
                        "jitter_ms": 0,
                        "reason": "per-host in-flight limit reached",
                    }
                )
            tokens = float(entry.get("tokens", 0.0))
            if tokens < 1.0:
                _write_json(workspace / "noise" / "state.json", state)
                wait = math.ceil((1.0 - tokens) / selected.rate_per_second)
                return _json(
                    {
                        "allowed": False,
                        "host": host_key,
                        "profile": selected.name,
                        "wait_seconds": max(1, wait),
                        "jitter_ms": 0,
                        "reason": "per-host rate limit",
                    }
                )
            entry["tokens"] = tokens - 1.0
            entry["in_flight"] = in_flight + 1
            _write_json(workspace / "noise" / "state.json", state)
        jitter_ms = (
            0
            if selected.jitter_max_ms == 0
            else random.randint(selected.jitter_min_ms, selected.jitter_max_ms)
        )
        return _json(
            {
                "allowed": True,
                "host": host_key,
                "profile": selected.name,
                "wait_seconds": 0,
                "jitter_ms": jitter_ms,
                "reason": "slot acquired",
            }
        )
    except (OSError, ValueError) as exc:
        return _json({"error": str(exc)})


@tool
def release_request_slot(host: str, status: int = 0, profile: str = "balanced") -> str:
    """Release a per-host slot and record response status for 429/503 backoff."""
    try:
        workspace = _workspace()
        host_key = _host_key(host)
        selected = _profile(profile)
        now = _now()
        with _LOCK:
            state = _read_json(workspace / "noise" / "state.json") or {"hosts": {}}
            hosts = state.setdefault("hosts", {})
            entry = hosts.get(host_key) if isinstance(hosts, dict) else None
            if not isinstance(entry, dict):
                raise ValueError(f"no host state for {host_key}")
            entry["in_flight"] = max(0, int(entry.get("in_flight", 0)) - 1)
            backoff_seconds = 0.0
            if status in {429, 503}:
                failures = int(entry.get("consecutive_failures", 0)) + 1
                entry["consecutive_failures"] = failures
                delay_ms = min(
                    selected.backoff_base_ms * (2 ** (failures - 1)),
                    selected.backoff_max_ms,
                )
                backoff_seconds = delay_ms / 1000.0
                entry["blocked_until"] = now + backoff_seconds
            else:
                entry["consecutive_failures"] = 0
                entry["blocked_until"] = 0.0
            _write_json(workspace / "noise" / "state.json", state)
        return _json(
            {
                "released": True,
                "host": host_key,
                "profile": selected.name,
                "backoff_seconds": backoff_seconds,
            }
        )
    except (OSError, ValueError) as exc:
        return _json({"error": str(exc)})


@tool
def noise_status() -> str:
    """Read the active noise profile and per-host pacing state."""
    try:
        workspace = _workspace()
        selected = _active_profile(workspace)
        state = _read_json(workspace / "noise" / "state.json") or {"hosts": {}}
        return _json(
            {
                "profile": selected.name,
                "config": _config(selected),
                "hosts": state.get("hosts", {}),
            }
        )
    except (OSError, ValueError) as exc:
        return _json({"error": str(exc)})


NOISE_TOOLS = [
    set_noise_profile,
    acquire_request_slot,
    release_request_slot,
    noise_status,
]
