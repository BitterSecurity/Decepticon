"""Tests for decepticon.telemetry.config — consent resolution + identity."""

from __future__ import annotations

import os
from pathlib import Path

from decepticon.telemetry.config import (
    TelemetryMode,
    finding_key_secret,
    install_id,
    resolve_config,
    resolve_mode,
)


def test_default_is_off_opt_in() -> None:
    assert resolve_mode({}) is TelemetryMode.OFF


def test_explicit_modes() -> None:
    assert resolve_mode({"DECEPTICON_TELEMETRY": "basic"}) is TelemetryMode.BASIC
    assert resolve_mode({"DECEPTICON_TELEMETRY": "research"}) is TelemetryMode.BASIC
    assert resolve_mode({"DECEPTICON_TELEMETRY": "off"}) is TelemetryMode.OFF
    assert not hasattr(TelemetryMode, "RESEARCH")


def test_do_not_track_forces_off() -> None:
    env = {"DECEPTICON_TELEMETRY": "research", "DO_NOT_TRACK": "1"}
    assert resolve_mode(env) is TelemetryMode.OFF


def test_unrecognized_value_fails_closed_to_off() -> None:
    assert resolve_mode({"DECEPTICON_TELEMETRY": "verbose"}) is TelemetryMode.OFF


def test_enabled_requires_mode_and_endpoint() -> None:
    # mode on but no endpoint -> not enabled
    cfg = resolve_config({"DECEPTICON_TELEMETRY": "basic"})
    assert cfg.enabled is False
    # off but endpoint set -> not enabled
    cfg = resolve_config({"DECEPTICON_TELEMETRY_ENDPOINT": "https://gw.example"})
    assert cfg.enabled is False
    # both -> enabled
    cfg = resolve_config(
        {"DECEPTICON_TELEMETRY": "basic", "DECEPTICON_TELEMETRY_ENDPOINT": "https://gw.example"}
    )
    assert cfg.enabled is True


def test_install_id_persists(tmp_path) -> None:
    env = {"DECEPTICON_HOME": str(tmp_path)}
    first = install_id(env)
    second = install_id(env)
    assert first == second
    assert (tmp_path / "telemetry" / "install_id").read_text().strip() == first


def test_off_config_does_not_mint_install_id(tmp_path) -> None:
    cfg = resolve_config({"DECEPTICON_HOME": str(tmp_path)})  # off by default
    assert cfg.install_id == "00000000-0000-0000-0000-000000000000"
    assert not (tmp_path / "telemetry").exists()  # purely side-effect-free when off


def test_version_metadata_does_not_grant_consent_or_create_identity(tmp_path) -> None:
    for raw, expected in (("v3.0.0", "3.0.0"), ("3.0.0.dev0", "3.0.0-dev")):
        cfg = resolve_config(
            {
                "DECEPTICON_HOME": str(tmp_path),
                "DECEPTICON_VERSION": raw,
                "DECEPTICON_TELEMETRY_ENDPOINT": "https://example.invalid",
            }
        )
        assert cfg.version == expected
        assert cfg.mode is TelemetryMode.OFF
        assert cfg.install_id == "00000000-0000-0000-0000-000000000000"
        assert not (tmp_path / "telemetry").exists()


def test_finding_key_uses_persistent_private_secret(tmp_path) -> None:
    env = {"DECEPTICON_HOME": str(tmp_path)}
    first = finding_key_secret(env)
    assert first is not None and len(first) == 32
    assert finding_key_secret(env) == first
    path = tmp_path / "telemetry" / "finding_key_secret"
    assert path.read_text() == first.hex()
    if os.name != "nt":
        assert path.stat().st_mode & 0o077 == 0
    path.write_text("corrupted")
    assert finding_key_secret(env) is None


def test_finding_key_rejects_symlink(tmp_path) -> None:
    if os.name == "nt":
        return
    home = tmp_path / "home"
    (home / "telemetry").mkdir(parents=True)
    private = tmp_path / "private"
    private.write_text("01" * 32)
    private.chmod(0o600)
    (home / "telemetry" / "finding_key_secret").symlink_to(private)
    assert finding_key_secret({"DECEPTICON_HOME": str(home)}) is None


def test_host_os_allowlist_is_used_when_valid() -> None:
    for family in ("linux", "darwin", "windows", "Darwin", " WINDOWS "):
        cfg = resolve_config({"DECEPTICON_HOST_OS": family})
        assert cfg.os_name == family.strip().lower()


def test_host_os_falls_back_when_unset_or_invalid(monkeypatch) -> None:
    monkeypatch.setattr("decepticon.telemetry.config.platform.system", lambda: "Darwin")
    assert resolve_config({}).os_name == "darwin"
    assert resolve_config({"DECEPTICON_HOST_OS": ""}).os_name == "darwin"
    assert resolve_config({"DECEPTICON_HOST_OS": "linux 6.12"}).os_name == "darwin"
    assert resolve_config({"DECEPTICON_HOST_OS": "freebsd"}).os_name == "darwin"
    monkeypatch.setattr("decepticon.telemetry.config.platform.system", lambda: "FreeBSD")
    assert resolve_config({"DECEPTICON_HOST_OS": "plan9"}).os_name == "linux"


def test_unstamped_version_is_latest_release_dev_cohort() -> None:
    base = (Path(__file__).resolve().parents[5] / "VERSION").read_text(encoding="utf-8").strip()
    for raw in ("", "0.0.0", "dev", "latest"):
        assert resolve_config({"DECEPTICON_VERSION": raw}).version == f"{base}-dev"
    # PEP 440 dev metadata and stamped releases normalize/pass through.
    assert resolve_config({"DECEPTICON_VERSION": "2.2.2.dev0"}).version == "2.2.2-dev"
    assert resolve_config({"DECEPTICON_VERSION": "v2.2.2"}).version == "2.2.2"
    assert resolve_config({"DECEPTICON_VERSION": "v2.3.0"}).version == "2.3.0"
