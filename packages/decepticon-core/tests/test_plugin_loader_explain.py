"""Tests for ``explain_enabled_bundles`` — plugin-tier resolution report."""

from __future__ import annotations

from pathlib import Path

from decepticon_core.plugin_loader import (
    _enabled_bundles,
    explain_enabled_bundles,
    is_bundle_enabled,
)


def _clear_env(monkeypatch) -> None:
    monkeypatch.delenv("DECEPTICON_PLUGINS", raising=False)


def test_default_tier_when_nothing_is_configured(tmp_path: Path, monkeypatch) -> None:
    _clear_env(monkeypatch)
    monkeypatch.chdir(tmp_path)

    resolution = explain_enabled_bundles()

    assert resolution.source == "default"
    assert resolution.value is None
    assert resolution.enabled == frozenset({"standard"})
    assert _enabled_bundles() == resolution.enabled


def test_local_toml_tier_wins_over_pyproject(tmp_path: Path, monkeypatch) -> None:
    _clear_env(monkeypatch)
    monkeypatch.chdir(tmp_path)
    (tmp_path / ".decepticon.toml").write_text(
        '[plugins]\nenabled = ["standard", "vendor"]\n', encoding="utf-8"
    )
    (tmp_path / "pyproject.toml").write_text(
        '[tool.decepticon.plugins]\nenabled = ["ignored"]\n', encoding="utf-8"
    )

    resolution = explain_enabled_bundles()

    assert resolution.source == "local_toml"
    assert resolution.value == "standard,vendor"
    assert resolution.enabled == frozenset({"standard", "vendor"})
    assert _enabled_bundles() == resolution.enabled


def test_pyproject_tier_is_used_when_no_local_toml(tmp_path: Path, monkeypatch) -> None:
    _clear_env(monkeypatch)
    monkeypatch.chdir(tmp_path)
    (tmp_path / "pyproject.toml").write_text(
        '[tool.decepticon.plugins]\nenabled = ["plugins"]\n', encoding="utf-8"
    )

    resolution = explain_enabled_bundles()

    assert resolution.source == "pyproject"
    assert resolution.value == "plugins"
    assert resolution.enabled == frozenset({"plugins"})
    assert _enabled_bundles() == resolution.enabled


def test_env_tier_wins_over_config_files(tmp_path: Path, monkeypatch) -> None:
    monkeypatch.setenv("DECEPTICON_PLUGINS", "standard, vendor")
    monkeypatch.chdir(tmp_path)
    (tmp_path / ".decepticon.toml").write_text(
        '[plugins]\nenabled = ["ignored"]\n', encoding="utf-8"
    )

    resolution = explain_enabled_bundles()

    assert resolution.source == "env"
    assert resolution.value == "standard, vendor"
    assert resolution.enabled == frozenset({"standard", "vendor"})
    assert _enabled_bundles() == resolution.enabled


def test_env_wildcard_reports_all_bundles(tmp_path: Path, monkeypatch) -> None:
    monkeypatch.setenv("DECEPTICON_PLUGINS", "*")
    monkeypatch.chdir(tmp_path)

    resolution = explain_enabled_bundles()

    assert resolution.source == "env"
    assert resolution.value == "*"
    assert resolution.enabled == frozenset({"*"})
    assert is_bundle_enabled("anything") is True


def test_env_empty_allowlist_fails_closed(tmp_path: Path, monkeypatch) -> None:
    monkeypatch.setenv("DECEPTICON_PLUGINS", ",")
    monkeypatch.chdir(tmp_path)

    resolution = explain_enabled_bundles()

    assert resolution.source == "env"
    assert resolution.enabled == frozenset()
    assert is_bundle_enabled("standard") is False


def test_config_empty_allowlist_fails_closed(tmp_path: Path, monkeypatch) -> None:
    _clear_env(monkeypatch)
    monkeypatch.chdir(tmp_path)
    (tmp_path / ".decepticon.toml").write_text("[plugins]\nenabled = []\n", encoding="utf-8")

    resolution = explain_enabled_bundles()

    assert resolution.source == "local_toml"
    assert resolution.enabled == frozenset()
    assert is_bundle_enabled("standard") is False
