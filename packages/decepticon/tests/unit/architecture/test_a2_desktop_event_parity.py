from __future__ import annotations

from pathlib import Path


def _repo_root() -> Path:
    here = Path(__file__).resolve()
    for parent in here.parents:
        if (parent / "GOAL.md").is_file() and (parent / "docs").is_dir():
            return parent
    raise RuntimeError("repository root not found")


ROOT = _repo_root()
STAGE_DOC = ROOT / "docs" / "architecture" / "desktop-event-parity.md"


def test_desktop_event_parity_record_is_linked_and_lists_content() -> None:
    text = STAGE_DOC.read_text(encoding="utf-8")
    for needle in (
        "ai_message",
        "tool_result",
        "bash_result",
        "ask_user_question",
        "subagent_message",
        "decepticon.time_window",
        "budget",
        "status",
        "quantum-run",
        "work_execution_record",
        "same Rust `work_server`",
        "No default Compose switch",
        "call_id_sha256",
    ):
        assert needle in text
    for relative in (
        "GOAL.md",
        "docs/architecture/rust-quantum-migration-design.md",
        "docs/architecture/runtime-contract.md",
        "docs/architecture/dc-v1-contract.md",
        "docs/architecture/dc-v1-server.md",
        "docs/architecture/system-map.md",
        "docs/architecture/rust-migration-roadmap.md",
        "docs/design/engagement-session-contract.md",
    ):
        linked = (ROOT / relative).read_text(encoding="utf-8")
        assert "desktop-event-parity.md" in linked, relative


def test_work_readback_and_desktop_expose_execution_content() -> None:
    service = (ROOT / "runtime/quantum-agent/src/work_service.rs").read_text(encoding="utf-8")
    desktop = (ROOT / "clients/desktop/src-tauri/src/work.rs").read_text(encoding="utf-8")
    work_api = (ROOT / "clients/desktop/src/work-api.ts").read_text(encoding="utf-8")
    app = (ROOT / "clients/desktop/src/app.tsx").read_text(encoding="utf-8")
    chat_status = (ROOT / "clients/desktop/src/chat-status.tsx").read_text(
        encoding="utf-8"
    )
    compose = (ROOT / "docker-compose.yml").read_text(encoding="utf-8")
    assert "content: execution_content(&event)" in service
    assert "decepticon.time_window" in service
    assert "ask_user_question" in service
    assert "work_execution_record" in desktop
    assert "/execution-intents/current" in desktop
    assert "/quantum-run" in desktop
    assert 'from "./chat-status"' in app
    assert "<ExecutionLog" in app
    assert 'type === "ask_user_question"' in chat_status
    assert "<ReviewQuestions questions={content.questions}" in chat_status
    assert "question.header" in chat_status
    assert "question.options" in chat_status
    assert "multi_select" in chat_status
    assert "allow_other" in chat_status
    assert "executionRecord" in work_api
    assert "TcpListener" not in desktop
    assert "langgraph" in compose
    changelog = (ROOT / "CHAGELOG.md").read_text(encoding="utf-8")
    assert "desktop Work execution-record" not in changelog
