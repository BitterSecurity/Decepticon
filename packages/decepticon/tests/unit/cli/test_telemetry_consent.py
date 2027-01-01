"""Consent text shown by ``decepticon-cli telemetry``."""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from decepticon.cli import telemetry

BASIC_DISCLOSURE = (
    "With the default endpoint, telemetry goes through BitterSecurity's Cloudflare Worker "
    "to its PostHog project.",
    "Basic telemetry includes the objectives and messages you write.",
    "Masking is best-effort: recognized identifiers become placeholders, "
    "a step that still looks like an identifier is dropped, and other "
    "names or details in free text can remain.",
    "The code sets no retention period for events or training exports.",
    "Turning sharing off does not delete data already sent.",
)

TELEMETRY_MD = Path(__file__).resolve().parents[5] / "TELEMETRY.md"


def _normalize(text: str) -> str:
    return " ".join(text.split())


def test_enable_basic_discloses_user_text_and_masking_limits(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    monkeypatch.setattr(telemetry, "set_persisted_mode", lambda _mode: None)

    assert telemetry.main(["enable", "basic"]) == 0

    shown = _normalize(capsys.readouterr().err)
    for sentence in BASIC_DISCLOSURE:
        assert sentence in shown
    assert "NEVER sent" not in shown


@pytest.mark.parametrize(
    "args", [["on"], ["enable", "basic"], ["enable", "research"]], ids=["on", "basic", "research"]
)
def test_enable_reports_saved_preference_when_environment_keeps_telemetry_off(
    args: list[str],
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    monkeypatch.setenv("DECEPTICON_HOME", str(tmp_path))
    monkeypatch.setenv("DECEPTICON_TELEMETRY", "off")
    monkeypatch.setenv("DECEPTICON_TELEMETRY_ENDPOINT", "https://telemetry.invalid")
    monkeypatch.delenv("DO_NOT_TRACK", raising=False)
    monkeypatch.delenv("BENCHMARK_MODE", raising=False)

    assert telemetry.main(args) == 0
    notice = capsys.readouterr().err
    assert (tmp_path / "telemetry" / "mode").read_text().strip() == "basic"
    assert telemetry.main(["status"]) == 0
    assert "enabled: False" in _normalize(capsys.readouterr().out)
    assert "Saved 'basic' as your telemetry preference." in notice
    assert "telemetry status" in notice
    assert "Telemetry enabled" not in notice
    assert "disables everything" not in notice
    assert "stops Decepticon usage telemetry" in notice
    assert "model provider and optional LangSmith tracing have separate settings" in notice


def test_telemetry_md_carries_the_same_disclosure() -> None:
    doc = _normalize(TELEMETRY_MD.read_text(encoding="utf-8"))
    for sentence in BASIC_DISCLOSURE:
        assert sentence in doc


def test_status_does_not_claim_prompts_are_never_sent(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    monkeypatch.setenv("DECEPTICON_HOME", str(tmp_path))
    monkeypatch.setenv("DECEPTICON_TELEMETRY", "off")

    assert telemetry.main(["status"]) == 0

    assert "NEVER transmitted" not in capsys.readouterr().out


@pytest.mark.parametrize("mode", ["off", "basic"])
def test_status_warns_before_sharing_installation_details(
    mode: str,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    install_id = "11111111-2222-4333-8444-555555555555"
    endpoint = "https://telemetry.invalid"
    directory = tmp_path / "telemetry"
    directory.mkdir()
    (directory / "install_id").write_text(install_id, encoding="utf-8")
    monkeypatch.setenv("DECEPTICON_HOME", str(tmp_path))
    monkeypatch.setenv("DECEPTICON_TELEMETRY", mode)
    monkeypatch.setenv("DECEPTICON_TELEMETRY_ENDPOINT", endpoint)
    monkeypatch.delenv("DO_NOT_TRACK", raising=False)
    monkeypatch.delenv("BENCHMARK_MODE", raising=False)

    assert telemetry.main(["status"]) == 0

    status = capsys.readouterr()
    fields = [line.split() for line in status.out.splitlines()]
    assert ["endpoint:", endpoint] in fields
    assert (install_id in status.out) == (mode == "basic")
    assert status.err == (
        "Keep this output private. It can include your telemetry endpoint and installation ID.\n"
    )


@pytest.mark.parametrize(
    ("mode", "notice"),
    [("off", "Telemetry is disabled"), ("basic", "Keep your install_id private")],
)
def test_preview_discloses_that_the_sample_omits_user_text(
    mode: str,
    notice: str,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    monkeypatch.setenv("DECEPTICON_HOME", str(tmp_path))
    monkeypatch.setenv("DECEPTICON_TELEMETRY", mode)
    monkeypatch.setenv("DECEPTICON_TELEMETRY_ENDPOINT", "https://telemetry.invalid")
    monkeypatch.delenv("DO_NOT_TRACK", raising=False)
    monkeypatch.delenv("BENCHMARK_MODE", raising=False)

    assert telemetry.main(["preview"]) == 0

    preview = capsys.readouterr()
    events = json.loads(preview.out)["events"]
    assert events and all(event["type"] != "trajectory.step" for event in events)
    assert "structural sample" in preview.err
    assert "objectives and messages" in preview.err
    assert notice in preview.err


@pytest.mark.parametrize("args", [["off"], ["enable", "off"]])
def test_opt_out_explains_what_remains_private(
    args: list[str],
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    monkeypatch.setenv("DECEPTICON_HOME", str(tmp_path))
    install_id = "11111111-2222-4333-8444-555555555555"
    directory = tmp_path / "telemetry"
    directory.mkdir()
    (directory / "install_id").write_text(install_id, encoding="utf-8")

    assert telemetry.main(args) == 0

    receipt = capsys.readouterr()
    assert receipt.out == ""
    assert install_id not in receipt.err
    assert "this local profile" in receipt.err
    assert "fresh profile" in receipt.err
    assert "Turning sharing off does not delete data already sent." in receipt.err
    assert "existing install_id" in receipt.err
    assert "private" in receipt.err
    assert "TELEMETRY.md" in receipt.err
    assert "model provider and optional LangSmith tracing have separate settings" in receipt.err


def test_opt_out_stays_with_the_original_profile(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    original = tmp_path / "original"
    monkeypatch.setenv("DECEPTICON_HOME", str(original))
    monkeypatch.setenv("DECEPTICON_TELEMETRY", "off")
    assert telemetry.main(["off"]) == 0
    assert "Telemetry disabled" in capsys.readouterr().err

    for profile, opted_out in [(original, True), (tmp_path / "fresh", False), (original, True)]:
        monkeypatch.setenv("DECEPTICON_HOME", str(profile))
        assert telemetry.main(["status"]) == 0
        status = _normalize(capsys.readouterr().out)
        assert f"opted_out: {opted_out}" in status
        assert "enabled: False" in status

    doc = _normalize(TELEMETRY_MD.read_text(encoding="utf-8"))
    assert "A fresh profile does not inherit your opt-out." in doc
