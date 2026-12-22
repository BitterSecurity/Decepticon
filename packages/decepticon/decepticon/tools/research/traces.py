"""Searchable cross-agent trace store.

Specialists append bounded observations to per-session JSONL files under
``traces/sessions/``. Other agents can list sessions and search raw
observations without reading full transcripts, so useful discoveries that
never became formal artifacts remain reusable.
"""

from __future__ import annotations

import json
import re
import threading
import time
import uuid
from pathlib import Path
from typing import Any

from langchain_core.tools import tool

from decepticon_core.utils.engagement_workspace import current_run_workspace

_SAFE_ID = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,79}$")
_KINDS = {"observation", "tool_result", "decision", "negative_result", "hypothesis"}
_LOCK = threading.Lock()
_MAX_CONTENT = 16_000


def _json(data: Any) -> str:
    return json.dumps(data, indent=2, default=str, ensure_ascii=False)


def _workspace() -> Path:
    return current_run_workspace()


def _traces_dir() -> Path:
    return _workspace() / "traces"


def _session_path(session_id: str) -> Path:
    if not _SAFE_ID.match(session_id):
        raise ValueError("session_id must be a canonical identifier")
    return _traces_dir() / "sessions" / f"{session_id}.jsonl"


def _index_path() -> Path:
    return _traces_dir() / "index.json"


def _read_json(path: Path) -> dict[str, Any]:
    if not path.is_file():
        return {}
    try:
        loaded = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        raise ValueError(f"trace index is unreadable: {exc}") from exc
    return loaded if isinstance(loaded, dict) else {}


def _write_json(path: Path, value: dict[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(f".{path.name}.{uuid.uuid4().hex}.tmp")
    tmp.write_text(json.dumps(value, indent=2, sort_keys=True, default=str), encoding="utf-8")
    tmp.replace(path)


def _read_jsonl(path: Path) -> list[dict[str, Any]]:
    if not path.is_file():
        return []
    events: list[dict[str, Any]] = []
    try:
        for line in path.read_text(encoding="utf-8").splitlines():
            if not line.strip():
                continue
            try:
                event = json.loads(line)
            except json.JSONDecodeError:
                continue
            if isinstance(event, dict):
                events.append(event)
    except OSError:
        return []
    return events


def _sessions(index: dict[str, Any]) -> dict[str, Any]:
    sessions = index.get("sessions", {})
    return sessions if isinstance(sessions, dict) else {}


@tool
def append_agent_trace(
    session_id: str,
    content: str,
    agent: str = "",
    objective_id: str = "",
    kind: str = "observation",
    tool_name: str = "",
    target: str = "",
) -> str:
    """Append a bounded observation to the searchable cross-agent trace store."""
    try:
        path = _session_path(session_id.strip())
        text = content.strip()
        if not text:
            raise ValueError("content is required")
        if len(text) > _MAX_CONTENT:
            raise ValueError(f"content exceeds {_MAX_CONTENT} characters")
        kind = kind.strip().lower() or "observation"
        if kind not in _KINDS:
            raise ValueError(f"invalid kind: {kind!r} (valid: {', '.join(sorted(_KINDS))})")
        event = {
            "id": f"trace-{uuid.uuid4().hex[:12]}",
            "session_id": session_id.strip(),
            "agent": agent.strip()[:120],
            "objective_id": objective_id.strip()[:120],
            "kind": kind,
            "tool": tool_name.strip()[:120],
            "target": target.strip()[:200],
            "content": text,
            "recorded_at": time.time(),
        }
        now = event["recorded_at"]
        with _LOCK:
            path.parent.mkdir(parents=True, exist_ok=True)
            with path.open("a", encoding="utf-8") as fh:
                fh.write(json.dumps(event, default=str) + "\n")
            index = _read_json(_index_path())
            sessions = _sessions(index)
            previous = sessions.get(session_id.strip(), {})
            event_count = (
                int(previous.get("event_count", 0)) + 1 if isinstance(previous, dict) else 1
            )
            sessions[session_id.strip()] = {
                "session_id": session_id.strip(),
                "agent": event["agent"]
                or (previous.get("agent", "") if isinstance(previous, dict) else ""),
                "objective_id": event["objective_id"]
                or (previous.get("objective_id", "") if isinstance(previous, dict) else ""),
                "created_at": previous.get("created_at", now)
                if isinstance(previous, dict)
                else now,
                "updated_at": now,
                "event_count": event_count,
            }
            index["sessions"] = sessions
            _write_json(_index_path(), index)
        return _json({"appended": True, "event": event, "event_count": event_count})
    except (OSError, ValueError) as exc:
        return _json({"error": str(exc)})


@tool
def list_agent_traces(agent: str = "", objective_id: str = "", limit: int = 100) -> str:
    """List recent agent trace sessions, newest first."""
    try:
        sessions = _sessions(_read_json(_index_path()))
        rows = [row for row in sessions.values() if isinstance(row, dict)]
        if agent:
            rows = [row for row in rows if row.get("agent") == agent]
        if objective_id:
            rows = [row for row in rows if row.get("objective_id") == objective_id]
        rows.sort(key=lambda row: float(row.get("updated_at", 0)), reverse=True)
        rows = rows[: max(1, min(limit, 500))]
        return _json({"total": len(rows), "sessions": rows})
    except (OSError, ValueError) as exc:
        return _json({"error": str(exc)})


def _excerpt(content: str, query: str, max_chars: int = 240) -> str:
    flat = " ".join(content.split())
    index = flat.lower().find(query.lower())
    if index < 0:
        return flat[:max_chars]
    start = max(0, index - max_chars // 3)
    excerpt = flat[start : start + max_chars]
    prefix = "..." if start > 0 else ""
    suffix = "..." if start + max_chars < len(flat) else ""
    return f"{prefix}{excerpt}{suffix}"


@tool
def search_agent_traces(query: str, agent: str = "", session_id: str = "", limit: int = 20) -> str:
    """Search raw observations from other agents with bounded excerpts."""
    try:
        query = query.strip()
        if not query or len(query) > 200:
            raise ValueError("query is required and must be at most 200 characters")
        sessions = _sessions(_read_json(_index_path()))
        if session_id:
            _session_path(session_id.strip())
            candidate_ids = [session_id.strip()]
        else:
            candidate_ids = [
                sid
                for sid, row in sessions.items()
                if isinstance(row, dict) and (not agent or row.get("agent") == agent)
            ]
        matches: list[dict[str, Any]] = []
        limit = max(1, min(limit, 100))
        for sid in candidate_ids:
            try:
                events = _read_jsonl(_session_path(sid))
            except ValueError:
                continue
            for event in reversed(events):
                content = str(event.get("content", ""))
                if query.lower() not in content.lower():
                    continue
                if agent and event.get("agent") != agent and session_id == "":
                    continue
                matches.append(
                    {
                        "session_id": sid,
                        "agent": event.get("agent", ""),
                        "objective_id": event.get("objective_id", ""),
                        "kind": event.get("kind", "observation"),
                        "tool": event.get("tool", ""),
                        "target": event.get("target", ""),
                        "recorded_at": event.get("recorded_at"),
                        "excerpt": _excerpt(content, query),
                    }
                )
                if len(matches) >= limit:
                    break
            if len(matches) >= limit:
                break
        return _json({"query": query, "matches": len(matches), "results": matches})
    except (OSError, ValueError) as exc:
        return _json({"error": str(exc)})


@tool
def get_agent_trace(session_id: str, offset: int = 0, limit: int = 200) -> str:
    """Read one agent trace session with bounded pagination."""
    try:
        events = _read_jsonl(_session_path(session_id.strip()))
        offset = max(0, offset)
        limit = max(1, min(limit, 500))
        page = events[offset : offset + limit]
        return _json(
            {
                "session_id": session_id.strip(),
                "total": len(events),
                "offset": offset,
                "limit": limit,
                "events": page,
            }
        )
    except (OSError, ValueError) as exc:
        return _json({"error": str(exc)})


@tool
def agent_coordination_brief() -> str:
    """Return a compact cross-agent coordination view from recent sessions."""
    try:
        sessions = _sessions(_read_json(_index_path()))
        rows = [row for row in sessions.values() if isinstance(row, dict)]
        rows.sort(key=lambda row: float(row.get("updated_at", 0)), reverse=True)
        agent_counts: dict[str, int] = {}
        for row in rows:
            name = str(row.get("agent") or "unknown")
            agent_counts[name] = agent_counts.get(name, 0) + 1
        recent = rows[:10]
        for row in recent:
            try:
                events = _read_jsonl(_session_path(str(row.get("session_id", ""))))
            except ValueError:
                events = []
            if events:
                latest = events[-1]
                row["latest"] = {
                    "kind": latest.get("kind", "observation"),
                    "tool": latest.get("tool", ""),
                    "target": latest.get("target", ""),
                    "excerpt": _excerpt(str(latest.get("content", "")), "", 160),
                    "recorded_at": latest.get("recorded_at"),
                }
        return _json(
            {
                "session_count": len(rows),
                "agent_counts": agent_counts,
                "recent": recent,
            }
        )
    except (OSError, ValueError) as exc:
        return _json({"error": str(exc)})


TRACE_TOOLS = [
    append_agent_trace,
    list_agent_traces,
    search_agent_traces,
    get_agent_trace,
    agent_coordination_brief,
]
