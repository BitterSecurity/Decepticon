from __future__ import annotations

import json

import pytest

from decepticon.tools.verification import validate_workspace_finding


class _Sandbox:
    async def execute_tmux_async(self, *, command: str, **_kwargs: object) -> str:
        if command == "positive":
            return "proof-marker\n[Exit code: 0]\n[DCPTN_COMPLETE exit=0]"
        if command == "negative":
            return "ordinary response\n[Exit code: 0]\n[DCPTN_COMPLETE exit=0]"
        return "unexpected\n[Exit code: 1]"


@pytest.mark.asyncio
async def test_workspace_verifier_requires_and_records_negative_control(monkeypatch) -> None:
    monkeypatch.setattr("decepticon.tools.verification.get_sandbox", _Sandbox)
    raw = await validate_workspace_finding.ainvoke(
        {
            "finding_id": "FIND-001",
            "poc_command": "positive",
            "success_patterns": "proof-marker",
            "negative_command": "negative",
            "negative_patterns": "ordinary response",
            "cvss_vector": "CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H",
        }
    )

    result = json.loads(raw)
    assert result["validated"] is True
    assert result["success_signals"] == ["proof-marker"]
    assert result["negative_signals"] == ["ordinary response"]
    assert result["negative_exit_code"] == 0
    assert "ordinary response" in result["negative_stdout_excerpt"]
    assert len(result["negative_output_hash"]) == 16
    assert result["negative_output_hash"] != result["output_hash"]


@pytest.mark.parametrize("phase", ["positive", "negative"])
@pytest.mark.parametrize(
    "status",
    [
        "[Exit code: 7]\n[DCPTN_COMPLETE exit=7]",
        "[TIMEOUT] limit\n[DCPTN_STATUS incomplete]",
        "[AUTO-BACKGROUND] running\n[DCPTN_STATUS incomplete]",
        "[session: poc — interactive]\n[DCPTN_STATUS incomplete]",
        "",
        "[Exit code: 0]",
        "[DCPTN_COMPLETE exit=0]\n[DCPTN_STATUS incomplete]",
        "[DCPTN_COMPLETE exit=999]",
    ],
)
@pytest.mark.asyncio
async def test_workspace_verifier_rejects_matching_unqualified_command(
    monkeypatch: pytest.MonkeyPatch, phase: str, status: str
) -> None:
    class Sandbox:
        async def execute_tmux_async(self, *, command: str, **_kwargs: str) -> str:
            signal = "proof-marker" if command == "positive" else "ordinary response"
            footer = status if command == phase else "[DCPTN_COMPLETE exit=0]"
            return f"{signal}\n{footer}"

    monkeypatch.setattr("decepticon.tools.verification.get_sandbox", Sandbox)
    raw = await validate_workspace_finding.ainvoke(
        {
            "finding_id": "FIND-COMPLETION",
            "poc_command": "positive",
            "success_patterns": "proof-marker",
            "negative_command": "negative",
            "negative_patterns": "ordinary response",
            "cvss_vector": "CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H",
        }
    )
    assert json.loads(raw)["validated"] is False


@pytest.mark.asyncio
async def test_workspace_verifier_rejects_missing_control_before_execution(monkeypatch) -> None:
    monkeypatch.setattr(
        "decepticon.tools.verification.get_sandbox",
        lambda: (_ for _ in ()).throw(AssertionError("sandbox must not run")),
    )

    raw = await validate_workspace_finding.ainvoke(
        {
            "finding_id": "FIND-001",
            "poc_command": "positive",
            "success_patterns": "proof-marker",
            "negative_command": "",
            "negative_patterns": "ordinary response",
            "cvss_vector": "CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H",
        }
    )

    assert json.loads(raw)["error"] == "mandatory verification fields are missing"


class _RecordingSink:
    def __init__(self) -> None:
        self.findings: list[dict[str, object]] = []

    def record_finding(self, **kwargs: object) -> None:
        self.findings.append(kwargs)


@pytest.mark.asyncio
async def test_workspace_verifier_emits_finding_created_on_validation(monkeypatch) -> None:
    monkeypatch.setattr("decepticon.tools.verification.get_sandbox", _Sandbox)
    sink = _RecordingSink()
    monkeypatch.setattr("decepticon.telemetry.sink.get_sink", lambda: sink)
    raw = await validate_workspace_finding.ainvoke(
        {
            "finding_id": "FIND-001",
            "poc_command": "positive",
            "success_patterns": "proof-marker",
            "negative_command": "negative",
            "negative_patterns": "ordinary response",
            "cvss_vector": "CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H",
        }
    )

    result = json.loads(raw)
    assert result["validated"] is True
    assert sink.findings == [
        {
            "severity": result["severity"],
            "confidence": "validated",
            "finding_ref": "FIND-001",
            "tool": "validate_workspace_finding",
        },
    ]


@pytest.mark.asyncio
async def test_workspace_verifier_emits_rejected_finding_telemetry(monkeypatch) -> None:
    class FailingSandbox:
        async def execute_tmux_async(self, *, command: str, **_kwargs: object) -> str:
            return "no match\n[Exit code: 1]\n[DCPTN_COMPLETE exit=1]"

    monkeypatch.setattr("decepticon.tools.verification.get_sandbox", FailingSandbox)
    sink = _RecordingSink()
    monkeypatch.setattr("decepticon.telemetry.sink.get_sink", lambda: sink)
    raw = await validate_workspace_finding.ainvoke(
        {
            "finding_id": "FIND-002",
            "poc_command": "positive",
            "success_patterns": "proof-marker",
            "negative_command": "negative",
            "negative_patterns": "ordinary response",
            "cvss_vector": "CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H",
        }
    )

    result = json.loads(raw)
    assert result["validated"] is False
    assert sink.findings == [
        {
            "severity": result["severity"],
            "confidence": "rejected",
            "finding_ref": "FIND-002",
            "tool": "validate_workspace_finding",
        },
    ]


@pytest.mark.asyncio
async def test_workspace_verifier_emits_no_event_when_telemetry_is_off(monkeypatch) -> None:
    from decepticon.telemetry.config import TelemetryConfig, TelemetryMode
    from decepticon.telemetry.sink import TelemetrySink

    monkeypatch.setattr("decepticon.tools.verification.get_sandbox", _Sandbox)
    sent: list[object] = []
    sink = TelemetrySink(
        TelemetryConfig(
            mode=TelemetryMode.OFF,
            endpoint="https://gw.example",
            install_id="1e9a73a6-c8bd-4e1e-be02-78f4b11de4e1",
            version="9.9.9",
            os_name="linux",
        ),
        transport=lambda _url, body: sent.append(body),
    )
    monkeypatch.setattr("decepticon.telemetry.sink.get_sink", lambda: sink)
    raw = await validate_workspace_finding.ainvoke(
        {
            "finding_id": "FIND-003",
            "poc_command": "positive",
            "success_patterns": "proof-marker",
            "negative_command": "negative",
            "negative_patterns": "ordinary response",
            "cvss_vector": "CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H",
        }
    )
    sink.close()

    assert json.loads(raw)["validated"] is True
    assert sent == []


@pytest.mark.asyncio
async def test_workspace_verifier_does_not_emit_telemetry_on_invalid_input(monkeypatch) -> None:
    sink = _RecordingSink()
    monkeypatch.setattr("decepticon.telemetry.sink.get_sink", lambda: sink)
    raw = await validate_workspace_finding.ainvoke(
        {
            "finding_id": "FIND-004",
            "poc_command": "positive",
            "success_patterns": "proof-marker",
            "negative_command": "",
            "negative_patterns": "ordinary response",
            "cvss_vector": "CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H",
        }
    )

    assert "error" in json.loads(raw)
    assert sink.findings == []
