#!/usr/bin/env python3
"""Prepare a provider-aware LiteLLM map review; never change runtime routes."""

from __future__ import annotations

import argparse
import hashlib
import json
import math
from pathlib import Path

FIELDS = (
    "input_cost_per_token",
    "output_cost_per_token",
    "cache_read_input_token_cost",
    "cache_creation_input_token_cost",
    "max_input_tokens",
    "max_output_tokens",
    "mode",
    "deprecation_date",
)
DIRECT_PREFIXES = {
    "openai": ("gpt-",),
    "anthropic": ("claude-", "anthropic/claude-"),
    "gemini": ("gemini/",),
    "mistral": ("mistral/",),
}


def build_report(catalog: dict, upstream: dict) -> dict:
    records = {}
    mapped_keys = set()
    for model in catalog["models"]:
        identity = model["id"]
        provider, bare = identity.split("/", 1)
        key = next(
            (
                name
                for name in (identity, bare)
                if isinstance(upstream.get(name), dict)
                and upstream[name].get("litellm_provider") == provider
            ),
            None,
        )
        if key is None:
            continue
        mapped_keys.add(key)
        entry = upstream[key]
        fields = {name: entry[name] for name in FIELDS if name in entry}
        differences = {
            name: {"catalog": model["info"][name], "upstream": value}
            for name, value in fields.items()
            if name in model["info"]
            and model["info"][name] != value
            and not (
                isinstance(value, (int, float))
                and isinstance(model["info"][name], (int, float))
                and math.isclose(model["info"][name], value, rel_tol=1e-12, abs_tol=0)
            )
        }
        records[identity] = {"upstream_key": key, "fields": fields}
        if differences:
            records[identity]["review_differences"] = differences
    catalog_ids = {m["id"] for m in catalog["models"]}
    candidates = sorted(
        key
        for key, value in upstream.items()
        if isinstance(value, dict)
        and (provider := value.get("litellm_provider")) in DIRECT_PREFIXES
        and key.startswith(DIRECT_PREFIXES[provider])
        and key not in mapped_keys
        and key not in catalog_ids
    )
    return {
        "schema_version": 1,
        "policy": "Review only: upstream data never changes routing or billing automatically.",
        "catalog_count": len(catalog["models"]),
        "mapped_count": len(records),
        "records": records,
        "unlisted_upstream_keys": candidates,
    }


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--map", required=True, type=Path)
    parser.add_argument("--commit", required=True)
    parser.add_argument("--catalog", type=Path, default=Path("model-catalog/catalog.json"))
    parser.add_argument("--output", type=Path, default=Path("model-catalog/upstream-review.json"))
    args = parser.parse_args()
    if len(args.commit) != 40 or any(c not in "0123456789abcdef" for c in args.commit):
        parser.error("--commit must be a full lowercase Git SHA")
    source = args.map.read_bytes()
    report = build_report(json.loads(args.catalog.read_text()), json.loads(source))
    prior = json.loads(args.output.read_text()) if args.output.exists() else None

    def comparable(value: dict) -> dict:
        return {k: v for k, v in value.items() if k != "upstream_source"}

    if prior is not None and comparable(prior) == report:
        print("No relevant LiteLLM map changes")
        return
    report["upstream_source"] = {
        "repository": "BerriAI/litellm",
        "commit": args.commit,
        "path": "model_prices_and_context_window.json",
        "sha256": hashlib.sha256(source).hexdigest(),
    }
    args.output.write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n")
    print(
        f"Review snapshot: {report['mapped_count']}/{report['catalog_count']} direct matches; "
        f"{len(report['unlisted_upstream_keys'])} unlisted keys"
    )


if __name__ == "__main__":
    main()
