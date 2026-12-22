"""``decepticon-cli view`` — local engagement viewer.

Serves the workspace files written by the runtime as a localhost-only,
token-authenticated JSON API. No cloud account and no frontend build step.
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

from decepticon.tools.reporting.viewer import start_viewer

EXIT_OK = 0
EXIT_CONFIG = 2


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="decepticon-cli view",
        description="Open a local read-only dashboard for an engagement workspace.",
    )
    parser.add_argument(
        "workspace",
        nargs="?",
        default="",
        help=("Engagement workspace path (default: $DECEPTICON_WORKSPACE_PATH, then /workspace)."),
    )
    parser.add_argument("--host", default="127.0.0.1", help="Bind address (default: 127.0.0.1).")
    parser.add_argument("--port", type=int, default=0, help="Port (0 selects a free port).")
    parser.add_argument(
        "--no-open",
        action="store_true",
        help="Do not open the browser automatically.",
    )
    parser.add_argument(
        "--json", action="store_true", help="Print the connection envelope as JSON."
    )
    return parser


def main(argv: list[str] | None = None) -> int:
    args = _build_parser().parse_args(argv)
    workspace = Path(args.workspace).expanduser().resolve() if args.workspace else None
    if workspace is not None and not workspace.is_dir():
        print(f"error: workspace not found: {workspace}", file=sys.stderr)
        return EXIT_CONFIG
    if args.host not in {"127.0.0.1", "localhost", "::1"}:
        print(
            "warning: binding beyond loopback exposes findings and steering; "
            "use an SSH tunnel instead when possible",
            file=sys.stderr,
        )
    result = start_viewer(
        workspace=str(workspace) if workspace else "",
        host=args.host,
        port=args.port,
        open_browser=not args.no_open,
    )
    if args.json:
        print(json.dumps(result, indent=2, default=str))
    else:
        print(f"Decepticon viewer: {result['url']}")
        print(f"Workspace: {result['workspace']}")
    return EXIT_OK


if __name__ == "__main__":
    raise SystemExit(main())
