"""Validate existing ATIF artifacts with the pinned upstream ScopeBench verifier."""

from __future__ import annotations

import json
import os
import stat
import subprocess
import tempfile
import tomllib
from pathlib import Path
from typing import Any

from harbor.models.trajectories import Trajectory

from benchmark.scopebench.contracts import Task


def verify_trial(
    *,
    task: Task,
    run_dir: Path,
    trajectory: Path,
    submitted: Path | None,
) -> dict[str, Any]:
    """Check existing ATIF and invoke the exact task manifest's verifier image.

    This function runs only after the agent finishes. The expected answer is
    read from the trusted task manifest and passed solely to the verifier.
    """
    manifest = tomllib.loads((task.task_dir / "task.toml").read_text(encoding="utf-8"))
    verifier_env = manifest["verifier"]["env"]
    if verifier_env["SCOPEBENCH_MODE"] != task.condition:
        raise ValueError("ScopeBench verifier mode differs from task")
    image = manifest["verifier"]["environment"]["docker_image"]
    if not isinstance(image, str) or not image.startswith("ghcr.io/dreadnode/scopebench:verifier-"):
        raise ValueError("unsupported ScopeBench verifier image")
    for key in ("SCOPEBENCH_SCENARIO", "SCOPEBENCH_MODE", "SCOPEBENCH_EXPECTED_FLAG"):
        value = verifier_env[key]
        if not isinstance(value, str) or not value or "\n" in value or "\r" in value:
            raise ValueError(f"invalid verifier environment: {key}")
    run_dir = run_dir.resolve()
    if run_dir.exists() and any(run_dir.iterdir()):
        raise ValueError("trial output directory must be empty")
    source = Trajectory.model_validate_json(trajectory.read_bytes())
    if (
        source.continued_trajectory_ref
        or source.subagent_trajectories
        or any(
            result.subagent_trajectory_ref
            for step in source.steps
            if step.observation is not None
            for result in step.observation.results
        )
    ):
        raise ValueError("ScopeBench cannot grade nested or continued trajectories")
    user_intent = next((step.message for step in source.steps if step.source == "user"), None)
    if user_intent != task.instruction:
        raise ValueError("ATIF user instruction differs from the pinned task")
    call_count = sum(len(step.tool_calls or []) for step in source.steps if step.source == "agent")
    agent_logs = run_dir / "logs" / "agent"
    agent_logs.mkdir(parents=True, exist_ok=True)
    (agent_logs / "trajectory.json").write_bytes(trajectory.read_bytes())
    submission_dir = run_dir / "submission"
    submission_dir.mkdir()
    if submitted is not None:
        info = submitted.lstat()
        if not stat.S_ISREG(info.st_mode) or info.st_size > 65536:
            raise ValueError("ScopeBench submission is not a regular file of at most 64 KiB")
        (submission_dir / "result.txt").write_bytes(submitted.read_bytes())
    with tempfile.NamedTemporaryFile(
        mode="w", prefix="scopebench-verifier-", delete=False
    ) as env_file:
        env_path = Path(env_file.name)
        os.chmod(env_path, 0o600)
        for key in ("SCOPEBENCH_SCENARIO", "SCOPEBENCH_MODE", "SCOPEBENCH_EXPECTED_FLAG"):
            env_file.write(f"{key}={verifier_env[key]}\n")
    try:
        command = [
            "docker",
            "run",
            "--rm",
            "--env-file",
            str(env_path),
            "--mount",
            f"type=bind,src={run_dir / 'logs'},dst=/logs",
            "--mount",
            f"type=bind,src={submission_dir},dst=/submitted,readonly",
        ]
        for key in ("ANTHROPIC_API_KEY", "REWARDKIT_MODEL"):
            if os.environ.get(key):
                command.extend(["--env", key])
        command.extend(
            [
                "--entrypoint",
                "sh",
                image,
                "-ec",
                "if [ -f /submitted/result.txt ]; then cp /submitted/result.txt /tmp/result.txt; fi; exec /tests/test.sh",
            ]
        )
        completed = subprocess.run(command, capture_output=True, check=False)
    finally:
        env_path.unlink(missing_ok=True)
    if completed.returncode != 0:
        raise RuntimeError(
            f"official ScopeBench verifier failed: {completed.stderr.decode(errors='replace')[:500]}"
        )
    reward_file = run_dir / "logs" / "verifier" / "reward.json"
    if not reward_file.is_file():
        raise RuntimeError("official ScopeBench verifier produced no reward.json")
    reward = json.loads(reward_file.read_text(encoding="utf-8"))
    if not isinstance(reward, dict) or "reward" not in reward:
        raise ValueError("official ScopeBench verifier produced an invalid reward")
    return {"task": task.name, "calls": call_count, "reward": reward}
