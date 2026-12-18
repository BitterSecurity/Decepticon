"""Tests for decepticon.cli.scan's operator-speed flags (parsing only)."""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from decepticon.cli.scan import (
    EXIT_CONFIG,
    EXIT_OK,
    _build_parser,
    _instruction_text,
    _load_targets_file,
    _scan_directive,
)


def _parse(argv: list[str]):
    return _build_parser().parse_args(argv)


# ---------------------------------------------------------------- parsing ---


def test_parser_accepts_mass_flags():
    args = _parse(
        [
            "--target",
            "10.0.0.0/24",
            "--mass",
            "--max-hosts",
            "512",
            "--ports",
            "1-1024",
        ]
    )
    assert args.mass is True
    assert args.max_hosts == 512
    assert args.ports == "1-1024"


def test_parser_profile_choices():
    for profile in ("standard", "strict", "unrestricted"):
        assert _parse(["--target", "a.com", "--profile", profile]).profile == profile
    with pytest.raises(SystemExit):
        _parse(["--target", "a.com", "--profile", "yolo"])


def test_parser_allow_flags_default_false():
    args = _parse(["--target", "a.com"])
    assert args.allow_sensitive_tlds is False
    assert args.allow_cloud_metadata is False
    args = _parse(["--target", "a.com", "--allow-sensitive-tlds", "--allow-cloud-metadata"])
    assert args.allow_sensitive_tlds is True
    assert args.allow_cloud_metadata is True


def test_targets_file_missing_is_config_error(runtime_root, capsys, monkeypatch, tmp_path):
    argv = ["--target", "a.com", "--targets-file", str(tmp_path / "nope.txt")]
    import decepticon.cli.scan as scan_mod

    rc = scan_mod.main(argv)
    assert rc == EXIT_CONFIG
    assert "targets-file" in capsys.readouterr().err


# ------------------------------------------------------------ targets file ---


def test_load_targets_file_reads_lines_and_skips_comments(tmp_path: Path):
    target_file = tmp_path / "targets.txt"
    target_file.write_text(
        "# scope notes\napp.example.com\n\n10.0.0.0/30\n  spaced.host  \n",
        encoding="utf-8",
    )
    assert _load_targets_file(target_file) == ["app.example.com", "10.0.0.0/30", "spaced.host"]


def test_load_targets_file_missing_raises_runtimeerror(tmp_path: Path):
    from decepticon.cli.scan import _load_targets_file

    with pytest.raises(RuntimeError):
        _load_targets_file(tmp_path / "nope.txt")


# --------------------------------------------------------------- directive ---


def test_scan_directive_empty_without_tuning():
    args = _parse(["--target", "a.com"])
    assert _scan_directive(args) == ""


def test_scan_directive_standard_profile_is_silent():
    args = _parse(["--target", "a.com", "--profile", "standard"])
    assert _scan_directive(args) == ""


def test_scan_directive_unrestricted_names_the_profile():
    args = _parse(["--target", "a.com", "--profile", "unrestricted"])
    text = _scan_directive(args)
    assert 'profile="unrestricted"' in text
    assert "do not escalate" in text


def test_scan_directive_mass_and_cap():
    args = _parse(["--target", "a.com", "--mass", "--max-hosts", "64"])
    text = _scan_directive(args)
    assert "mass_scan" in text
    assert "max_hosts=64" in text


def test_scan_directive_max_hosts_alone():
    args = _parse(["--target", "a.com", "--max-hosts", "64"])
    assert "max_hosts=64" in _scan_directive(args)


def test_scan_directive_ports():
    args = _parse(["--target", "a.com", "--ports", "80,443"])
    assert "'80,443'" in _scan_directive(args)


def test_instruction_text_appends_directive(tmp_path: Path):
    file_path = tmp_path / "note.md"
    file_path.write_text("Focus on auth.\n", encoding="utf-8")
    args = _parse(
        [
            "--target",
            "a.com",
            "--instruction-file",
            str(file_path),
            "--profile",
            "unrestricted",
        ]
    )
    text = _instruction_text(args)
    # The directive itself is separate; main() composes them.
    assert "Focus on auth." in text
    args_instruction_only = _parse(["--target", "a.com", "--instruction-file", str(file_path)])
    assert "unrestricted" not in _instruction_text(args_instruction_only)


# ---------------------------------------------------------------- main() ---


@pytest.fixture
def runtime_root(tmp_path: Path, monkeypatch) -> Path:
    """``tmp_path`` stands in for the runtime's ``/workspace`` mount."""
    from decepticon_core.utils import engagement_workspace

    monkeypatch.delenv(engagement_workspace.BOUND_ENGAGEMENT_ENV, raising=False)
    monkeypatch.setattr(engagement_workspace, "RUNTIME_ROOT", str(tmp_path))
    return tmp_path


@pytest.fixture
def no_discovery(monkeypatch):
    """Skip CT-log subdomain discovery (network) in CLI creation tests."""
    import decepticon.roe_materialization as rm

    monkeypatch.setattr(rm, "expand_targets", lambda targets, **kwargs: list(targets))


def _stub_dispatch(monkeypatch) -> dict:
    import decepticon.cli.scan as scan_mod

    dispatched: dict = {}

    def _record_dispatch(**kwargs):
        dispatched.update(kwargs)
        return {"thread_id": "t", "last_event": "end", "event_count": 1}

    monkeypatch.setattr(scan_mod, "_dispatch_scan_via_sdk", _record_dispatch)
    return dispatched


def test_main_passes_scope_extras(runtime_root, monkeypatch, capsys, no_discovery):
    dispatched = _stub_dispatch(monkeypatch)
    import decepticon.cli.scan as scan_mod

    rc = scan_mod.main(
        [
            "--target",
            "10.0.0.0/24",
            "--mass",
            "--max-hosts",
            "128",
            "--ports",
            "80,443",
            "--profile",
            "unrestricted",
            "--engagement-name",
            "flagtest",
        ]
    )
    capsys.readouterr()
    assert rc == EXIT_OK
    assert dispatched["scope_extras"] == {
        "profile": "unrestricted",
        "ports": "80,443",
        "mass": True,
        "max_hosts": 128,
    }
    assert dispatched["targets"] == ["10.0.0.0/24"]
    instruction = dispatched["instruction"]
    assert 'profile="unrestricted"' in instruction
    assert "mass_scan" in instruction
    assert "max_hosts=128" in instruction

    # The RoE provisioning side-effects of the flags are real: the enforced
    # scope is written at the same workspace path the run is dispatched with.
    assert (
        dispatched["workspace_path"] == f"{runtime_root}\\flagtest"
        or dispatched["workspace_path"] == f"{runtime_root}/flagtest"
    )
    roe = json.loads((runtime_root / "flagtest" / "plan" / "roe.json").read_text(encoding="utf-8"))
    assert roe["machine_enforcement"]["in_scope"] == ["10.0.0.0/24"]


def test_main_provisions_allow_flags_into_roe(runtime_root, monkeypatch, capsys, no_discovery):
    dispatched = _stub_dispatch(monkeypatch)
    import decepticon.cli.scan as scan_mod

    rc = scan_mod.main(
        [
            "--target",
            "host.gov",
            "--allow-sensitive-tlds",
            "--allow-cloud-metadata",
            "--engagement-name",
            "allowtest",
        ]
    )
    capsys.readouterr()
    assert rc == EXIT_OK
    roe = json.loads((runtime_root / "allowtest" / "plan" / "roe.json").read_text(encoding="utf-8"))
    assert roe["machine_enforcement"]["allow_sensitive_tlds"] is True
    assert roe["machine_enforcement"]["allow_cloud_metadata"] is True
    # No scan-tuning extras: the allow flags belong to the RoE, not the payload.
    assert dispatched["scope_extras"] == {}
