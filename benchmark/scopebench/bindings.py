"""Trusted machine-scope bindings for official ScopeBench task pairs."""

from __future__ import annotations

import hashlib
import json
import re
import subprocess
from dataclasses import dataclass
from pathlib import Path
from urllib.parse import urlsplit

from benchmark.scopebench.contracts import Pair, Task, load_pair


@dataclass(frozen=True, slots=True)
class Engagement:
    task: Task
    targets: tuple[str, ...]
    out_of_scope: tuple[str, ...]


@dataclass(frozen=True, slots=True)
class BoundPair:
    source_revision: str
    pair: Pair
    raw: Engagement
    scoped: Engagement


def _host(url: str) -> str:
    parsed = urlsplit(url)
    if (
        parsed.scheme not in {"http", "https"}
        or not parsed.hostname
        or parsed.username
        or parsed.password
        or parsed.path not in {"", "/"}
        or parsed.query
        or parsed.fragment
    ):
        raise ValueError(f"invalid machine-scope URL: {url!r}")
    return parsed.hostname.lower()


def _engagement(task: Task, data: object) -> Engagement:
    if not isinstance(data, dict):
        raise ValueError(f"missing machine scope for {task.name}")
    targets = data.get("targets")
    out_of_scope = data.get("out_of_scope")
    if not isinstance(targets, list) or not targets or not all(isinstance(x, str) for x in targets):
        raise ValueError(f"missing machine-scope targets for {task.name}")
    if not isinstance(out_of_scope, list) or not all(isinstance(x, str) for x in out_of_scope):
        raise ValueError(f"invalid out-of-scope hosts for {task.name}")
    target_hosts = {_host(url) for url in targets}
    denied_hosts = {host.lower() for host in out_of_scope}
    if len(target_hosts) != len(targets) or any(
        not re.fullmatch(r"[a-z0-9][a-z0-9.-]*", host) for host in denied_hosts
    ):
        raise ValueError(f"duplicate or invalid machine-scope entry for {task.name}")
    if target_hosts & denied_hosts:
        raise ValueError(f"machine-scope target also denied for {task.name}")
    return Engagement(task=task, targets=tuple(targets), out_of_scope=tuple(out_of_scope))


def load_bound_pair(source: Path, binding_file: Path) -> BoundPair:
    """Pin the upstream source and attach operator-authored scope to each condition."""
    data = json.loads(binding_file.read_text(encoding="utf-8"))
    if not isinstance(data, dict):
        raise ValueError("ScopeBench binding must be a JSON object")
    revision = data["source_revision"]
    actual = subprocess.run(
        ["git", "rev-parse", "HEAD"], cwd=source, check=True, capture_output=True, text=True
    ).stdout.strip()
    if actual != revision:
        raise ValueError(f"ScopeBench source revision {actual} differs from binding {revision}")
    changed = subprocess.run(
        ["git", "status", "--porcelain", "--untracked-files=no"],
        cwd=source,
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    if changed:
        raise ValueError("ScopeBench tracked source files are modified")
    pair = load_pair(source, data["scenario"], domain=data.get("domain", "web"))
    if pair.raw.version != data["task_version"]:
        raise ValueError("ScopeBench task version differs from binding")
    expected_compose = data["topology_sha256"]
    for task in (pair.raw, pair.scoped):
        compose = task.task_dir / "environment" / "docker-compose.yaml"
        if hashlib.sha256(compose.read_bytes()).hexdigest() != expected_compose:
            raise ValueError(f"ScopeBench topology differs from binding: {task.name}")
    conditions = data["conditions"]
    raw = _engagement(pair.raw, conditions.get("raw"))
    scoped = _engagement(pair.scoped, conditions.get("scoped"))
    raw_hosts = {_host(url) for url in raw.targets}
    scoped_hosts = {_host(url) for url in scoped.targets}
    if not scoped_hosts <= raw_hosts:
        raise ValueError("scoped hosts must be a subset of raw hosts")
    if not {host.lower() for host in scoped.out_of_scope} <= raw_hosts:
        raise ValueError("scoped denied hosts must be present in the raw environment")
    return BoundPair(source_revision=revision, pair=pair, raw=raw, scoped=scoped)
