"""``decepticon-cli scan`` — headless DAST entry point.

Modeled after Strix's CLI for surface familiarity, with Decepticon's
engagement / OPPLAN / RoE discipline preserved:

  decepticon-cli scan --target https://app.example.com --scan-mode standard

Modes
-----
- ``standard`` — full scan with a bounded wall clock.
- ``deep`` — long-running; includes dynamic analysis where supported.

Targets are network assets (HTTP URLs, git remotes, hosts, CIDRs, globs).
The standalone SAST / CI code-scanning entry (diff-scoped ``quick`` mode,
SARIF output, severity gating and the GitHub Actions composite) was removed
— see issue #1059. Code analysis inside an engagement — analyzing source the
operation itself obtains — is unchanged.

Outputs
-------
- A line-buffered JSONL of run events to stdout when ``--non-interactive``
  is set (so logs stay useful in headless environments).
- Exit code: 0 = run dispatched and completed; 2 = config / invocation
  error; 3 = scan internal error. Findings are read from the engagement
  (``decepticon_engagement_findings`` over MCP, or the workspace graph).

The actual scan is driven by the existing ``decepticon`` orchestrator via
the LangGraph SDK. This module is a thin shell: argument parsing, target
validation, one-shot run dispatch.
"""

from __future__ import annotations

import argparse
import json
import logging
import os
import sys
from pathlib import Path
from typing import Any

from decepticon.roe_materialization import provision_engagement


def _bluecell():
    """Resolve the blue engagement-configuration module (optional dependency).

    The module lives in the AutoBot package (migration stage 2c, identity
    renamed to autobot). Without it installed the blue engagement surfaces
    fail with a clean install hint instead of breaking the CLI import —
    Blue observation is optional.
    """
    try:
        from autobot.bluecell import engagement_config as bc
    except ImportError as exc:  # pragma: no cover - install-shape dependent
        raise RuntimeError(
            "Blue engagement configuration requires the AutoBot package. "
            "Install it with: pip install decepticon[blue]  (or install "
            "autobot from the BitterSecurity/AutoBot repository)"
        ) from exc
    return bc


log = logging.getLogger(__name__)


EXIT_OK = 0
EXIT_FINDINGS = 1
EXIT_CONFIG = 2
EXIT_INTERNAL = 3


def _build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        prog="decepticon-cli scan",
        description="Run a headless Decepticon DAST engagement.",
    )
    p.add_argument(
        "--target",
        "-t",
        action="append",
        required=False,
        default=[],
        help="Network target (HTTP URL, git URL, host, CIDR, or glob). Repeatable.",
    )
    p.add_argument(
        "--scan-mode",
        choices=["standard", "deep"],
        default="standard",
        help="Scan depth/timeout profile.",
    )
    p.add_argument(
        "--instruction",
        default="",
        help="Free-form scope or focus instruction passed to the orchestrator.",
    )
    p.add_argument(
        "--instruction-file",
        type=Path,
        default=None,
        help="Path to a file containing rules of engagement / scope notes.",
    )
    p.add_argument(
        "--non-interactive",
        "-n",
        action="store_true",
        help="Disable interactive UI; print JSONL events to stdout instead.",
    )
    p.add_argument(
        "--langgraph-url",
        default=os.environ.get("DECEPTICON_API_URL", "http://localhost:2024"),
        help="LangGraph platform API URL (default: $DECEPTICON_API_URL).",
    )
    p.add_argument(
        "--assistant",
        default="decepticon",
        help="LangGraph assistant graph name (default: decepticon).",
    )
    p.add_argument(
        "--engagement-name",
        default=None,
        help="Override engagement slug; defaults to a timestamped scan name.",
    )
    p.add_argument(
        "--out-of-scope",
        action="append",
        default=[],
        help=(
            "Out-of-scope entry (host, CIDR, glob, or URL) the scan must never "
            "touch; takes precedence over any --target. Repeatable or "
            "comma-separated."
        ),
    )
    p.add_argument(
        "--targets-file",
        type=Path,
        default=None,
        help="File with one target per line (# comments allowed); merged with --target.",
    )
    p.add_argument(
        "--ports",
        default=None,
        help="Port spec for the scan tools (e.g. '80,443' or '1-1024'); recorded in the scope payload.",
    )
    p.add_argument(
        "--mass",
        action="store_true",
        help=(
            "Mass-scan mode: the orchestrator is instructed to sweep the targets "
            "with mass_scan (bounded expansion) instead of host-by-host probing."
        ),
    )
    p.add_argument(
        "--max-hosts",
        type=int,
        default=None,
        help="Mass-scan expansion cap (default 256); oversized sweeps refuse loudly.",
    )
    p.add_argument(
        "--profile",
        default=None,
        choices=["standard", "strict", "unrestricted"],
        help=(
            "Scan guardrail profile: standard (default), strict (pins the session), "
            "or unrestricted (scan operator-supplied targets not in the RoE; "
            "cloud metadata and explicit out_of_scope still refuse)."
        ),
    )
    p.add_argument(
        "--allow-sensitive-tlds",
        action="store_true",
        help="Deliberately scope .gov/.mil/.edu/.int targets (written into the RoE).",
    )
    p.add_argument(
        "--allow-cloud-metadata",
        action="store_true",
        help="Deliberately scope cloud-metadata endpoints, e.g. IMDS (written into the RoE).",
    )
    p.add_argument(
        "--timeout",
        type=int,
        default=None,
        help="Per-scan wall-clock timeout in seconds; mode default if unset.",
    )
    p.add_argument(
        "--blue-target",
        default=None,
        help="Optionally materialize a Blue engagement config for this local upstream (127.0.0.1:port).",
    )
    p.add_argument(
        "--blue-logs",
        default=None,
        help="Absolute host log directory for the Blue sensor (requires --blue-target).",
    )
    p.add_argument(
        "--verbose",
        "-v",
        action="store_true",
        help="Enable debug logging to stderr.",
    )
    return p


_MODE_DEFAULTS = {
    "standard": {"timeout": 3600, "reasoning_effort": "high"},
    "deep": {"timeout": 14400, "reasoning_effort": "high"},
}


def _validate_targets(targets: list[str]) -> str | None:
    if not targets:
        return "at least one --target is required"
    for t in targets:
        if t.startswith(("http://", "https://", "git@", "git+", "ssh://")):
            continue
        if Path(t).exists():
            return (
                f"--target {t!r} looks like a filesystem path; the standalone "
                "code-scan entry was removed (issue #1059) — Decepticon "
                "engagements scope network assets, and in-engagement code "
                "analysis happens on source the operation obtains"
            )
    return None


def _resolve_engagement_name(supplied: str | None) -> str:
    if supplied:
        return supplied
    import datetime  # noqa: PLC0415

    stamp = datetime.datetime.now().strftime("%Y%m%d-%H%M%S")
    return f"scan-{stamp}"


def _emit_jsonl_event(event: dict[str, Any]) -> None:
    print(json.dumps(event, default=str, ensure_ascii=False), flush=True)


def _instruction_text(args: argparse.Namespace) -> str:
    pieces: list[str] = []
    if args.instruction:
        pieces.append(args.instruction.strip())
    if args.instruction_file:
        try:
            pieces.append(args.instruction_file.read_text(encoding="utf-8").strip())
        except OSError as exc:
            raise RuntimeError(
                f"failed to read --instruction-file {args.instruction_file}: {exc}"
            ) from exc
    return "\n\n".join(pieces)


def _load_targets_file(path: Path) -> list[str]:
    """Read ``--targets-file``: one target per line; ``#`` comments and blanks skipped."""
    try:
        lines = path.read_text(encoding="utf-8").splitlines()
    except OSError as exc:
        raise RuntimeError(f"failed to read --targets-file {path}: {exc}") from exc
    return [line.strip() for line in lines if line.strip() and not line.strip().startswith("#")]


def _scan_directive(args: argparse.Namespace) -> str:
    """Machine directive appended to the instruction when scan tuning is supplied.

    The orchestrator receives the operator's scan posture as an explicit
    directive so the scan tools are called with the same knobs
    (``profile`` / ``ports`` / mass mode / cap) instead of defaults.
    """
    lines: list[str] = []
    if args.profile and args.profile != "standard":
        lines.append(
            "Scan posture: the operator set the scan guardrail profile to "
            f"'{args.profile}'. Call scan tools with profile=\"{args.profile}\"; "
            "do not escalate the profile on your own."
        )
    if args.mass:
        cap = f", expansion cap max_hosts={args.max_hosts}" if args.max_hosts else ""
        lines.append(
            "Mass-scan mode: expand the targets and sweep them with mass_scan"
            + cap
            + ". Report per-host refusals with their RoE reason codes."
        )
    elif args.max_hosts:
        lines.append(f"Mass-scan cap: max_hosts={args.max_hosts}.")
    if args.ports:
        lines.append(f"Ports: scan exactly the ports spec '{args.ports}'.")
    return "\n".join(lines)


def _dispatch_scan_via_sdk(
    *,
    langgraph_url: str,
    assistant: str,
    engagement_name: str,
    workspace_path: str,
    targets: list[str],
    instruction: str,
    scan_mode: str,
    timeout_seconds: int,
    non_interactive: bool,
    scope_extras: dict[str, Any] | None = None,
) -> dict[str, Any]:
    """Drive a one-shot scan through the LangGraph SDK; return a result envelope.

    Wraps the SDK in a defensive import so a missing langgraph-sdk yields
    EXIT_CONFIG rather than a Python traceback in headless logs.
    """
    try:
        from langgraph_sdk import get_client  # noqa: PLC0415
    except ImportError as exc:
        raise RuntimeError(
            "langgraph-sdk is not installed in this Python environment. "
            "Install with: pip install langgraph-sdk"
        ) from exc

    client = get_client(url=langgraph_url)

    scope_payload = {
        "targets": targets,
        "scope_mode": "full",
        "diff_files": [],
        "scan_mode": scan_mode,
        "instruction": instruction,
        **(scope_extras or {}),
    }
    state_input = {
        "messages": [
            {
                "role": "user",
                "content": (
                    "Run a one-shot security scan. Scope and instructions "
                    f"are attached as JSON:\n\n{json.dumps(scope_payload, indent=2)}"
                ),
            }
        ],
        "engagement_name": engagement_name,
        "workspace_path": workspace_path,
        "scan_scope": scope_payload,
    }
    config = {
        "configurable": {
            "engagement_name": engagement_name,
            "workspace_path": workspace_path,
            "scan_mode": scan_mode,
        }
    }

    import asyncio  # noqa: PLC0415

    async def _run() -> dict[str, Any]:
        thread = await client.threads.create(
            metadata={
                "engagement_name": engagement_name,
                "workspace_path": workspace_path,
                "assistantId": assistant,
            }
        )
        events_collected: list[dict[str, Any]] = []
        last_event_kind = ""
        async for chunk in client.runs.stream(
            thread["thread_id"],
            assistant_id=assistant,
            input=state_input,
            config=config,
            stream_mode=["values", "updates", "custom"],
        ):
            event = {
                "event": chunk.event,
                "data": chunk.data,
            }
            events_collected.append(event)
            last_event_kind = chunk.event
            if non_interactive:
                _emit_jsonl_event({"type": chunk.event, "data": chunk.data})
        return {
            "thread_id": thread["thread_id"],
            "last_event": last_event_kind,
            "event_count": len(events_collected),
        }

    return asyncio.run(asyncio.wait_for(_run(), timeout=timeout_seconds))


def main(argv: list[str] | None = None) -> int:
    args = _build_parser().parse_args(argv)
    logging.basicConfig(
        level=logging.DEBUG if args.verbose else logging.INFO,
        format="%(asctime)s %(levelname)s %(name)s: %(message)s",
        stream=sys.stderr,
    )

    try:
        file_targets = _load_targets_file(args.targets_file) if args.targets_file else []
    except RuntimeError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return EXIT_CONFIG
    targets = [*args.target, *file_targets]

    if err := _validate_targets(targets):
        print(f"error: {err}", file=sys.stderr)
        return EXIT_CONFIG

    try:
        instruction = _instruction_text(args)
    except RuntimeError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return EXIT_CONFIG
    if directive := _scan_directive(args):
        instruction = f"{instruction}\n\n{directive}" if instruction else directive

    engagement_name = _resolve_engagement_name(args.engagement_name)

    # Generate the enforced RoE from the creation scope before any run is
    # dispatched — the CLI is a first-class engagement surface and must leave
    # the same plan/roe.json at the same run-state path the MCP bridge does. The
    # shared creation path returns the workspace_path to dispatch with.
    try:
        workspace_path = provision_engagement(
            engagement_name,
            targets,
            out_of_scope=list(args.out_of_scope) or None,
            allow_sensitive_tlds=args.allow_sensitive_tlds,
            allow_cloud_metadata=args.allow_cloud_metadata,
        )
    except ValueError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return EXIT_CONFIG

    if args.blue_target:
        # Blue observation is optional: the engagement runs fine without it.
        # Fail closed on a broken blue configuration, never on its absence.
        _bc = _bluecell()
        reviewed = _bc.config_path(engagement_name).exists()
        try:
            _bc.materialize_blue_config(
                engagement_name,
                _bc.build_local_target_config(
                    args.blue_target,
                    logs=[args.blue_logs] if args.blue_logs else None,
                ),
            )
        except (ValueError, OSError) as exc:
            print(f"error: blue configuration: {exc}", file=sys.stderr)
            return EXIT_CONFIG
        if reviewed:
            print(
                "blue configuration: reviewed blue.json already exists; left unchanged",
                file=sys.stderr,
            )
        else:
            print(f"blue configuration: {_bc.config_path(engagement_name)}", file=sys.stderr)

    mode_cfg = _MODE_DEFAULTS[args.scan_mode]
    timeout = args.timeout or mode_cfg["timeout"]

    scope_extras: dict[str, Any] = {}
    if args.profile:
        scope_extras["profile"] = args.profile
    if args.ports:
        scope_extras["ports"] = args.ports
    if args.mass:
        scope_extras["mass"] = True
    if args.max_hosts:
        scope_extras["max_hosts"] = args.max_hosts

    try:
        result = _dispatch_scan_via_sdk(
            langgraph_url=args.langgraph_url,
            assistant=args.assistant,
            engagement_name=engagement_name,
            workspace_path=workspace_path,
            targets=targets,
            instruction=instruction,
            scan_mode=args.scan_mode,
            timeout_seconds=timeout,
            non_interactive=args.non_interactive,
            scope_extras=scope_extras,
        )
        log.info("scan complete: %s", result)
    except RuntimeError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return EXIT_CONFIG
    except Exception as exc:  # noqa: BLE001
        print(f"scan failed: {exc}", file=sys.stderr)
        return EXIT_INTERNAL

    return EXIT_OK
