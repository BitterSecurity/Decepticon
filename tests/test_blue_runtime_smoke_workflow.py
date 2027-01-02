"""Blue runtime smoke starts the default Quantum Compose runtime."""

from __future__ import annotations

from pathlib import Path

WORKFLOW = Path(__file__).resolve().parents[1] / ".github" / "workflows" / "blue-runtime-smoke.yml"


def test_blue_runtime_smoke_starts_quantum_compose_with_the_model_secret() -> None:
    text = WORKFLOW.read_text(encoding="utf-8")
    assert "containers/quantum-agent.Dockerfile" in text
    assert "containers/langgraph.Dockerfile" not in text
    assert "decepticon-langgraph:blue-ci" not in text
    assert "command[:2] == ['sh', '-c']" not in text
    assert "docker compose up -d --build --wait" in text
    assert "test -r /run/secrets/decepticon_litellm_key" in text
    assert "decepticon-quantum-server --host 0.0.0.0 --port 2024" in text
    assert "assert 'langgraph dev' not in command_text" in text
    assert "docker run" not in text
    assert "python -m decepticon.graph_registry" not in text
    assert "DECEPTICON_ENABLE_BLUE" in text
    assert "OLLAMA_MODEL=qwen2.5:0.5b" in text
    assert "/assistants/search" in text
    assert "/_decepticon/roles/autobot/purpose" in text
    assert "workflow_dispatch:" in text
    assert "branches: ['refactor/repository-layout']" in text
    assert "paths-ignore: ['docs/**']" in text
    assert "cancel-in-progress: true" in text
    assert "docker compose build cli" in text
    assert "verify_tui_image.py --compose-service cli" in text
