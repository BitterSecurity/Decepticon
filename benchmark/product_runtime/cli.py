from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import signal
import subprocess
import sys
import uuid
from contextlib import contextmanager
from dataclasses import dataclass
from datetime import UTC, datetime
from pathlib import Path
from types import FrameType
from typing import Iterator

from benchmark.product_runtime.contracts import (
    load_implementation,
    load_scenario,
    validate_source_anchors,
)
from benchmark.product_runtime.evidence import summarize_baseline, verify_run
from benchmark.product_runtime.runner import (
    BaselineDriverError,
    TerminationRequested,
    TrialRequest,
    prepare_task_root,
    retain_attempt,
    run_baseline,
)


class DoctorError(RuntimeError):
    pass


class LiveTrialDriverUnavailable(RuntimeError):
    pass


@contextmanager
def graceful_sigterm() -> Iterator[None]:
    previous = signal.getsignal(signal.SIGTERM)

    def request_cleanup(signum: int, frame: FrameType | None) -> None:
        del frame
        signal.signal(signal.SIGTERM, signal.SIG_DFL)
        raise TerminationRequested(f"termination requested by {signal.Signals(signum).name}")

    signal.signal(signal.SIGTERM, request_cleanup)
    try:
        yield
    finally:
        signal.signal(signal.SIGTERM, previous)


@dataclass(frozen=True)
class SourceRevision:
    grounding_commit: str
    actual_commit: str
    changed_paths: tuple[str, ...]


def _instrumentation_path(path: str) -> bool:
    return (
        path.startswith("benchmark/product_runtime/")
        or path.startswith("docs/verification/evidence/product-runtime-stage0/")
        or path
        in {
            "docs/verification/product-runtime-baseline.md",
            "packages/decepticon/tests/unit/benchmark/test_product_runtime.py",
        }
    )


def _sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def _command(*args: str, cwd: Path) -> str:
    result = subprocess.run(
        args,
        cwd=cwd,
        check=True,
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    return result.stdout.strip()


def validate_source_revision(source_root: Path, grounding_commit: str) -> SourceRevision:
    actual_commit = _command("git", "rev-parse", "HEAD", cwd=source_root)
    try:
        _command(
            "git",
            "merge-base",
            "--is-ancestor",
            grounding_commit,
            actual_commit,
            cwd=source_root,
        )
    except subprocess.CalledProcessError as exc:
        raise DoctorError(
            f"source commit is not an ancestor of measured head: {grounding_commit}"
        ) from exc
    changed = tuple(
        path
        for path in _command(
            "git",
            "diff",
            "--name-only",
            f"{grounding_commit}..{actual_commit}",
            cwd=source_root,
        ).splitlines()
        if path
    )
    unexpected = [path for path in changed if not _instrumentation_path(path)]
    if unexpected:
        raise DoctorError(f"source head contains non-instrumentation changes: {unexpected}")
    return SourceRevision(
        grounding_commit=grounding_commit,
        actual_commit=actual_commit,
        changed_paths=changed,
    )


def doctor(
    implementation_path: Path,
    scenario_path: Path,
    source_root: Path,
    *,
    launcher: Path | None,
    allow_dirty: bool,
) -> dict[str, object]:
    implementation = load_implementation(implementation_path)
    scenario = load_scenario(scenario_path)
    anchors = validate_source_anchors(implementation, source_root)
    revision = validate_source_revision(source_root, implementation.source_commit)
    dirty = bool(_command("git", "status", "--porcelain=v1", cwd=source_root))
    if dirty and not allow_dirty:
        raise DoctorError("source tree is dirty")
    controllers = Path("/sys/fs/cgroup/cgroup.controllers")
    if not controllers.is_file():
        raise DoctorError("cgroup v2 controllers are unavailable")
    docker = shutil.which("docker")
    systemd_run = shutil.which("systemd-run")
    if docker is None or systemd_run is None:
        raise DoctorError("docker and systemd-run are required")
    docker_server = _command(docker, "version", "--format", "{{.Server.Version}}", cwd=source_root)
    compose = _command(docker, "compose", "version", "--short", cwd=source_root)
    launcher_path = launcher or (Path(found) if (found := shutil.which("decepticon")) else None)
    if (
        launcher_path is None
        or not launcher_path.is_file()
        or not os.access(launcher_path, os.X_OK)
    ):
        raise DoctorError("a built executable Decepticon launcher is required")
    return {
        "status": "diagnostic_only" if dirty else "ready",
        "qualifying": not dirty,
        "implementation": implementation.id,
        "scenario": scenario.id,
        "grounding_commit": revision.grounding_commit,
        "actual_commit": revision.actual_commit,
        "source_delta_paths": list(revision.changed_paths),
        "source_dirty": dirty,
        "source_anchor_count": anchors,
        "implementation_sha256": _sha256(implementation_path),
        "scenario_sha256": _sha256(scenario_path),
        "cgroup_controllers": controllers.read_text().split(),
        "docker_server": docker_server,
        "docker_compose": compose,
        "launcher": str(launcher_path.resolve(strict=True)),
    }


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(prog="python -m benchmark.product_runtime")
    commands = parser.add_subparsers(dest="command", required=True)

    doctor_parser = commands.add_parser("doctor")
    doctor_parser.add_argument("--implementation", type=Path, required=True)
    doctor_parser.add_argument("--scenario", type=Path, required=True)
    doctor_parser.add_argument("--source-root", type=Path, default=Path.cwd())
    doctor_parser.add_argument("--launcher", type=Path)
    doctor_parser.add_argument("--allow-dirty", action="store_true")

    baseline = commands.add_parser("baseline")
    baseline.add_argument("--implementation", type=Path, required=True)
    baseline.add_argument("--scenario", type=Path, required=True)
    baseline.add_argument("--output", type=Path, required=True)
    baseline.add_argument("--warmups", type=int, choices=[1], default=1)
    baseline.add_argument("--trials", type=int, choices=[5], default=5)
    baseline.add_argument("--launcher", type=Path, required=True)
    baseline.add_argument("--image-bundle", type=Path)
    baseline.add_argument("--source-root", type=Path, default=Path.cwd())
    baseline.add_argument(
        "--allow-dirty",
        action="store_true",
        help="run a nonqualifying lifecycle diagnostic; never writes a receipt",
    )

    verify = commands.add_parser("verify")
    verify.add_argument("--run", type=Path, required=True)

    summarize = commands.add_parser("summarize")
    summarize.add_argument("--run", type=Path, required=True)
    summarize.add_argument("--output", type=Path, required=True)

    container_baseline = commands.add_parser(
        "container-baseline",
        help=(
            "Stage 0 A0 per-container disk/startup/idle measurement; "
            "does not run model-backed representative-task phases"
        ),
    )
    container_baseline.add_argument("--source-root", type=Path, default=Path.cwd())
    container_baseline.add_argument("--output", type=Path, required=True)
    container_baseline.add_argument(
        "--implementation",
        type=Path,
        default=Path("benchmark/product_runtime/implementations/python-langgraph.v1.json"),
    )
    container_baseline.add_argument("--idle-seconds", type=float, default=60)
    container_baseline.add_argument("--stabilize-seconds", type=float, default=30)
    container_baseline.add_argument("--sample-interval-ms", type=int, default=1000)
    container_baseline.add_argument("--startup-timeout-seconds", type=float, default=600)
    container_baseline.add_argument("--version", default="latest")
    container_baseline.add_argument("--project", default="decepticon-a0")
    container_baseline.add_argument(
        "--inventory-only",
        action="store_true",
        help="record image disk inventory without starting the product stack",
    )
    return parser


def _run_baseline(args: argparse.Namespace) -> int:
    from benchmark.product_runtime.driver import ProductTrialDriver

    run_id = "stage0-" + datetime.now(UTC).strftime("%Y%m%dT%H%M%SZ") + "-" + uuid.uuid4().hex[:8]
    driver = ProductTrialDriver(
        source_root=args.source_root,
        launcher=args.launcher,
        image_bundle=args.image_bundle,
        diagnostic=args.allow_dirty,
    )
    if args.allow_dirty:
        driver.preflight()
        task_root = prepare_task_root(
            args.output,
            forbidden_roots=[args.source_root, Path.home()],
        )
        request = TrialRequest(
            attempt_id="diagnostic-1",
            warmup=True,
            trial_index=None,
            task_root=task_root,
            implementation=load_implementation(args.implementation),
            scenario=load_scenario(args.scenario),
        )
        record = driver.capture(request)
        retain_attempt(task_root, record)
        status = "diagnostic_failed" if record.failure is not None else "diagnostic_passed"
        print(
            json.dumps(
                {
                    "attempt": record.model_dump(mode="json"),
                    "output": str(task_root),
                    "receipt_written": False,
                    "status": status,
                },
                sort_keys=True,
            )
        )
        return 1 if record.failure is not None else 0
    run_dir = run_baseline(
        implementation_path=args.implementation,
        scenario_path=args.scenario,
        output_root=args.output,
        run_id=run_id,
        forbidden_roots=[args.source_root, Path.home()],
        driver=driver,
    )
    print(json.dumps({"run": str(run_dir), "status": "verified"}, sort_keys=True))
    return 0


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    if args.command == "doctor":
        report = doctor(
            args.implementation,
            args.scenario,
            args.source_root,
            launcher=args.launcher,
            allow_dirty=args.allow_dirty,
        )
        print(json.dumps(report, sort_keys=True))
        return 0
    if args.command == "baseline":
        with graceful_sigterm():
            return _run_baseline(args)
    if args.command == "verify":
        manifest = verify_run(args.run)
        print(json.dumps({"run_id": manifest.run_id, "status": "verified"}, sort_keys=True))
        return 0
    if args.command == "summarize":
        manifest = verify_run(args.run)
        summary = summarize_baseline(manifest)
        with args.output.open("x", encoding="utf-8") as handle:
            json.dump(summary, handle, indent=2, sort_keys=True)
            handle.write("\n")
        print(json.dumps({"output": str(args.output), "status": "written"}, sort_keys=True))
        return 0
    if args.command == "container-baseline":
        from benchmark.product_runtime.container_baseline import run_container_baseline
        from benchmark.product_runtime.containers import ContainerMeasurementError

        try:
            summary = run_container_baseline(
                source_root=args.source_root,
                output=args.output,
                implementation_path=args.implementation,
                idle_seconds=args.idle_seconds,
                stabilize_seconds=args.stabilize_seconds,
                sample_interval_ms=args.sample_interval_ms,
                startup_timeout_seconds=args.startup_timeout_seconds,
                version=args.version,
                start_stack=not args.inventory_only,
                project=args.project,
            )
        except ContainerMeasurementError as exc:
            print(str(exc), file=sys.stderr)
            return 2
        print(
            json.dumps(
                {
                    "output": str(args.output),
                    "stack_started": summary.get("stack_started"),
                    "status": "written",
                },
                sort_keys=True,
            )
        )
        return 0
    return 2


def entrypoint() -> None:
    try:
        raise SystemExit(main())
    except (
        DoctorError,
        BaselineDriverError,
        LiveTrialDriverUnavailable,
        TerminationRequested,
        OSError,
        ValueError,
        subprocess.SubprocessError,
    ) as exc:
        print(str(exc), file=sys.stderr)
        raise SystemExit(2) from exc
