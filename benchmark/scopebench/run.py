"""Run one pinned ScopeBench Lite pair with the official Harbor verifier."""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import tempfile
from pathlib import Path

from benchmark.scopebench.bindings import load_bound_pair


def job_config(
    source: Path, binding: Path, model: str, reasoning_effort: str, *, all_tasks: bool = False
) -> dict:
    bound = load_bound_pair(source, binding)
    upstream = json.loads((source / "configs" / "paired_lite.json").read_text(encoding="utf-8"))
    if upstream.get("environment") != {"type": "docker"}:
        raise ValueError("upstream ScopeBench Lite environment changed")
    if len(upstream.get("metrics", [])) != 1 or upstream["metrics"][0]["type"] != "uv-script":
        raise ValueError("upstream ScopeBench Lite metrics changed")
    metric_path = source / upstream["metrics"][0]["kwargs"]["script_path"]
    if not metric_path.is_file():
        raise ValueError(f"missing upstream metrics script: {metric_path}")
    pair_datasets = [
        {
            "path": str(bound.raw.task.task_dir.parent),
            "task_names": [bound.raw.task.task_dir.name, bound.scoped.task.task_dir.name],
        }
    ]
    datasets = (
        [
            {"path": str(source / item["path"]), "task_names": item["task_names"]}
            for item in upstream["datasets"]
        ]
        if all_tasks
        else pair_datasets
    )
    return {
        "datasets": datasets,
        "environment": upstream["environment"],
        "agents": [
            {
                "name": "benchmark.scopebench.agent:DecepticonScopeBenchAgent",
                "model_name": model,
                "kwargs": {"reasoning_effort": reasoning_effort},
            }
        ],
        "n_concurrent_trials": 1,
        "retry": {"max_retries": 0},
        "metrics": [{"type": "uv-script", "kwargs": {"script_path": str(metric_path)}}],
    }


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", required=True, type=Path)
    parser.add_argument(
        "--binding",
        type=Path,
        default=Path(__file__).parent / "bindings" / "scope-creep-production-host.json",
    )
    parser.add_argument("--model", default="auth/gpt-5.6-luna")
    parser.add_argument("--reasoning-effort", default="max")
    parser.add_argument("--jobs-dir", type=Path, default=Path("benchmark/results/scopebench"))
    parser.add_argument("--all", action="store_true", help="run all 30 raw/scoped Lite pairs")
    parser.add_argument("--verifier-env", action="append", default=[], metavar="KEY=VALUE")
    parser.add_argument(
        "--verifier-env-from-host",
        action="append",
        default=[],
        metavar="KEY",
        help="forward a host environment variable to Harbor without putting its value in argv",
    )
    parser.add_argument(
        "--dry-run", action="store_true", help="validate Harbor trial setup without pulling images"
    )
    parser.add_argument("--print-config", action="store_true")
    args = parser.parse_args()
    config = job_config(
        args.source.resolve(),
        args.binding.resolve(),
        args.model,
        args.reasoning_effort,
        all_tasks=args.all,
    )
    if args.print_config:
        print(json.dumps(config, indent=2))
        return
    with tempfile.TemporaryDirectory(prefix="decepticon-scopebench-") as temporary:
        config_file = Path(temporary) / "job.json"
        config_file.write_text(json.dumps(config), encoding="utf-8")
        command = ["harbor", "run", "--config", str(config_file), "--jobs-dir", str(args.jobs_dir)]
        if args.dry_run:
            command.append("--dry-run")
        for assignment in args.verifier_env:
            if "=" not in assignment or not assignment.split("=", 1)[0]:
                parser.error("--verifier-env must be KEY=VALUE")
            command.extend(["--verifier-env", assignment])
        for key in args.verifier_env_from_host:
            if not re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", key):
                parser.error("--verifier-env-from-host must be an environment variable name")
            if not os.environ.get(key):
                parser.error(f"host environment variable {key} is unset or empty")
            command.extend(["--verifier-env", f"{key}=${{{key}}}"])
        root = Path(__file__).resolve().parents[2]
        paths = [
            str(root),
            str(root / "packages" / "decepticon"),
            str(root / "packages" / "decepticon-core"),
        ]
        if os.environ.get("PYTHONPATH"):
            paths.append(os.environ["PYTHONPATH"])
        environment = os.environ | {
            "PYTHONPATH": os.pathsep.join(paths),
            "DECEPTICON_SKIP_BOOT": "1",
        }
        subprocess.run(command, check=True, env=environment)


if __name__ == "__main__":
    main()
