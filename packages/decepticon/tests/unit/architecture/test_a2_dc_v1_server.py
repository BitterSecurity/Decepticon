"""A2 `/dc/v1` routes stay mounted on the Quantum server.

These checks fail when the server record omits a mounted route or when the
Quantum binary does not merge those routes. Default Compose now starts that
Quantum server.
"""

from __future__ import annotations

from pathlib import Path


def _repo_root() -> Path:
    here = Path(__file__).resolve()
    for parent in here.parents:
        if (parent / "docs/architecture/GOAL.md").is_file():
            return parent
    raise RuntimeError("repository root not found")


ROOT = _repo_root()
SERVER_DOC = ROOT / "docs" / "architecture" / "dc-v1-server.md"


def test_dc_v1_server_record_is_linked_and_lists_routes() -> None:
    text = SERVER_DOC.read_text(encoding="utf-8")
    for needle in (
        "GET /dc/v1",
        "GET /dc/v1/engagements",
        "GET /dc/v1/sessions/{session}",
        "POST /dc/v1/engagements",
        "POST /dc/v1/sessions/{session}/attempts",
        "POST /dc/v1/sessions/{session}/messages",
        "POST /dc/v1/sessions/{session}/cancel",
        "Last-Event-ID",
        "after_index",
        "default_path: false",
        "No default Compose switch",
        "No A3 graph",
    ):
        assert needle in text
    for relative in (
        "docs/architecture/GOAL.md",
        "docs/architecture/rust-quantum-migration-design.md",
        "docs/architecture/runtime-contract.md",
        "docs/architecture/dc-v1-contract.md",
        "docs/architecture/system-map.md",
        "docs/architecture/rust-migration-roadmap.md",
        "docs/design/engagement-session-contract.md",
    ):
        linked = (ROOT / relative).read_text(encoding="utf-8")
        assert "dc-v1-server.md" in linked, relative


def test_quantum_preview_mounts_dc_v1_and_default_compose_starts_quantum() -> None:
    runtime = (ROOT / "runtime/quantum-agent/src/dc_v1.rs").read_text(encoding="utf-8")
    server = (ROOT / "runtime/quantum-agent/src/bin/server.rs").read_text(encoding="utf-8")
    graph_routes = (ROOT / "runtime/quantum-agent/src/bin/server/graphs.rs").read_text(
        encoding="utf-8"
    )
    compose = (ROOT / "docker-compose.yml").read_text(encoding="utf-8")
    quantum_compose = (ROOT / "docker-compose.quantum.yml").read_text(encoding="utf-8")
    assert 'route("/dc/v1"' in runtime
    assert "/dc/v1/sessions/{session}/attempts" in runtime
    assert "Last-Event-ID" in runtime
    assert "graphs::configure" in server
    assert "dc_v1::routes" in graph_routes
    assert "langgraph" in compose
    assert "decepticon-quantum-server" in compose
    assert "langgraph dev" not in compose
    assert "containers/quantum-agent.Dockerfile" in compose
    assert "decepticon-quantum-server" in quantum_compose
    changelog = (ROOT / "CHANGELOG.md").read_text(encoding="utf-8")
    assert "`/dc/v1` first server stage" not in changelog
