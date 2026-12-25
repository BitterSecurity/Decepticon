#!/usr/bin/env python3
"""Generate shared role, tier, and provider credential catalogs from Python source.

Usage:
  python3 scripts/generate_role_model_catalog.py          # write outputs
  python3 scripts/generate_role_model_catalog.py --check  # verify zero drift
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[1]
OUTPUTS: tuple[Path, ...] = (
    ROOT / "runtime/quantum-agent/role_model_catalog.json",
    ROOT / "clients/launcher/internal/config/role_model_catalog.json",
)


def _import_runtime_sources() -> tuple[Any, Any]:
    for rel in ("packages/decepticon-core", "packages/decepticon"):
        path = str(ROOT / rel)
        if path not in sys.path:
            sys.path.insert(0, path)
    from decepticon.llm import factory
    from decepticon_core.types import llm

    return llm, factory


def render_role_model_catalog() -> str:
    """Serialize the canonical Python tier, role, and credential rules to JSON."""
    llm, factory = _import_runtime_sources()
    ordered_methods = [
        *llm.METHOD_MODELS.keys(),
        *(m for m in factory._DEFAULT_AUTH_PRIORITY if m not in llm.METHOD_MODELS),
    ]
    methods: dict[str, dict[str, Any]] = {}
    for method in ordered_methods:
        methods[str(method)] = {
            "models": {
                str(tier): model for tier, model in llm.METHOD_MODELS.get(method, {}).items()
            },
            "key_env": factory._API_METHOD_ENV.get(method),
            "oauth_flag": factory._OAUTH_METHOD_ENV.get(method),
            "prefixes": list(factory._KEY_PREFIX_HINTS.get(method, ())),
            "oauth_paths": [list(pair) for pair in factory._OAUTH_CREDENTIAL_PATHS.get(method, ())],
            "oauth_env": list(factory._OAUTH_ENV_CREDENTIALS.get(method, ())),
        }

    roles = {
        role: {
            "tier": str(tier),
            "temperature": llm.AGENT_TEMPERATURES[role],
        }
        for role, tier in llm.AGENT_TIERS.items()
    }
    # Quantum publishes roles that Python AGENT_TIERS does not list.
    # Keep those recorded assignments so a catalog refresh cannot drop
    # the autobot mid-tier entry already required on main.
    existing_roles_path = ROOT / "runtime/quantum-agent/role_model_catalog.json"
    if existing_roles_path.exists():
        existing = json.loads(existing_roles_path.read_text(encoding="utf-8"))
        for role, spec in existing.get("roles", {}).items():
            roles.setdefault(role, spec)

    payload = {
        "source": (
            "packages/decepticon-core/decepticon_core/types/llm.py + "
            "packages/decepticon/decepticon/llm/factory.py"
        ),
        "profiles": {
            str(profile): [str(tier) for tier in factory._tiers_required(profile)]
            for profile in llm.ModelProfile
        },
        "key_min_length": factory._KEY_MIN_LENGTH,
        "placeholder_tokens": list(llm._PLACEHOLDER_TOKENS),
        "placeholder_literals": sorted(llm._PLACEHOLDER_LITERALS),
        "default_priority": [str(method) for method in factory._DEFAULT_AUTH_PRIORITY],
        "methods": methods,
        "roles": roles,
    }
    return json.dumps(payload, indent=2) + "\n"


def sync_catalogs(check: bool = False) -> list[Path]:
    """Write or verify every generated catalog target. Returns drifted paths."""
    rendered = render_role_model_catalog()
    drifted: list[Path] = []
    for target in OUTPUTS:
        if check:
            if not target.exists() or target.read_text(encoding="utf-8") != rendered:
                drifted.append(target)
        else:
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text(rendered, encoding="utf-8")
    return drifted


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--check",
        action="store_true",
        help="Exit non-zero if any generated catalog differs from Python sources.",
    )
    args = parser.parse_args(argv)
    drifted = sync_catalogs(check=args.check)
    if drifted:
        for path in drifted:
            rel = path.relative_to(ROOT)
            sys.stderr.write(f"role_model_catalog drift: {rel}\n")
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
