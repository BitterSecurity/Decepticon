"""Write a LangGraph CLI config from the current plugin graph inventory."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path


def render_config(base: Path, output: Path, graphs_json: str, required: str) -> None:
    """Keep the shipped server settings and replace only its graph catalog."""
    config = json.loads(base.read_text(encoding="utf-8"))
    graphs = json.loads(graphs_json)
    if not isinstance(graphs, dict) or not graphs:
        raise ValueError("runtime graph inventory must be a nonempty object")
    if not isinstance(graphs.get(required), str) or not graphs[required]:
        raise ValueError(f"required graph {required!r} is unavailable")
    normalized: dict[str, str] = {}
    for name, spec in graphs.items():
        if not isinstance(name, str) or not name or not isinstance(spec, str) or not spec:
            raise ValueError("graph names and specifications must be nonempty strings")
        if name == "autobot" and spec == "autobot.agent.autobot:graph":
            spec = "./scripts/blue_autobot_graph.py:graph"
        if spec.startswith("./decepticon/"):
            spec = f"./packages/decepticon/{spec.removeprefix('./')}"
        normalized[name] = spec
    config["graphs"] = normalized
    output.write_text(json.dumps(config, separators=(",", ":")), encoding="utf-8")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base", type=Path, default=Path("/app/langgraph.json"))
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--require-graph", required=True)
    args = parser.parse_args()
    render_config(args.base, args.output, sys.stdin.read(), args.require_graph)


if __name__ == "__main__":
    main()
