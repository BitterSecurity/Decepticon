"""Consent text shown by ``decepticon-cli telemetry``."""

from __future__ import annotations

from pathlib import Path

import pytest

from decepticon.cli import telemetry

BASIC_DISCLOSURE = (
    "Basic telemetry includes the objectives and messages you write.",
    "Masking is best-effort: recognized identifiers become placeholders, "
    "a step that still looks like an identifier is dropped, and other "
    "names or details in free text can remain.",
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


def test_enable_research_maps_to_basic(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    persisted: list[object] = []
    monkeypatch.setattr(telemetry, "set_persisted_mode", persisted.append)

    assert telemetry.main(["enable", "research"]) == 0
    assert persisted[0].value == "basic"
    assert "Telemetry enabled at 'basic'" in capsys.readouterr().err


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
