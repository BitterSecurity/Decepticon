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


def test_langgraph_dev_stays_python_when_quantum_server_text_is_present() -> None:
    kind = goal_self_check.execution_kind(
        "ghcr.io/bittersecurity/decepticon-agent:latest",
        ["sh", "-c", "echo decepticon-quantum-server; exec langgraph dev --port 2024"],
    )
    assert kind == "python-langgraph"
    services = {
        "cli": {"environment": {"DECEPTICON_API_URL": "http://langgraph:2024"}},
        "langgraph": {
            "image": "ghcr.io/bittersecurity/decepticon-agent:latest",
            "command": [
                "sh",
                "-c",
                "echo decepticon-quantum-server; exec langgraph dev --port 2024",
            ],
        },
    }
    host = goal_self_check.api_host("http://langgraph:2024")
    target = services[host]
    client_kind = goal_self_check.execution_kind(target.get("image"), target.get("command"))
    assert client_kind != "quantum"


def test_langgraph_resumer_image_still_fails_after_command_rename() -> None:
    assert goal_self_check.resumer_is_legacy(
        "ghcr.io/bittersecurity/decepticon-langgraph:latest",
        ["python3", "-m", "decepticon.cli", "resume-windows"],
    )


def test_quantum_image_python_resume_script_is_still_legacy() -> None:
    assert goal_self_check.resumer_is_legacy(
        "decepticon-quantum-agent:local",
        ["sh", "-c", "exec /app/.venv/bin/python /app/resume.py"],
    )
    assert not goal_self_check.resumer_is_quantum(
        "decepticon-quantum-agent:local",
        ["sh", "-c", "exec /app/.venv/bin/python /app/resume.py"],
    )
    assert goal_self_check.resumer_is_quantum(
        "decepticon-quantum-agent:local",
        ["--watch", "--url", "http://langgraph:2024"],
        ["decepticon-time-window-resume"],
    )


def test_install_compose_comment_does_not_classify_as_quantum() -> None:
    comment_only = "# opt-in preview uses quantum-agent"
    assert goal_self_check.execution_kind("", comment_only) != "quantum"
    services = {
        "cli": {"environment": {"DECEPTICON_API_URL": "http://langgraph:2024"}},
        "langgraph": {
            "image": "ghcr.io/bittersecurity/decepticon-langgraph:2.2.2",
            "command": ["sh", "-c", "exec langgraph dev --host 0.0.0.0 --port 2024"],
        },
    }
    assert goal_self_check.default_runtime_kind(services) == "python-langgraph"


def test_github_api_token_host_is_exact() -> None:
    assert goal_self_check.is_github_api_url(
        "https://api.github.com/repos/BitterSecurity/Decepticon/releases/latest"
    )
    assert not goal_self_check.is_github_api_url("https://evil.example/api.github.com/repos")
    assert not goal_self_check.is_github_api_url("https://api.github.com.evil.example/repos")


def test_script_refuses_local_model_commands(tmp_path: Path) -> None:
    runner = goal_self_check.Runner(ROOT, tmp_path)
    try:
        runner.run(["ollama", "serve"])
    except RuntimeError as exc:
        assert "local-model" in str(exc)
    else:
        raise AssertionError("local model command was not refused")


def _product_performance(runner: object) -> dict[str, object]:
    matches = [item for item in runner.results if item["id"] == "product-performance"]
    assert len(matches) == 1
    return matches[0]


def _mark_feature_parity(runner: object) -> None:
    runner.add("synthetic-1", "1", "pass", "synthetic feature-parity condition 1")
    runner.add("synthetic-2", "2", "pass", "synthetic feature-parity condition 2")
    runner.add("synthetic-3", "3", "pass", "synthetic feature-parity condition 3")


def test_quantum_missing_evidence_records_condition_4_without_requiring_it(
    tmp_path: Path,
) -> None:
    runner = goal_self_check.Runner(ROOT, tmp_path)
    goal_self_check.check_performance(runner, "quantum", None)
    item = _product_performance(runner)
    assert item["condition"] == "4"
    assert item["verdict"] == "fail"
    assert item["required"] is False


def test_quantum_empty_evidence_records_condition_4_without_requiring_it(
    tmp_path: Path,
) -> None:
    evidence = tmp_path / "empty"
    evidence.mkdir()
    runner = goal_self_check.Runner(ROOT, tmp_path)
    goal_self_check.check_performance(runner, "quantum", evidence)
    item = _product_performance(runner)
    assert item["condition"] == "4"
    assert item["verdict"] == "fail"
    assert item["required"] is False


def test_quantum_pairs_json_records_condition_4_without_requiring_it(
    tmp_path: Path,
) -> None:
    evidence = tmp_path / "pairs"
    evidence.mkdir()
    (evidence / "pairs.json").write_text("[]\n", encoding="utf-8")
    runner = goal_self_check.Runner(ROOT, tmp_path)
    goal_self_check.check_performance(runner, "quantum", evidence)
    item = _product_performance(runner)
    assert item["condition"] == "4"
    assert item["verdict"] == "fail"
    assert item["required"] is False


def test_python_langgraph_records_condition_4_without_requiring_it(
    tmp_path: Path,
) -> None:
    runner = goal_self_check.Runner(ROOT, tmp_path)
    goal_self_check.check_performance(runner, "python-langgraph", None)
    item = _product_performance(runner)
    assert item["condition"] == "4"
    assert item["verdict"] == "fail"
    assert item["required"] is False


def test_feature_parity_pass_is_not_failed_by_condition_4(tmp_path: Path) -> None:
    empty = tmp_path / "empty"
    empty.mkdir()
    pairs = tmp_path / "pairs"
    pairs.mkdir()
    (pairs / "pairs.json").write_text("[]\n", encoding="utf-8")
    cases: list[tuple[str, str, Path | None]] = [
        ("quantum", "none", None),
        ("quantum", "empty", empty),
        ("quantum", "pairs", pairs),
        ("python-langgraph", "none", None),
    ]
    for kind, label, evidence in cases:
        out = tmp_path / f"run-{kind}-{label}"
        out.mkdir()
        runner = goal_self_check.Runner(ROOT, out)
        _mark_feature_parity(runner)
        goal_self_check.check_performance(runner, kind, evidence)
        unmet = goal_self_check.unmet_required_conditions(
            runner.results, {"1", "2", "3"}
        )
        assert unmet == []
        runner.add(
            "conditions-1-to-3",
            "5",
            "fail" if unmet else "pass",
            "GOAL.md conditions 1-3 are unmet" if unmet else "GOAL.md conditions 1-3 passed",
        )
        assert goal_self_check.overall_verdict(runner.results) == "pass"


def test_required_condition_2_fail_still_fails_overall(tmp_path: Path) -> None:
    runner = goal_self_check.Runner(ROOT, tmp_path)
    _mark_feature_parity(runner)
    runner.add("legacy-python-agent-removed", "2", "fail", "default path still starts Python")
    goal_self_check.check_performance(runner, "quantum", None)
    unmet = goal_self_check.unmet_required_conditions(runner.results, {"1", "2", "3"})
    assert unmet == ["2"]
    assert goal_self_check.overall_verdict(runner.results) == "fail"
