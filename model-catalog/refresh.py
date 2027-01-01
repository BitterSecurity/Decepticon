#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.12"
# dependencies = ["pydantic==2.12.3", "PyYAML==6.0.3", "typer==0.20.0"]
# ///
# How to run: uv run model-catalog/refresh.py [--map PATH]
"""Refresh matched public catalog costs from LiteLLM; keep the last catalog on failure."""

from __future__ import annotations

import copy
import json
import math
import os
import sys
import tempfile
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any

import typer
from audit_upstream import direct_upstream_key
from generate import Catalog, generate

COST_FIELDS = (
    "cache_creation_input_token_cost",
    "cache_creation_input_token_cost_above_100k_tokens",
    "cache_creation_input_token_cost_above_272k_tokens",
    "cache_read_input_token_cost",
    "cache_read_input_token_cost_above_100k_tokens",
    "cache_read_input_token_cost_above_200k_tokens",
    "cache_read_input_token_cost_above_200k_tokens_priority",
    "cache_read_input_token_cost_above_272k_tokens",
    "cache_read_input_token_cost_batches",
    "cache_read_input_token_cost_flex",
    "cache_read_input_token_cost_priority",
    "input_cost_per_token",
    "input_cost_per_token_above_100k_tokens",
    "input_cost_per_token_above_200k_tokens",
    "input_cost_per_token_above_200k_tokens_priority",
    "input_cost_per_token_above_256k_tokens",
    "input_cost_per_token_above_272k_tokens",
    "input_cost_per_token_batches",
    "input_cost_per_token_cache_hit",
    "input_cost_per_token_flex",
    "input_cost_per_token_priority",
    "output_cost_per_token",
    "output_cost_per_token_above_100k_tokens",
    "output_cost_per_token_above_200k_tokens",
    "output_cost_per_token_above_200k_tokens_priority",
    "output_cost_per_token_above_256k_tokens",
    "output_cost_per_token_above_272k_tokens",
    "output_cost_per_token_batches",
    "output_cost_per_token_flex",
    "output_cost_per_token_priority",
)
LIMIT_FIELDS = ("max_input_tokens", "max_output_tokens")
LITELLM_COMMITS = (
    "https://api.github.com/repos/BerriAI/litellm/commits"
    "?path=model_prices_and_context_window.json&per_page=1"
)
LITELLM_MAP = (
    "https://raw.githubusercontent.com/BerriAI/litellm/{commit}/"
    "model_prices_and_context_window.json"
)
USER_AGENT = "Decepticon-model-catalog"


class RefreshError(ValueError):
    def __init__(self, detail: str) -> None:
        self.detail = detail
        super().__init__(detail)


def require(condition: bool, detail: str) -> None:
    if not condition:
        raise RefreshError(detail)


def provider_priced(info: dict[str, Any]) -> bool:
    source = info.get("pricing_source")
    return isinstance(source, str) and "BerriAI/litellm" not in source


def finite_cost(value: object) -> bool:
    return (
        isinstance(value, (int, float))
        and not isinstance(value, bool)
        and 0 <= value <= sys.float_info.max
    )


def same_number(left: object, right: object) -> bool:
    return (
        isinstance(left, (int, float))
        and isinstance(right, (int, float))
        and not isinstance(left, bool)
        and not isinstance(right, bool)
        and math.isclose(float(left), float(right), rel_tol=1e-12, abs_tol=0)
    )


def apply_upstream(
    catalog: dict[str, Any], upstream: dict[str, Any]
) -> tuple[dict[str, Any], dict[str, int]]:
    require(isinstance(upstream, dict), "LiteLLM map is not an object")
    updated = copy.deepcopy(catalog)
    stats = {"matched": 0, "cost_updates": 0, "limit_updates": 0, "skipped_provider_prices": 0}
    for model in updated["models"]:
        identity = model["id"]
        require(
            not identity.startswith("grok-sub/"), "Public catalog cannot refresh grok-sub routes"
        )
        key = direct_upstream_key(identity, upstream)
        if key is None:
            continue
        stats["matched"] += 1
        entry = upstream[key]
        info = model["info"]
        skip_costs = provider_priced(info)
        if skip_costs:
            stats["skipped_provider_prices"] += 1
        else:
            for name in COST_FIELDS:
                if name not in info or name not in entry or not finite_cost(entry[name]):
                    continue
                current = info[name]
                if not finite_cost(current) or same_number(current, entry[name]):
                    continue
                info[name] = entry[name]
                stats["cost_updates"] += 1
        for name in LIMIT_FIELDS:
            if name not in info or name not in entry:
                continue
            value = entry[name]
            if not isinstance(value, int) or isinstance(value, bool) or value <= 0:
                continue
            if info[name] != value:
                info[name] = value
                stats["limit_updates"] += 1
    require(
        not any(item["id"].startswith("grok-sub/") for item in updated["models"]),
        "Refresh created a grok-sub route",
    )
    Catalog.model_validate(updated)
    return updated, stats


def read_map(path: Path) -> dict[str, Any]:
    payload = json.loads(path.read_text(encoding="utf-8"))
    require(isinstance(payload, dict), "LiteLLM map is not an object")
    return payload


def http_get(url: str) -> bytes:
    request = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
    with urllib.request.urlopen(request, timeout=120) as response:
        return response.read()


def fetch_upstream_map() -> dict[str, Any]:
    commits = json.loads(http_get(LITELLM_COMMITS).decode("utf-8"))
    require(isinstance(commits, list) and commits, "LiteLLM commit list is empty")
    commit = commits[0].get("sha")
    require(isinstance(commit, str) and len(commit) == 40, "LiteLLM commit is not a full SHA")
    payload = json.loads(http_get(LITELLM_MAP.format(commit=commit)).decode("utf-8"))
    require(isinstance(payload, dict), "LiteLLM map is not an object")
    return payload


def catalog_paths(root: Path) -> list[Path]:
    overlay = json.loads((root / "model-catalog/overlay.json").read_text(encoding="utf-8"))
    paths = [root / "model-catalog/catalog.json", root / "model-catalog/overlay.json"]
    paths.extend(root / path for path in overlay.get("outputs", {}))
    if overlay.get("ui"):
        paths.append(root / overlay["ui"]["path"])
    if overlay.get("cli"):
        paths.append(root / overlay["cli"]["path"])
        if overlay.get("product") == "oss":
            paths.append(root / "clients/tui/src/commands/configuredModelRoutes.ts")
    return paths


def snapshot(paths: list[Path]) -> dict[Path, bytes | None]:
    return {path: path.read_bytes() if path.exists() else None for path in paths}


def restore(saved: dict[Path, bytes | None]) -> None:
    for path, content in saved.items():
        if content is None:
            if path.exists():
                path.unlink()
            continue
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(content)


def write_catalog(path: Path, catalog: dict[str, Any]) -> None:
    encoded = json.dumps(catalog, indent=2, ensure_ascii=False) + "\n"
    fd, tmp_name = tempfile.mkstemp(prefix="catalog.", suffix=".json", dir=path.parent)
    tmp_path = Path(tmp_name)
    try:
        with os.fdopen(fd, "w", encoding="utf-8", newline="\n") as handle:
            handle.write(encoded)
        tmp_path.chmod(path.stat().st_mode & 0o777)
        tmp_path.replace(path)
    except OSError:
        if tmp_path.exists():
            tmp_path.unlink()
        raise


def refresh(root: Path, upstream: dict[str, Any]) -> dict[str, int]:
    catalog_path = root / "model-catalog/catalog.json"
    current = json.loads(catalog_path.read_text(encoding="utf-8"))
    updated, stats = apply_upstream(current, upstream)
    if updated == current:
        generate(root, check=True)
        return stats
    saved = snapshot(catalog_paths(root))
    try:
        write_catalog(catalog_path, updated)
        generate(root)
        generate(root, check=True)
    except (OSError, ValueError):
        restore(saved)
        raise
    return stats


def fallback(detail: str) -> None:
    print(f"LiteLLM unreachable or invalid; keeping last known catalog ({detail})")


def main(
    map_path: Path | None = typer.Option(None, "--map"),
    root: Path | None = typer.Option(None, "--root"),
    require_map: bool = typer.Option(False, "--require-map"),
) -> None:
    repo = root or Path(__file__).resolve().parents[1]
    try:
        upstream = read_map(map_path) if map_path is not None else fetch_upstream_map()
    except (
        RefreshError,
        OSError,
        TimeoutError,
        urllib.error.URLError,
        json.JSONDecodeError,
        ValueError,
    ) as error:
        fallback(error.__class__.__name__)
        raise typer.Exit(1 if require_map else 0) from error
    try:
        stats = refresh(repo, upstream)
    except (OSError, ValueError, KeyError, TypeError) as error:
        # A local generation, verification or restore error must block the PR.
        # Avoid leaking credentials or file paths from the original exception.
        typer.echo(f"Catalog verification failed ({error.__class__.__name__})", err=True)
        raise typer.Exit(1) from error
    print(
        "Refreshed catalog from LiteLLM: "
        f"{stats['matched']} matched, {stats['cost_updates']} cost fields, "
        f"{stats['limit_updates']} token limits, "
        f"{stats['skipped_provider_prices']} provider-priced records skipped"
    )


if __name__ == "__main__":
    typer.run(main)
