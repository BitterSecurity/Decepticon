"""Cross-agent trace append, listing, bounded search, and pagination."""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from decepticon.tools.research.traces import (
    agent_coordination_brief,
    append_agent_trace,
    get_agent_trace,
    list_agent_traces,
    search_agent_traces,
)

from ._run_workspace import bind_run_workspace


def _json(raw: str) -> dict:
    return json.loads(raw)


def test_append_list_and_get_session(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    bind_run_workspace(monkeypatch, tmp_path)
    appended = _json(
        append_agent_trace.invoke(
            {
                "session_id": "recon-1",
                "agent": "recon",
                "objective_id": "obj-1",
                "kind": "observation",
                "tool_name": "http_recon",
                "target": "https://api.example.com",
                "content": "Server header disclosed nginx/1.25 on /api/v2",
            }
        )
    )
    assert appended["appended"] is True
    assert appended["event_count"] == 1
    listed = _json(list_agent_traces.invoke({"agent": "recon"}))
    assert listed["total"] == 1
    assert listed["sessions"][0]["event_count"] == 1
    page = _json(get_agent_trace.invoke({"session_id": "recon-1", "offset": 0, "limit": 10}))
    assert page["total"] == 1
    assert page["events"][0]["tool"] == "http_recon"


def test_search_returns_bounded_excerpt_across_agents(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    bind_run_workspace(monkeypatch, tmp_path)
    append_agent_trace.invoke(
        {
            "session_id": "recon-1",
            "agent": "recon",
            "content": "Found hidden parameter debug=true on /api/orders/" + "x" * 400,
        }
    )
    append_agent_trace.invoke(
        {
            "session_id": "exploit-1",
            "agent": "exploit",
            "kind": "negative_result",
            "content": "debug=true was ignored by the WAF",
        }
    )
    result = _json(search_agent_traces.invoke({"query": "debug=true"}))
    assert result["matches"] == 2
    assert all(len(item["excerpt"]) < 260 for item in result["results"])
    filtered = _json(search_agent_traces.invoke({"query": "debug=true", "agent": "exploit"}))
    assert filtered["matches"] == 1
    assert filtered["results"][0]["session_id"] == "exploit-1"


def test_invalid_kind_and_session_are_rejected(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    bind_run_workspace(monkeypatch, tmp_path)
    bad_kind = _json(
        append_agent_trace.invoke({"session_id": "s-1", "content": "note", "kind": "secret"})
    )
    assert "invalid kind" in bad_kind["error"]
    bad_session = _json(append_agent_trace.invoke({"session_id": "../escape", "content": "note"}))
    assert "canonical identifier" in bad_session["error"]


def test_coordination_brief_includes_latest_observation(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    bind_run_workspace(monkeypatch, tmp_path)
    append_agent_trace.invoke({"session_id": "recon-1", "agent": "recon", "content": "first note"})
    append_agent_trace.invoke(
        {
            "session_id": "recon-1",
            "agent": "recon",
            "target": "10.0.0.5",
            "content": "second note on port 22",
        }
    )
    brief = _json(agent_coordination_brief.invoke({}))
    assert brief["session_count"] == 1
    assert brief["agent_counts"] == {"recon": 1}
    assert brief["recent"][0]["latest"]["target"] == "10.0.0.5"
    assert "second note" in brief["recent"][0]["latest"]["excerpt"]
