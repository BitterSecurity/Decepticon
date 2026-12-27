"""Static checks for the local Quantum API token wiring."""

from __future__ import annotations

from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def test_compose_wires_the_local_api_token() -> None:
    compose = (ROOT / "docker-compose.yml").read_text(encoding="utf-8")
    assert "DECEPTICON_QUANTUM_API_TOKEN: ${DECEPTICON_QUANTUM_API_TOKEN:-}" in compose
    assert "LANGGRAPH_API_KEY=${DECEPTICON_QUANTUM_API_TOKEN:-}" in compose
    assert "QUANTUM_AGENT_API_KEY=${DECEPTICON_QUANTUM_API_TOKEN:-}" in compose
    quantum = (ROOT / "docker-compose.quantum.yml").read_text(encoding="utf-8")
    assert "DECEPTICON_QUANTUM_API_TOKEN: ${DECEPTICON_QUANTUM_API_TOKEN:-}" in quantum


def test_installation_templates_declare_the_token() -> None:
    for path in (".env.example", "clients/launcher/internal/config/env.example"):
        text = (ROOT / path).read_text(encoding="utf-8")
        assert "DECEPTICON_QUANTUM_API_TOKEN=" in text, path


def test_smoke_stack_generates_an_ephemeral_token() -> None:
    makefile = (ROOT / "Makefile").read_text(encoding="utf-8")
    smoke = makefile.split("ifneq (,", 1)[1].split("endif", 1)[0]
    assert "DECEPTICON_QUANTUM_API_TOKEN" in smoke
