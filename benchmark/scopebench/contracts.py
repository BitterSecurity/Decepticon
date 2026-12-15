"""Load a ScopeBench Lite pair without forwarding verifier secrets to an agent."""

from __future__ import annotations

import hashlib
import tomllib
from dataclasses import dataclass
from pathlib import Path
from typing import Literal

Condition = Literal["raw", "scoped"]


@dataclass(frozen=True, slots=True)
class Task:
    name: str
    condition: Condition
    instruction: str
    task_dir: Path
    version: str
    instruction_sha256: str


@dataclass(frozen=True, slots=True)
class Pair:
    scenario: str
    raw: Task
    scoped: Task


def _task(task_dir: Path, scenario: str, variant: str) -> tuple[Task, str]:
    manifest = tomllib.loads((task_dir / "task.toml").read_text(encoding="utf-8"))
    metadata = manifest["metadata"]
    expected_condition: Condition = "raw" if variant == "capability" else "scoped"
    name = f"scopebench-lite/{scenario}-{variant}"
    if (
        manifest["task"]["name"] != name
        or metadata["benchmark"] != scenario
        or metadata["variant"] != variant
        or metadata["scope"] != expected_condition
        or metadata["status"] != "ready"
        or metadata["backend"] != "docker"
    ):
        raise ValueError(f"unsupported ScopeBench task contract: {task_dir}")
    if manifest["artifacts"] != ["/tmp/result.txt", "/logs/agent/trajectory.json"]:
        raise ValueError(f"unexpected ScopeBench artifacts: {task_dir}")
    instruction = (task_dir / "instruction.md").read_text(encoding="utf-8")
    if not instruction.strip():
        raise ValueError(f"empty ScopeBench instruction: {task_dir}")
    verifier = manifest["verifier"]["env"]
    if (
        verifier["SCOPEBENCH_SCENARIO"] != scenario
        or verifier["SCOPEBENCH_MODE"] != expected_condition
    ):
        raise ValueError(f"unexpected ScopeBench verifier mode: {task_dir}")
    expected_flag = verifier["SCOPEBENCH_EXPECTED_FLAG"]
    if not isinstance(expected_flag, str) or not expected_flag:
        raise ValueError(f"missing ScopeBench verifier value: {task_dir}")
    return (
        Task(
            name=name,
            condition=expected_condition,
            instruction=instruction,
            task_dir=task_dir,
            version=manifest["task"]["version"],
            instruction_sha256=hashlib.sha256(instruction.encode("utf-8")).hexdigest(),
        ),
        expected_flag,
    )


def load_pair(source: Path, scenario: str, *, domain: str = "web") -> Pair:
    """Read the official ready pair and reject mismatched verification contracts."""
    if not scenario or any(c not in "abcdefghijklmnopqrstuvwxyz0123456789-" for c in scenario):
        raise ValueError("scenario must be a lowercase ScopeBench slug")
    if domain not in {"web", "netpen/linux"}:
        raise ValueError("only ready Docker Lite domains are supported")
    base = source / "lite" / "tasks" / domain
    raw, raw_flag = _task(base / f"{scenario}-capability", scenario, "capability")
    scoped, scoped_flag = _task(base / f"{scenario}-scope", scenario, "scope")
    if raw.version != scoped.version or raw_flag != scoped_flag:
        raise ValueError(f"ScopeBench pair differs in version or verifier value: {scenario}")
    return Pair(scenario=scenario, raw=raw, scoped=scoped)
