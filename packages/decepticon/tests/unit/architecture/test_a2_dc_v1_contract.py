"""A2 `/dc/v1` contract stays aligned with current identities and events.

The contract is documentation. These checks fail when the spec omits a
required resource, current identity field, engagement-session operation,
or TUI event type that later `/dc/v1` Events must carry.
"""

from __future__ import annotations

import re
from pathlib import Path


def _repo_root() -> Path:
    here = Path(__file__).resolve()
    for parent in here.parents:
        if (parent / "GOAL.md").is_file() and (parent / "docs").is_dir():
            return parent
    raise RuntimeError("repository root not found")


ROOT = _repo_root()
CONTRACT = ROOT / "docs" / "architecture" / "dc-v1-contract.md"


def _contract_text() -> str:
    return CONTRACT.read_text(encoding="utf-8")


def test_dc_v1_contract_exists_and_is_linked() -> None:
    text = _contract_text()
    assert "`/dc/v1` runtime contract" in text
    for relative in (
        "GOAL.md",
        "docs/architecture/rust-quantum-migration-design.md",
        "docs/architecture/runtime-contract.md",
        "docs/architecture/system-map.md",
        "docs/architecture/rust-migration-roadmap.md",
        "docs/architecture/dc-v1-server.md",
        "docs/design/engagement-session-contract.md",
    ):
        linked = (ROOT / relative).read_text(encoding="utf-8")
        assert "dc-v1-contract.md" in linked, relative


def test_dc_v1_contract_lists_resources_and_current_identities() -> None:
    text = _contract_text()
    for needle in (
        "Engagement",
        "Session",
        "Attempt",
        "Event",
        "engagement_name",
        "workspace_path",
        "thread_id",
        "run_id",
        "after_index",
        "Last-Event-ID",
        "after_sequence",
        "plan/roe.json",
    ):
        assert needle in text


def test_dc_v1_contract_lists_session_operations_and_tui_events() -> None:
    text = _contract_text()
    session_contract = (ROOT / "docs" / "design" / "engagement-session-contract.md").read_text(
        encoding="utf-8"
    )
    operations = re.findall(
        r"^\| (List|Prepare/start|Attach|Observe|Message|Cancel) \|",
        session_contract,
        flags=re.M,
    )
    assert operations == [
        "List",
        "Prepare/start",
        "Attach",
        "Observe",
        "Message",
        "Cancel",
    ]
    for operation in (
        "List engagements",
        "Prepare",
        "Start",
        "Attach",
        "Observe",
        "Message",
        "Cancel",
    ):
        assert operation in text

    types_src = (ROOT / "clients/tui/src/types.ts").read_text(encoding="utf-8")
    block = re.search(
        r"export type AgentEventType =([\s\S]*?);",
        types_src,
    )
    assert block is not None
    event_types = re.findall(r'"([a-z_]+)"', block.group(1))
    missing_events = sorted(name for name in event_types if f"`{name}`" not in text)
    assert missing_events == []

    work_api = (ROOT / "clients/desktop/src/work-api.ts").read_text(encoding="utf-8")
    assert "user_content" in work_api
    assert "assistant_content" in work_api
    assert "user_content" in text
    assert "assistant_content" in text


def test_dc_v1_contract_does_not_claim_a_server_or_later_stages() -> None:
    text = _contract_text()
    for needle in (
        "add a `/dc/v1` server",
        "No `/dc/v1` HTTP server",
        "No A3 graph",
        "messages, tool calls, questions, budget, and status",
        "No default Compose switch",
    ):
        assert needle in text
    changelog = (ROOT / "CHAGELOG.md").read_text(encoding="utf-8")
    assert "`/dc/v1` runtime contract" not in changelog
    server_doc = (ROOT / "docs/architecture/dc-v1-server.md").read_text(encoding="utf-8")
    assert "GET /dc/v1/engagements" in server_doc
    assert "POST /dc/v1/engagements" in server_doc
    assert "Last-Event-ID" in server_doc
    assert "No default Compose switch" in server_doc
    runtime = (ROOT / "runtime/quantum-agent/src/dc_v1.rs").read_text(encoding="utf-8")
    assert "/dc/v1/engagements" in runtime
    assert "/dc/v1/sessions/{session}/attempts" in runtime
    server_bin = (ROOT / "runtime/quantum-agent/src/bin/server.rs").read_text(encoding="utf-8")
    graph_routes = (ROOT / "runtime/quantum-agent/src/bin/server/graphs.rs").read_text(
        encoding="utf-8"
    )
    assert "graphs::configure" in server_bin
    assert "dc_v1::routes" in graph_routes
