from __future__ import annotations

import importlib.util
from pathlib import Path


def _repo_root() -> Path:
    here = Path(__file__).resolve()
    for parent in here.parents:
        if (parent / "GOAL.md").is_file() and (parent / "docs").is_dir():
            return parent
    raise RuntimeError("repository root not found")


ROOT = _repo_root()
SCRIPT = ROOT / "scripts" / "goal_self_check.py"
SPEC = importlib.util.spec_from_file_location("goal_self_check", SCRIPT)
assert SPEC is not None and SPEC.loader is not None
goal_self_check = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(goal_self_check)


def test_langgraph_image_and_command_are_python() -> None:
    kind = goal_self_check.execution_kind(
        "ghcr.io/bittersecurity/decepticon-langgraph:latest",
        ["sh", "-c", "exec langgraph dev --port 2024"],
    )
    assert kind == "python-langgraph"


def test_quantum_process_can_keep_the_langgraph_service_name() -> None:
    kind = goal_self_check.execution_kind(
        "decepticon-quantum-agent:local",
        ["sh", "-ec", "exec decepticon-quantum-server --host 0.0.0.0 --port 2024"],
    )
    assert kind == "quantum"


def test_docs_claim_does_not_change_execution_kind() -> None:
    kind = goal_self_check.execution_kind(
        "ghcr.io/bittersecurity/decepticon-langgraph:latest",
        "Quantum is the default runtime",
    )
    assert kind == "python-langgraph"


def test_init_sidecar_is_not_a_second_postgres_server() -> None:
    servers = goal_self_check.postgres_servers(
        {
            "postgres": {
                "image": "postgres:17-alpine",
                "command": ["postgres", "-c", "shared_buffers=32MB"],
            },
            "quantum-db-init": {
                "image": "postgres:17-alpine",
                "command": ["bash", "-c", "sleep 1"],
            },
            "quantum-postgres": {
                "image": "postgres:17-alpine",
                "command": ["postgres"],
            },
        }
    )
    assert servers == ["postgres", "quantum-postgres"]


def test_release_without_desktop_assets_is_empty() -> None:
    found = goal_self_check.desktop_assets(
        ["decepticon-linux-amd64", "checksums.txt", "image-digests.txt"]
    )
    assert found == {"windows": [], "macos": []}


def test_error_and_fail_are_not_a_pass() -> None:
    assert (
        goal_self_check.overall_verdict(
            [
                {"verdict": "pass", "required": True},
                {"verdict": "error", "required": True},
            ]
        )
        == "fail"
    )
    assert (
        goal_self_check.overall_verdict(
            [
                {"verdict": "pass", "required": True},
                {"verdict": "fail", "required": False},
            ]
        )
        == "pass"
    )


def test_script_refuses_local_model_commands(tmp_path: Path) -> None:
    runner = goal_self_check.Runner(ROOT, tmp_path)
    try:
        runner.run(["ollama", "serve"])
    except RuntimeError as exc:
        assert "local-model" in str(exc)
    else:
        raise AssertionError("local model command was not refused")
