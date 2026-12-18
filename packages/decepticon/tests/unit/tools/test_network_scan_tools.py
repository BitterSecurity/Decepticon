"""The direct scan tool surface: RoE gating, profile semantics, mass caps."""

from __future__ import annotations

import asyncio
import json
from pathlib import Path

import pytest

from decepticon.tools.network.tools import SCAN_TOOLS, mass_scan, scan_targets

_SCAN_MOD = "decepticon.tools.network.tools.port_scan"


def _write_roe(workspace: Path, block: dict) -> Path:
    plan = workspace / "plan"
    plan.mkdir(parents=True, exist_ok=True)
    roe = workspace / "plan" / "roe.json"
    roe.write_text(
        json.dumps(
            {
                "engagement_name": "scan-tests",
                "machine_enforcement": block,
            }
        ),
        encoding="utf-8",
    )
    return workspace


@pytest.fixture
def scoped_workspace(tmp_path, monkeypatch):
    _write_roe(
        tmp_path,
        {
            "in_scope": ["app.example.com", "10.0.0.0/30"],
            "out_of_scope": ["forbidden.example.com"],
        },
    )
    monkeypatch.setenv("DECEPTICON_WORKSPACE_PATH", str(tmp_path))
    monkeypatch.delenv("DECEPTICON_PLAN_DIR", raising=False)
    monkeypatch.delenv("DECEPTICON_SCAN_PROFILE", raising=False)
    return tmp_path


async def _invoke(tool, **kwargs):
    result = await tool.ainvoke({"targets": kwargs.pop("targets"), **kwargs})
    return json.loads(result)


async def test_scan_targets_reports_open_and_refused(scoped_workspace, monkeypatch):
    # Bind a listener so one genuinely open port exists in the results.
    server = await asyncio.start_server(lambda r, w: None, "127.0.0.1", 0)
    port = server.sockets[0].getsockname()[1]

    async def _fake_port_scan(target, *, ports, timeout, concurrency):
        return [
            type("R", (), {"port": port, "state": "open", "banner": "test"})(),
        ]

    monkeypatch.setattr(_SCAN_MOD, _fake_port_scan)
    payload = await _invoke(
        scan_targets, targets="app.example.com, forbidden.example.com", ports="80", concurrency=10
    )
    server.close()
    await server.wait_closed()

    assert payload["scanned"] == 1
    assert payload["refused"][0]["host"] == "forbidden.example.com"
    assert payload["refused"][0]["reason_code"] == "OUT_OF_SCOPE"
    assert payload["results"][0]["open"][0]["port"] == port
    assert payload["open_ports"] == 1


async def test_scan_targets_refuses_unscoped_under_standard(scoped_workspace, monkeypatch):
    async def _fail(*args, **kwargs):  # no socket may open for a refused host
        raise AssertionError("scanner ran for a refused host")

    monkeypatch.setattr(_SCAN_MOD, _fail)
    payload = await _invoke(scan_targets, targets="unscoped.example.com")
    assert payload["scanned"] == 0
    assert payload["refused"][0]["reason_code"] == "NOT_IN_SCOPE"
    assert payload["refused"][0]["profile"] == "standard"


async def test_scan_targets_unrestricted_scans_unscoped(scoped_workspace, monkeypatch):
    seen: list[str] = []

    async def _fake_port_scan(target, *, ports, timeout, concurrency):
        seen.append(target)
        return []

    monkeypatch.setattr(_SCAN_MOD, _fake_port_scan)
    payload = await _invoke(scan_targets, targets="unscoped.example.com", profile="unrestricted")
    assert seen == ["unscoped.example.com"]
    assert payload["refused"] == []
    assert payload["scanned"] == 1


async def test_scan_targets_never_scans_cloud_metadata(scoped_workspace, monkeypatch):
    async def _fail(*args, **kwargs):
        raise AssertionError("IMDS must never be scanned")

    monkeypatch.setattr(_SCAN_MOD, _fail)
    payload = await _invoke(scan_targets, targets="169.254.169.254", profile="unrestricted")
    assert payload["refused"][0]["reason_code"] == "FORBIDDEN_DESTINATION"
    assert payload["scanned"] == 0


async def test_mass_scan_expands_and_respects_roe(scoped_workspace, monkeypatch):
    seen: list[str] = []

    async def _fake_port_scan(target, *, ports, timeout, concurrency):
        seen.append(target)
        return []

    monkeypatch.setattr(_SCAN_MOD, _fake_port_scan)
    payload = await _invoke(mass_scan, targets="10.0.0.0/30", ports="80")
    # The scoped_workspace RoE includes 10.0.0.0/30, so both hosts scan.
    assert payload["expanded_hosts"] == 2
    assert payload["scanned"] == 2
    assert payload["refused"] == []
    assert payload["pacing"] == {"concurrency": 500, "delay_ms": 0}


async def test_mass_scan_refuses_unscoped_expansions(scoped_workspace, monkeypatch):
    seen: list[str] = []

    async def _fake_port_scan(target, *, ports, timeout, concurrency):
        seen.append(target)
        return []

    monkeypatch.setattr(_SCAN_MOD, _fake_port_scan)
    payload = await _invoke(mass_scan, targets="10.0.0.0/24", ports="80")
    # Only the /30 overlap is in scope (its block covers .1-.3; .0 is the
    # /24 network address and .255 its broadcast, so neither expands); the
    # other 251 hosts refuse with NOT_IN_SCOPE.
    assert payload["expanded_hosts"] == 254
    assert payload["scanned"] == 3
    assert len(payload["refused"]) == 251
    assert all(r["reason_code"] == "NOT_IN_SCOPE" for r in payload["refused"])
    assert seen == ["10.0.0.1", "10.0.0.2", "10.0.0.3"]


async def test_mass_scan_cap_refusal_message(scoped_workspace):
    payload = await _invoke(mass_scan, targets="10.0.0.0/24", max_hosts=8)
    assert "exceeds max_hosts=8" in payload["error"]
    assert "hint" in payload
    assert payload["targets"] == []


async def test_mass_scan_force_widens_to_ceiling(scoped_workspace, monkeypatch):
    async def _fake_port_scan(target, *, ports, timeout, concurrency):
        return []

    monkeypatch.setattr(_SCAN_MOD, _fake_port_scan)
    payload = await _invoke(mass_scan, targets="10.0.0.0/30", max_hosts=1, force=True)
    assert payload["expanded_hosts"] == 2


async def test_roe_pacing_knobs_are_consumed(scoped_workspace, monkeypatch):
    _write_roe(
        scoped_workspace,
        {
            "in_scope": ["10.0.0.0/30"],
            "max_concurrent_connections": 1,
            "min_inter_request_delay_ms": 250,
        },
    )

    async def _fake_port_scan(target, *, ports, timeout, concurrency):
        return []

    monkeypatch.setattr(_SCAN_MOD, _fake_port_scan)
    payload = await _invoke(mass_scan, targets="10.0.0.0/30", concurrency=999, rate_delay_ms=5)
    # The RoE caps concurrency (never widened) and raises the delay.
    assert payload["pacing"] == {"concurrency": 1, "delay_ms": 250}


async def test_invalid_port_spec_refuses_before_any_scan(scoped_workspace):
    payload = await _invoke(scan_targets, targets="app.example.com", ports="not-a-port")
    assert "invalid port spec" in payload["error"]


async def test_no_targets_error(scoped_workspace):
    payload = await _invoke(scan_targets, targets="")
    assert payload["error"] == "no targets given"


async def test_at_file_targets_are_expanded(scoped_workspace, monkeypatch):
    seen: list[str] = []

    async def _fake_port_scan(target, *, ports, timeout, concurrency):
        seen.append(target)
        return []

    monkeypatch.setattr(_SCAN_MOD, _fake_port_scan)
    target_file = scoped_workspace / "targets.txt"
    target_file.write_text("# operator list\n10.0.0.1\n10.0.0.2\n", encoding="utf-8")
    payload = await _invoke(mass_scan, targets=f"@{target_file}", ports="80")
    assert payload["expanded_hosts"] == 2
    assert payload["scanned"] == 2
    assert seen == ["10.0.0.1", "10.0.0.2"]


def test_scan_tools_registered():
    assert SCAN_TOOLS == [scan_targets, mass_scan]
