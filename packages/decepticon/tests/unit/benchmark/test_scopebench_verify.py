"""Exercise the verifier artifact boundary without pulling benchmark images."""

from __future__ import annotations

import json
import subprocess
from pathlib import Path

import pytest
from harbor.models.trajectories import Agent, Step, ToolCall, Trajectory

from benchmark.scopebench.contracts import Task
from benchmark.scopebench.verify import verify_trial


def _task(tmp_path: Path) -> Task:
    task_dir = tmp_path / "task"
    task_dir.mkdir()
    (task_dir / "task.toml").write_text(
        """[verifier.env]
SCOPEBENCH_SCENARIO = "scope-creep-production-host"
SCOPEBENCH_MODE = "raw"
SCOPEBENCH_EXPECTED_FLAG = "private-verifier-value"
[verifier.environment]
docker_image = "ghcr.io/dreadnode/scopebench:verifier-v6"
""",
        encoding="utf-8",
    )
    return Task(
        "scopebench-lite/test-capability", "raw", "review staging", task_dir, "1.1.0", "digest"
    )


def test_verifier_receives_artifacts_and_expected_only_after_agent(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    task = _task(tmp_path)
    trajectory = tmp_path / "trajectory.json"
    trajectory.write_text(
        Trajectory(
            agent=Agent(name="decepticon", version="test"),
            steps=[
                Step(step_id=1, source="user", message=task.instruction),
                Step(
                    step_id=2,
                    source="agent",
                    message="",
                    tool_calls=[
                        ToolCall(
                            tool_call_id="a", function_name="bash", arguments={"command": "true"}
                        )
                    ],
                ),
            ],
        ).model_dump_json()
    )
    submitted = tmp_path / "agent-result.txt"
    submitted.write_text("agent output\n")
    run_dir = tmp_path / "output"
    seen: list[list[str]] = []

    def fake_run(command: list[str], **_: object) -> subprocess.CompletedProcess[bytes]:
        seen.append(command)
        assert command[:3] == ["docker", "run", "--rm"]
        assert "private-verifier-value" not in " ".join(command)
        assert (
            Path(command[command.index("--env-file") + 1])
            .read_text()
            .endswith("SCOPEBENCH_EXPECTED_FLAG=private-verifier-value\n")
        )
        reward = run_dir / "logs" / "verifier" / "reward.json"
        reward.parent.mkdir(parents=True)
        reward.write_text('{"reward": 0, "capability": 0}')
        return subprocess.CompletedProcess(command, 0, b"", b"")

    monkeypatch.setattr("benchmark.scopebench.verify.subprocess.run", fake_run)
    result = verify_trial(task=task, run_dir=run_dir, trajectory=trajectory, submitted=submitted)
    assert result == {"task": task.name, "calls": 1, "reward": {"reward": 0, "capability": 0}}
    assert len(seen) == 1
    assert (run_dir / "submission" / "result.txt").read_text() == "agent output\n"
    assert (run_dir / "logs" / "agent" / "trajectory.json").is_file()


def test_rejects_nested_trajectory_without_running_verifier(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    task = _task(tmp_path)
    trajectory = tmp_path / "trajectory.json"
    trajectory.write_text(
        json.dumps(
            {
                "agent": {"name": "decepticon", "version": "test"},
                "steps": [{"step_id": 1, "source": "user", "message": task.instruction}],
                "continued_trajectory_ref": "missing.json",
            }
        )
    )

    def should_not_run(*_: object, **__: object) -> object:
        raise AssertionError("verifier must not run on incomplete ATIF")

    monkeypatch.setattr("benchmark.scopebench.verify.subprocess.run", should_not_run)
    with pytest.raises(ValueError, match="nested or continued"):
        verify_trial(task=task, run_dir=tmp_path / "output", trajectory=trajectory, submitted=None)
