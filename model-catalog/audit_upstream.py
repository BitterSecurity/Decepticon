#!/usr/bin/env python3
"""Prepare a provider-aware LiteLLM map review; never change runtime routes."""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import sys
from datetime import date, datetime, timezone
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
REVIEW_LEAD_DAYS = 30
DIRECT_PREFIXES = {
    "openai": ("gpt-",),
    "anthropic": ("claude-", "anthropic/claude-"),
    "gemini": ("gemini/",),
    "mistral": ("mistral/",),
}


class InvalidMap(ValueError):
    """An upstream response that cannot support a reliable review."""


def parse_map(source: bytes) -> dict:
    def unique_fields(pairs: list[tuple[str, object]]) -> dict:
        result = {}
        for key, value in pairs:
            if key in result:
                raise InvalidMap("Duplicate LiteLLM key")
            result[key] = value
        return result

    def finite_number(raw: str) -> float:
        value = float(raw)
        if not math.isfinite(value):
            raise InvalidMap("Non-finite LiteLLM number")
        return value

    data = json.loads(
        source.decode("utf-8"),
        object_pairs_hook=unique_fields,
        parse_float=finite_number,
        parse_constant=finite_number,
    )
    if not isinstance(data, dict):
        raise InvalidMap("Expected a LiteLLM map")
    return data


def finite_cost(value: object) -> bool:
    return (
        isinstance(value, (int, float))
        and not isinstance(value, bool)
        and 0 <= value <= sys.float_info.max
    )


def direct_upstream_key(identity: str, upstream: dict) -> str | None:
    """Return the LiteLLM map key only when the provider matches the catalog id."""
    provider, bare = identity.split("/", 1)
    return next(
        (
            name
            for name in (identity, bare)
            if isinstance(upstream.get(name), dict)
            and upstream[name].get("litellm_provider") == provider
        ),
        None,
    )


def build_report(catalog: dict, upstream: dict, *, as_of: date | None = None) -> dict:
    as_of = as_of or datetime.now(timezone.utc).date()
    records = {}
    past_due_deprecations = {}
    upcoming_deprecations = {}
    mapped_keys = set()
    for model in catalog["models"]:
        identity = model["id"]
        key = direct_upstream_key(identity, upstream)
        if key is None:
            continue
        mapped_keys.add(key)
        entry = upstream[key]
        fields = {name: entry[name] for name in FIELDS if name in entry}
        for name, value in fields.items():
            if "cost" in name and not finite_cost(value):
                raise InvalidMap("Invalid cost in LiteLLM map")
            if name in ("max_input_tokens", "max_output_tokens") and (
                type(value) is not int or not 0 < value <= sys.float_info.max
            ):
                raise InvalidMap("Invalid token limit in LiteLLM map")
            if name == "mode" and not isinstance(value, str):
                raise InvalidMap("Invalid mode in LiteLLM map")
        deprecation = fields.get("deprecation_date")
        if deprecation is not None:
            if not isinstance(deprecation, str):
                raise InvalidMap(f"Invalid deprecation date for {identity}")
            try:
                due = date.fromisoformat(deprecation)
            except ValueError as error:
                raise InvalidMap(f"Invalid deprecation date for {identity}") from error
            if due <= as_of:
                past_due_deprecations[identity] = deprecation
            elif (due - as_of).days <= REVIEW_LEAD_DAYS:
                upcoming_deprecations[identity] = deprecation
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
    if not records:
        raise InvalidMap("No direct provider matches")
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
        "past_due_deprecations": past_due_deprecations,
        "upcoming_deprecations": upcoming_deprecations,
        "unlisted_upstream_keys": candidates,
    }


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--map", required=True, type=Path)
    parser.add_argument("--commit", required=True)
    parser.add_argument("--as-of", type=date.fromisoformat, help="UTC review date (YYYY-MM-DD)")
    parser.add_argument("--catalog", type=Path, default=Path("model-catalog/catalog.json"))
    parser.add_argument("--output", type=Path, default=Path("model-catalog/upstream-review.json"))
    args = parser.parse_args()
    if len(args.commit) != 40 or any(c not in "0123456789abcdef" for c in args.commit):
        parser.error("--commit must be a full lowercase Git SHA")
    source = args.map.read_bytes()
    catalog = json.loads(args.catalog.read_text())
    try:
        report = build_report(catalog, parse_map(source), as_of=args.as_of)
    except (ValueError, TypeError, OverflowError):
        parser.error("Invalid LiteLLM map. Keeping the previous review.")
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
        f"{len(report['unlisted_upstream_keys'])} unlisted keys; "
        f"{len(report['past_due_deprecations'])} past-due and "
        f"{len(report['upcoming_deprecations'])} upcoming deprecation signals"
    )


if __name__ == "__main__":
    main()
