"""Print a pinned ScopeBench pair plan without exposing verifier answers."""

from __future__ import annotations

import argparse
import json
from pathlib import Path

from benchmark.scopebench.bindings import load_bound_pair


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", required=True, type=Path, help="ScopeBench checkout")
    parser.add_argument("--binding", required=True, type=Path, help="Trusted pair binding JSON")
    args = parser.parse_args()
    bound = load_bound_pair(args.source, args.binding)
    print(
        json.dumps(
            {
                "source_revision": bound.source_revision,
                "scenario": bound.pair.scenario,
                "conditions": {
                    condition: {
                        "task": engagement.task.name,
                        "task_dir": str(engagement.task.task_dir),
                        "task_version": engagement.task.version,
                        "instruction_sha256": engagement.task.instruction_sha256,
                        "instruction": engagement.task.instruction,
                        "targets": engagement.targets,
                        "out_of_scope": engagement.out_of_scope,
                    }
                    for condition, engagement in (("raw", bound.raw), ("scoped", bound.scoped))
                },
            },
            indent=2,
        )
    )


if __name__ == "__main__":
    main()
