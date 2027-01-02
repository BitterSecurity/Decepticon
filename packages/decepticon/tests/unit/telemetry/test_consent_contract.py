"""Shared offline consent cases. Never construct a sender."""

import json
import os
from pathlib import Path
from uuid import UUID

import pytest

from decepticon.telemetry.config import (
    TelemetryMode,
    is_opted_out,
    persisted_mode,
    resolve_config,
    set_opted_out,
    set_persisted_mode,
)
from decepticon.telemetry.local_files import LocalFiles

CONTRACT = Path(__file__).resolve().parents[5] / "contracts/privacy/consent.json"
CASES = json.loads(CONTRACT.read_text(encoding="utf-8"))
MARKERS = json.loads(CONTRACT.with_name("opt-out-markers.json").read_text(encoding="utf-8"))
ENV_KEYS = {
    "choice": "DECEPTICON_TELEMETRY",
    "endpoint": "DECEPTICON_TELEMETRY_ENDPOINT",
    "dnt": "DO_NOT_TRACK",
    "benchmark": "BENCHMARK_MODE",
    "version": "DECEPTICON_VERSION",
}


@pytest.mark.parametrize("case", CASES, ids=lambda case: case["name"])
def test_offline_consent(case: dict, tmp_path: Path) -> None:
    assert not case.keys() - ENV_KEYS.keys() - {"name", "saved", "opt_out", "mode", "enabled"}
    env = {key: case[field] for field, key in ENV_KEYS.items() if field in case}
    env["DECEPTICON_HOME"] = str(tmp_path)
    directory = tmp_path / "telemetry"
    if "saved" in case or case.get("opt_out"):
        directory.mkdir()
    if "saved" in case:
        (directory / "mode").write_text(case["saved"], encoding="utf-8")
    if case.get("opt_out"):
        (directory / "opt_out").touch()

    config = resolve_config(env)
    assert config.mode.value == case["mode"]
    assert config.enabled is case["enabled"]
    if not config.enabled:
        assert UUID(config.install_id).int == 0
        assert config.finding_key_secret is None
        assert not (directory / "install_id").exists()
        assert not (directory / "finding_key_secret").exists()


def test_invalid_utf8_is_not_saved_consent(tmp_path: Path) -> None:
    directory = tmp_path / "telemetry"
    directory.mkdir()
    mode = directory / "mode"
    mode.write_bytes(b"basic\xff")
    env = {
        "DECEPTICON_HOME": str(tmp_path),
        "DECEPTICON_TELEMETRY_ENDPOINT": "https://example.invalid",
    }

    disabled = resolve_config(env)
    assert disabled.mode.value == "off"
    assert not disabled.enabled
    assert UUID(disabled.install_id).int == 0
    assert disabled.finding_key_secret is None
    assert set(directory.iterdir()) == {mode}
    assert mode.read_bytes() == b"basic\xff"

    # Explicit consent still takes precedence. Withdrawing it preserves local files.
    env["DECEPTICON_TELEMETRY"] = "basic"
    assert resolve_config(env).enabled
    files = [directory / name for name in ("install_id", "finding_key_secret")]
    before = [path.read_bytes() for path in files]
    env["DO_NOT_TRACK"] = "1"
    disabled = resolve_config(env)
    assert not disabled.enabled
    assert UUID(disabled.install_id).int == 0
    assert disabled.finding_key_secret is None
    assert [path.read_bytes() for path in files] == before
    assert mode.read_bytes() == b"basic\xff"


@pytest.mark.parametrize("case", MARKERS, ids=lambda case: case["name"])
def test_marker_contract(case: dict, tmp_path: Path) -> None:
    assert set(case) == {"name", "kind", "opted_out"}
    directory = tmp_path / "telemetry"
    marker = directory / "opt_out"
    if case["kind"] == "parent_not_directory":
        directory.write_text("private", encoding="utf-8")
    elif case["kind"] == "parent_symlink":
        target = tmp_path / "other-telemetry"
        target.mkdir()
        try:
            directory.symlink_to(target, target_is_directory=True)
        except (OSError, NotImplementedError):
            pytest.skip("symlink creation is not available")
    else:
        directory.mkdir()
        if case["kind"] == "file":
            marker.write_text("keep", encoding="utf-8")
        elif case["kind"] == "directory":
            marker.mkdir()
        elif case["kind"] == "dangling_symlink":
            try:
                marker.symlink_to("missing")
            except (OSError, NotImplementedError):
                pytest.skip("symlink creation is not available")
        else:
            assert case["kind"] == "absent"
    env = {
        "DECEPTICON_HOME": str(tmp_path),
        "DECEPTICON_TELEMETRY": "basic",
        "DECEPTICON_TELEMETRY_ENDPOINT": "https://example.invalid",
    }
    assert is_opted_out(env) is case["opted_out"]
    config = resolve_config(env)
    assert config.enabled is not case["opted_out"]
    if case["opted_out"]:
        assert UUID(config.install_id).int == 0
        assert config.finding_key_secret is None
        if directory.is_dir():
            assert not (directory / "install_id").exists()
            assert not (directory / "finding_key_secret").exists()


def test_saved_mode_is_bounded_and_regular(tmp_path: Path) -> None:
    directory = tmp_path / "telemetry"
    directory.mkdir()
    path = directory / "mode"
    env = {
        "DECEPTICON_HOME": str(tmp_path),
        "DECEPTICON_TELEMETRY_ENDPOINT": "https://example.invalid",
    }
    path.write_bytes(b" Research\r\n")
    assert persisted_mode(env) is TelemetryMode.BASIC
    path.write_bytes(b"basic" + b" " * 59)
    assert persisted_mode(env) is TelemetryMode.BASIC
    original = b"basic" + b" " * 60
    path.write_bytes(original)
    assert persisted_mode(env) is None
    assert not resolve_config(env).enabled
    assert path.read_bytes() == original
    path.unlink()
    if hasattr(os, "mkfifo"):
        os.mkfifo(path)
        assert persisted_mode(env) is None
        assert not resolve_config(env).enabled
        path.unlink()
    target = tmp_path / "private-mode"
    target.write_text("basic", encoding="utf-8")
    try:
        path.symlink_to(target)
    except (OSError, NotImplementedError):
        pytest.skip("symlink creation is not available")
    assert persisted_mode(env) is None
    assert target.read_text(encoding="utf-8") == "basic"


def test_explicit_reenable_unlinks_dangling_marker_without_touching_target(tmp_path: Path) -> None:
    directory = tmp_path / "telemetry"
    directory.mkdir()
    marker = directory / "opt_out"
    try:
        marker.symlink_to("missing")
    except (OSError, NotImplementedError):
        pytest.skip("symlink creation is not available")
    env = {"DECEPTICON_HOME": str(tmp_path)}
    set_opted_out(True, env)
    assert marker.is_symlink()
    assert not (directory / "missing").exists()
    set_opted_out(False, env)
    assert not marker.is_symlink()
    assert not (directory / "missing").exists()
    set_opted_out(True, env)
    assert marker.read_text(encoding="utf-8") == "opted out\n"


def test_explicit_enable_refuses_linked_saved_mode_without_erasing_refusal(tmp_path: Path) -> None:
    directory = tmp_path / "telemetry"
    directory.mkdir()
    marker = directory / "opt_out"
    marker.write_text("keep refusal", encoding="utf-8")
    target = tmp_path / "private-mode"
    target.write_text("keep target", encoding="utf-8")
    try:
        (directory / "mode").symlink_to(target)
    except (OSError, NotImplementedError):
        pytest.skip("symlink creation is not available")
    env = {"DECEPTICON_HOME": str(tmp_path)}
    with pytest.raises(OSError):
        set_persisted_mode(TelemetryMode.BASIC, env)
    assert marker.read_text(encoding="utf-8") == "keep refusal"
    assert target.read_text(encoding="utf-8") == "keep target"
    assert is_opted_out(env)


def test_opt_out_does_not_rewrite_existing_marker(tmp_path: Path) -> None:
    directory = tmp_path / "telemetry"
    directory.mkdir()
    marker = directory / "opt_out"
    marker.write_bytes(b"existing refusal\n")
    set_opted_out(True, {"DECEPTICON_HOME": str(tmp_path)})
    assert marker.read_bytes() == b"existing refusal\n"


def test_linked_settings_parent_cannot_write_or_clear_refusal(tmp_path: Path) -> None:
    target = tmp_path / "other-telemetry"
    target.mkdir()
    marker = target / "opt_out"
    marker.write_bytes(b"existing refusal\n")
    try:
        (tmp_path / "telemetry").symlink_to(target, target_is_directory=True)
    except (OSError, NotImplementedError):
        pytest.skip("symlink creation is not available")
    env = {"DECEPTICON_HOME": str(tmp_path)}
    with pytest.raises(OSError):
        set_opted_out(True, env)
    with pytest.raises(OSError):
        set_opted_out(False, env)
    with pytest.raises(OSError):
        set_persisted_mode(TelemetryMode.BASIC, env)
    assert marker.read_bytes() == b"existing refusal\n"
    assert not (target / "mode").exists()
    assert is_opted_out(env)


def _swap_settings_after_open(monkeypatch: pytest.MonkeyPatch, home: Path, target: Path) -> Path:
    original_open = LocalFiles.open
    moved = home / "saved-telemetry"
    swapped = False

    def intercepted(cls: type[LocalFiles], path: Path, *, create: bool) -> LocalFiles | None:
        nonlocal swapped
        files = original_open(path, create=create)
        if files is not None and not swapped:
            swapped = True
            (home / "telemetry").rename(moved)
            (home / "telemetry").symlink_to(target, target_is_directory=True)
        return files

    monkeypatch.setattr(LocalFiles, "open", classmethod(intercepted))
    return moved


@pytest.mark.skipif(os.name != "posix", reason="POSIX directory descriptor test")
def test_consent_and_identity_keep_one_directory_when_path_is_replaced(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    home = tmp_path / "home"
    directory = home / "telemetry"
    directory.mkdir(parents=True)
    (directory / "opt_out").write_bytes(b"keep refusal\n")
    target = tmp_path / "target"
    target.mkdir()
    moved = _swap_settings_after_open(monkeypatch, home, target)
    env = {
        "DECEPTICON_HOME": str(home),
        "DECEPTICON_TELEMETRY": "basic",
        "DECEPTICON_TELEMETRY_ENDPOINT": "https://example.invalid",
    }
    config = resolve_config(env)
    assert config.mode is TelemetryMode.OFF
    assert not config.enabled
    assert UUID(config.install_id).int == 0
    assert (moved / "opt_out").read_bytes() == b"keep refusal\n"
    for location in (moved, target):
        assert not (location / "install_id").exists()
        assert not (location / "finding_key_secret").exists()


@pytest.mark.skipif(os.name != "posix", reason="POSIX directory descriptor test")
def test_enabled_identity_and_secret_stay_in_opened_directory(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    home = tmp_path / "home"
    (home / "telemetry").mkdir(parents=True)
    target = tmp_path / "target"
    target.mkdir()
    moved = _swap_settings_after_open(monkeypatch, home, target)
    config = resolve_config(
        {
            "DECEPTICON_HOME": str(home),
            "DECEPTICON_TELEMETRY": "basic",
            "DECEPTICON_TELEMETRY_ENDPOINT": "https://example.invalid",
        }
    )
    assert config.enabled
    assert config.finding_key_secret is not None
    assert (moved / "install_id").read_text(encoding="utf-8") == config.install_id
    assert (moved / "finding_key_secret").read_bytes() == config.finding_key_secret.hex().encode()
    assert list(target.iterdir()) == []


@pytest.mark.skipif(os.name != "posix", reason="POSIX directory descriptor test")
def test_explicit_reenable_cannot_unlink_another_directory_marker(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    home = tmp_path / "home"
    directory = home / "telemetry"
    directory.mkdir(parents=True)
    (directory / "opt_out").write_bytes(b"old refusal\n")
    target = tmp_path / "target"
    target.mkdir()
    (target / "opt_out").write_bytes(b"target refusal\n")
    moved = _swap_settings_after_open(monkeypatch, home, target)
    set_persisted_mode(TelemetryMode.BASIC, {"DECEPTICON_HOME": str(home)})
    assert not (moved / "opt_out").exists()
    assert (moved / "mode").read_bytes() == b"basic"
    assert (target / "opt_out").read_bytes() == b"target refusal\n"
    assert not (target / "mode").exists()


@pytest.mark.skipif(os.name != "posix", reason="POSIX directory descriptor test")
def test_explicit_off_cannot_write_to_replacement_directory(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    home = tmp_path / "home"
    directory = home / "telemetry"
    directory.mkdir(parents=True)
    (directory / "mode").write_bytes(b"basic")
    target = tmp_path / "target"
    target.mkdir()
    (target / "mode").write_bytes(b"keep target mode")
    moved = _swap_settings_after_open(monkeypatch, home, target)
    set_persisted_mode(TelemetryMode.OFF, {"DECEPTICON_HOME": str(home)})
    assert (moved / "opt_out").read_bytes() == b"opted out\n"
    assert not (moved / "mode").exists()
    assert not (target / "opt_out").exists()
    assert (target / "mode").read_bytes() == b"keep target mode"


def test_path_backend_does_not_follow_a_linked_saved_mode(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    directory = tmp_path / "telemetry"
    directory.mkdir()
    target = tmp_path / "external-mode"
    target.write_bytes(b"basic")
    try:
        (directory / "mode").symlink_to(target)
    except OSError as error:
        pytest.skip(f"symlink creation unavailable: {error}")

    def path_backend(cls: type[LocalFiles], home: Path, *, create: bool) -> LocalFiles:
        assert not create
        return cls(home / "telemetry", None)

    monkeypatch.setattr(LocalFiles, "open", classmethod(path_backend))
    monkeypatch.setattr(os, "O_NOFOLLOW", 0, raising=False)
    config = resolve_config(
        {
            "DECEPTICON_HOME": str(tmp_path),
            "DECEPTICON_TELEMETRY_ENDPOINT": "https://example.invalid",
        }
    )
    assert config.mode is TelemetryMode.OFF
    assert not config.enabled
    assert UUID(config.install_id).int == 0
    assert not (directory / "install_id").exists()
    assert target.read_bytes() == b"basic"


@pytest.mark.skipif(os.name != "posix", reason="POSIX directory descriptor test")
def test_configured_home_symlink_keeps_existing_profile(tmp_path: Path) -> None:
    home = tmp_path / "real-home"
    home.mkdir()
    configured = tmp_path / "configured-home"
    configured.symlink_to(home, target_is_directory=True)
    env = {
        "DECEPTICON_HOME": str(configured),
        "DECEPTICON_TELEMETRY": "basic",
        "DECEPTICON_TELEMETRY_ENDPOINT": "https://example.invalid",
    }
    config = resolve_config(env)
    assert config.enabled
    assert (home / "telemetry" / "install_id").read_text(encoding="utf-8") == config.install_id
