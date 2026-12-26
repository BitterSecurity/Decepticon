"""Tests for decepticon.tools.reporting.ci_gate."""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from decepticon.tools.reporting.ci_gate import ci_evaluate, ci_summary


@pytest.fixture
def findings(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    monkeypatch.setenv("DECEPTICON_WORKSPACE_PATH", str(tmp_path))
    directory = tmp_path / "findings"
    directory.mkdir()
    return directory


def _evaluate(fail_on: str = "high") -> dict:
    return json.loads(ci_evaluate.invoke({"fail_on": fail_on}))


def test_clean_workspace_passes(findings: Path) -> None:
    (findings / "vuln-a.json").write_text('{"severity":"low"}', encoding="utf-8")
    result = _evaluate()
    assert (result["exit_code"], result["pass"], result["errors"]) == (0, True, [])
    assert result["summary"] == "PASS: 0 finding(s) at or above 'high' severity"


def test_missing_findings_directory_passes(findings: Path) -> None:
    findings.rmdir()
    assert _evaluate()["exit_code"] == 0


def test_blocking_finding_fails(findings: Path) -> None:
    (findings / "vuln-a.json").write_text('{"severity":"critical"}', encoding="utf-8")
    result = _evaluate()
    assert (result["exit_code"], result["pass"], result["errors"]) == (2, False, [])


@pytest.mark.parametrize("body", [b'{"severity":"critical"', b"[]", b"", b"\xff\xfe"])
def test_unreadable_finding_never_passes(findings: Path, body: bytes) -> None:
    (findings / "vuln-a.json").write_text('{"id":"A","severity":"high"}', encoding="utf-8")
    (findings / "vuln-b.json").write_bytes(body)
    result = _evaluate()
    assert (result["exit_code"], result["pass"]) == (1, False)
    assert result["errors"] == ["unreadable finding: vuln-b.json"]
    assert result["blocking_findings"][0]["id"] == "A"
    assert result["summary"] == (
        "ERROR: 1 finding(s) at or above 'high' severity; gate could not be evaluated (1 error(s))"
    )
    assert json.loads(ci_summary.invoke({}))["errors"] == result["errors"]


def test_findings_path_that_is_not_a_directory_never_passes(findings: Path) -> None:
    findings.rmdir()
    findings.write_text("x", encoding="utf-8")
    result = _evaluate()
    assert result["exit_code"] == 1
    assert result["errors"] == ["findings directory could not be read"]


@pytest.mark.parametrize("fail_on", ["severe", "", "unknown"])
def test_invalid_threshold_never_passes(findings: Path, fail_on: str) -> None:
    (findings / "vuln-a.json").write_text('{"severity":"critical"}', encoding="utf-8")
    result = _evaluate(fail_on)
    assert (result["exit_code"], result["pass"]) == (1, False)
    assert result["errors"] == [
        "invalid fail_on: expected one of none, low, medium, high, critical"
    ]


def test_threshold_is_case_insensitive(findings: Path) -> None:
    (findings / "vuln-a.json").write_text('{"severity":"high"}', encoding="utf-8")
    assert _evaluate("HIGH")["exit_code"] == 2
