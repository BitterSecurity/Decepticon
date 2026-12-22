"""``python -m decepticon.cli`` dispatcher."""

from __future__ import annotations

import sys

from decepticon.cli.auth import main as auth_main
from decepticon.cli.blue_engagement import main as blue_engagement_main
from decepticon.cli.export_transcript import main as export_transcript_main
from decepticon.cli.scan import main as scan_main
from decepticon.cli.schedule import main as schedule_main
from decepticon.cli.telemetry import main as telemetry_main
from decepticon.cli.time_window_resume import main as time_window_resume_main
from decepticon.cli.view import main as view_main
from decepticon.cli.zip import main as zip_main


def _print_help() -> int:
    print(
        "decepticon-cli — headless / CI entry\n\n"
        "Subcommands:\n"
        "  scan               Run a one-shot security scan and emit SARIF\n"
        "  schedule           Schedule engagement runs on a cron (create|list|delete)\n"
        "  auth               Show provider/auth configuration (API keys + subscriptions)\n\n"
        "  blue-engagement    Create/read the Blue target configuration (blue.json)\n\n"
        "  zip                Export/import engagement workspaces as ZIP archives\n\n"
        "  export-transcript  Render an engagement event log as Markdown\n\n"
        "  telemetry          Inspect/control usage telemetry (status|preview|off|on)\n\n"
        "  view               Open a local engagement dashboard\n\n"
        "  time-window-resume Resume runs paused outside their RoE time window\n\n"
        "Run a subcommand with --help for its flags.",
        file=sys.stderr,
    )
    return 0


def main(argv: list[str] | None = None) -> int:
    args = list(argv if argv is not None else sys.argv[1:])
    if not args or args[0] in {"-h", "--help"}:
        return _print_help()
    sub = args[0]
    rest = args[1:]
    if sub == "scan":
        return scan_main(rest)
    if sub == "schedule":
        return schedule_main(rest)
    if sub == "auth":
        return auth_main(rest)
    if sub == "blue-engagement":
        return blue_engagement_main(rest)
    if sub == "zip":
        return zip_main(rest)
    if sub == "export-transcript":
        return export_transcript_main(rest)
    if sub == "telemetry":
        return telemetry_main(rest)
    if sub == "view":
        return view_main(rest)
    if sub == "time-window-resume":
        return time_window_resume_main(rest)
    print(f"unknown subcommand: {sub}\n", file=sys.stderr)
    _print_help()
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
