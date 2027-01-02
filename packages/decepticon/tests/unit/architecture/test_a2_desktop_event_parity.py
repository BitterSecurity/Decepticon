from __future__ import annotations

from pathlib import Path


def _repo_root() -> Path:
    here = Path(__file__).resolve()
    for parent in here.parents:
        if (parent / "docs/architecture/GOAL.md").is_file():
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
        "docs/architecture/GOAL.md",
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


def test_work_readback_exposes_execution_content() -> None:
    service = (ROOT / "runtime/quantum-agent/src/work_service.rs").read_text(encoding="utf-8")
    compose = (ROOT / "docker-compose.yml").read_text(encoding="utf-8")
    assert "content: execution_content(&event)" in service
    assert "decepticon.time_window" in service
    assert "ask_user_question" in service
    assert "langgraph" in compose
    changelog = (ROOT / "CHANGELOG.md").read_text(encoding="utf-8")
    assert "desktop Work execution-record" not in changelog
