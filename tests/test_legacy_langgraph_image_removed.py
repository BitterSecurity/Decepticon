"""The unused Python LangGraph image is gone; live Compose stays Quantum."""

from __future__ import annotations

import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def test_python_langgraph_dockerfile_is_removed() -> None:
    assert not (ROOT / "containers" / "langgraph.Dockerfile").exists()
    assert (ROOT / "containers" / "quantum-agent.Dockerfile").is_file()


def test_ci_does_not_build_or_smoke_the_python_langgraph_image() -> None:
    workflow = (ROOT / ".github" / "workflows" / "ci.yml").read_text(encoding="utf-8")
    assert "containers/langgraph.Dockerfile" not in workflow
    assert '["langgraph"' not in workflow
    assert "image: [cli, langgraph," not in workflow
    assert "quantum-agent" in workflow
    assert "image: [cli, quantum-agent, litellm, sandbox]" in workflow
    assert "matrix.image == 'quantum-agent'" in workflow
    assert "ubuntu-24.04-arm" in workflow
    assert "matrix.image != 'quantum-agent'" in workflow


def test_make_health_inspects_the_launcher_compose_project() -> None:
    makefile = (ROOT / "Makefile").read_text(encoding="utf-8")
    health = makefile.split("\nhealth:\n", 1)[1].split("\n\n", 1)[0]
    assert '-p "$$project"' in health
    assert "--profile cli" in health
    assert "decepticon-quantum-server healthcheck" in health
    dry_run = subprocess.run(
        ["make", "-n", "health"],
        cwd=ROOT,
        check=False,
        capture_output=True,
        text=True,
    )
    assert dry_run.returncode == 0, dry_run.stderr
    recipe = dry_run.stdout
    assert "-p" in recipe
    assert "--profile cli" in recipe
    assert "decepticon-quantum-server healthcheck" in recipe
