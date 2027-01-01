#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.12"
# dependencies = ["pydantic==2.12.3", "PyYAML==6.0.3", "typer==0.20.0", "pytest==8.4.2"]
# ///
# How to run: uv run model-catalog/test_refresh.py
"""Offline LiteLLM refresh scenarios. Fixtures never contact a provider."""

from __future__ import annotations

import json
import shutil
import stat
import subprocess
import sys
from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[1]


def write_json(path: Path, payload: object) -> None:
    path.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")


def make_tree(tmp_path: Path) -> Path:
    shutil.copytree(ROOT / "model-catalog", tmp_path / "model-catalog")
    catalog = {
        "schema_version": 1,
        "models": [
            {
                "id": "openai/example",
                "params": {"model": "openai/example"},
                "info": {
                    "mode": "responses",
                    "input_cost_per_token": 1e-6,
                    "output_cost_per_token": 2e-6,
                },
                "ui": {"id": "openai/example", "label": "Example", "provider": "openai"},
            },
            {
                "id": "openai/provider-priced",
                "params": {"model": "openai/provider-priced"},
                "info": {
                    "input_cost_per_token": 3e-6,
                    "pricing_source": "https://developers.openai.com/api/docs/models/example",
                },
            },
            {
                "id": "groq/openai/example",
                "params": {"model": "groq/openai/example"},
                "info": {"input_cost_per_token": 9e-6},
            },
            {
                "id": "xai/grok-4.7",
                "params": {"model": "xai/grok-4.7"},
                "info": {"input_cost_per_token": 2e-6, "output_cost_per_token": 6e-6},
                "ui": {"id": "xai/grok-4.7", "label": "Grok 4.7", "provider": "xai"},
            },
        ],
    }
    write_json(tmp_path / "model-catalog/catalog.json", catalog)
    overlay = {
        "product": "oss",
        "outputs": {
            "config/litellm.yaml": {
                "providers": {
                    "openai": {"api_key": "os.environ/OPENAI_API_KEY"},
                    "xai": {"api_key": "os.environ/XAI_API_KEY"},
                    "groq": {"api_key": "os.environ/GROQ_API_KEY"},
                },
                "exclude": [],
                "routes": [],
                "settings": {},
                "format": "yaml",
            }
        },
        "cli": {
            "path": "clients/tui/src/commands/currentProdModels.ts",
            "groups": {},
        },
    }
    write_json(tmp_path / "model-catalog/overlay.json", overlay)
    subprocess.run(
        [sys.executable, str(tmp_path / "model-catalog/generate.py")],
        check=True,
        capture_output=True,
    )
    return tmp_path


def run_refresh(
    root: Path, map_path: Path | None = None, *, require_map: bool = False
) -> subprocess.CompletedProcess[str]:
    command = [sys.executable, str(root / "model-catalog/refresh.py"), "--root", str(root)]
    if require_map:
        command.append("--require-map")
    if map_path is not None:
        command.extend(["--map", str(map_path)])
    return subprocess.run(command, capture_output=True, text=True)


def sample_map() -> dict[str, object]:
    return {
        "example": {
            "litellm_provider": "openai",
            "mode": "chat",
            "deprecation_date": "2026-12-11",
            "input_cost_per_token": 4e-6,
            "output_cost_per_token": 8e-6,
            "max_input_tokens": 128000,
            "supports_reasoning": True,
        },
        "provider-priced": {
            "litellm_provider": "openai",
            "input_cost_per_token": 7e-6,
        },
        "groq/openai/example": {
            "litellm_provider": "openai",
            "input_cost_per_token": 1e-6,
        },
        "grok-4.7": {
            "litellm_provider": "xai",
            "input_cost_per_token": 3e-6,
            "output_cost_per_token": 9e-6,
            "max_output_tokens": 500000,
        },
        "grok-sub/grok-4.7": {
            "litellm_provider": "xai",
            "input_cost_per_token": 3e-6,
        },
    }


def test_refresh_updates_matched_costs_and_keeps_local_route_policy(tmp_path: Path) -> None:
    root = make_tree(tmp_path)
    overlay_before = (root / "model-catalog/overlay.json").read_bytes()
    catalog_before = json.loads((root / "model-catalog/catalog.json").read_text(encoding="utf-8"))
    params_before = {model["id"]: model["params"] for model in catalog_before["models"]}
    ui_before = {model["id"]: model.get("ui") for model in catalog_before["models"]}
    upstream = tmp_path / "map.json"
    write_json(upstream, sample_map())

    result = run_refresh(root, upstream)
    assert result.returncode == 0, result.stderr
    assert "keeping last known catalog" not in result.stdout

    catalog = json.loads((root / "model-catalog/catalog.json").read_text(encoding="utf-8"))
    models = {model["id"]: model for model in catalog["models"]}
    assert models["openai/example"]["info"]["input_cost_per_token"] == 4e-6
    assert models["openai/example"]["info"]["output_cost_per_token"] == 8e-6
    assert models["openai/example"]["info"]["mode"] == "responses"
    assert "max_input_tokens" not in models["openai/example"]["info"]
    assert "deprecation_date" not in models["openai/example"]["info"]
    assert "supports_reasoning" not in models["openai/example"]["info"]
    assert models["openai/provider-priced"]["info"]["input_cost_per_token"] == 3e-6
    assert models["groq/openai/example"]["info"]["input_cost_per_token"] == 9e-6
    assert models["xai/grok-4.7"]["info"]["input_cost_per_token"] == 3e-6
    assert "max_output_tokens" not in models["xai/grok-4.7"]["info"]
    assert all(not model["id"].startswith("grok-sub/") for model in catalog["models"])
    assert {model["id"]: model["params"] for model in catalog["models"]} == params_before
    assert {model["id"]: model.get("ui") for model in catalog["models"]} == ui_before
    assert (root / "model-catalog/overlay.json").read_bytes() == overlay_before

    generated = yaml.safe_load((root / "config/litellm.yaml").read_text(encoding="utf-8"))
    names = {row["model_name"] for row in generated["model_list"]}
    assert "openai/example" in names
    assert "xai/grok-4.7" in names
    assert "grok-sub/grok-4.7" not in names
    check = subprocess.run(
        [sys.executable, str(root / "model-catalog/generate.py"), "--check"],
        capture_output=True,
        text=True,
    )
    assert check.returncode == 0, check.stderr


def test_unreachable_or_invalid_map_keeps_last_known_catalog(tmp_path: Path) -> None:
    root = make_tree(tmp_path)
    before = {
        path: path.read_bytes()
        for path in (
            root / "model-catalog/catalog.json",
            root / "model-catalog/overlay.json",
            root / "config/litellm.yaml",
        )
    }
    missing = run_refresh(root, tmp_path / "missing-map.json")
    assert missing.returncode == 0, missing.stderr
    assert "keeping last known catalog" in missing.stdout
    invalid = tmp_path / "invalid-map.json"
    invalid.write_text("{", encoding="utf-8")
    broken = run_refresh(root, invalid)
    assert broken.returncode == 0, broken.stderr
    assert "keeping last known catalog" in broken.stdout
    strict = run_refresh(root, invalid, require_map=True)
    assert strict.returncode == 1
    assert "keeping last known catalog" in strict.stdout
    for path, content in before.items():
        assert path.read_bytes() == content


def test_generate_failure_restores_previous_catalog_and_outputs(tmp_path: Path) -> None:
    root = make_tree(tmp_path)
    catalog_before = (root / "model-catalog/catalog.json").read_bytes()
    yaml_before = (root / "config/litellm.yaml").read_bytes()
    upstream = tmp_path / "map.json"
    write_json(upstream, sample_map())
    overlay = json.loads((root / "model-catalog/overlay.json").read_text(encoding="utf-8"))
    overlay["unexpected"] = True
    write_json(root / "model-catalog/overlay.json", overlay)

    result = run_refresh(root, upstream)
    assert result.returncode != 0
    assert "Catalog verification failed" in result.stderr
    assert (root / "model-catalog/catalog.json").read_bytes() == catalog_before
    assert (root / "config/litellm.yaml").read_bytes() == yaml_before


def test_refresh_preserves_existing_catalog_permissions(tmp_path: Path) -> None:
    root = make_tree(tmp_path)
    path = root / "model-catalog/catalog.json"
    path.chmod(0o640)
    before = stat.S_IMODE(path.stat().st_mode)
    upstream = tmp_path / "map.json"
    write_json(upstream, sample_map())
    result = run_refresh(root, upstream)
    assert result.returncode == 0, result.stderr
    assert stat.S_IMODE(path.stat().st_mode) == before


def test_unrepresentable_cost_retains_local_price(tmp_path: Path) -> None:
    root = make_tree(tmp_path)
    upstream = tmp_path / "map.json"
    payload = sample_map()
    payload["example"]["input_cost_per_token"] = 10**400
    write_json(upstream, payload)
    result = run_refresh(root, upstream)
    assert result.returncode == 0, result.stderr
    catalog = json.loads((root / "model-catalog/catalog.json").read_text())
    assert catalog["models"][0]["info"]["input_cost_per_token"] == 1e-6


def test_refresh_cli_does_not_print_environment_secrets(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = make_tree(tmp_path)
    monkeypatch.setenv("OPENAI_API_KEY", "sk-secret-fixture-value")
    upstream = tmp_path / "map.json"
    write_json(upstream, sample_map())
    result = run_refresh(root, upstream)
    combined = result.stdout + result.stderr
    assert "sk-secret-fixture-value" not in combined
    assert "OPENAI_API_KEY" not in combined


@pytest.mark.parametrize(
    ("step", "stubs", "message"),
    [
        ("fetch", "gh() { return 1; }", "LiteLLM revision lookup failed"),
        ("fetch", "gh() { printf '%040d' 1; }; curl() { return 1; }", "LiteLLM download failed"),
        (
            "review",
            """
            git() { if [[ $1 == diff ]]; then return 1; fi; return 0; }
            gh() { if [[ $2 == list ]]; then return 0; fi; return 1; }
            """,
            "Catalog branch pushed but PR creation failed",
        ),
    ],
)
def test_review_workflow_reports_failure(
    tmp_path: Path, step: str, stubs: str, message: str
) -> None:
    workflow = yaml.safe_load((ROOT / ".github/workflows/model-catalog.yml").read_text())
    steps = workflow["jobs"]["review-upstream"]["steps"]
    script = next(item["run"] for item in steps if item.get("id") == step)
    result = subprocess.run(
        ["/bin/bash", "-c", stubs + "\n" + script],
        cwd=tmp_path,
        env={
            "PATH": str(tmp_path),
            "GITHUB_OUTPUT": "outputs",
            "RUNNER_TEMP": ".",
            "GITHUB_STEP_SUMMARY": "summary",
        },
        text=True,
        capture_output=True,
    )
    assert result.returncode != 0
    assert f"::error::{message}" in result.stdout
    if step == "fetch":
        assert (tmp_path / "outputs").read_text() == "fetched=false\n"
    else:
        assert "automation/litellm-catalog-review" in (tmp_path / "summary").read_text()


@pytest.mark.parametrize(
    "payload",
    [
        "{}",
        '{"example":{"litellm_provider":"other"}}',
        '{"example":{},"example":{"litellm_provider":"openai","input_cost_per_token":3e-6}}',
        '{"example":{"litellm_provider":"openai","input_cost_per_token":1,"input_cost_per_token":2}}',
        '{"example":{"litellm_provider":"openai","input_cost_per_token":"private-marker"}}',
        '{"example":{"litellm_provider":"openai","max_input_tokens":true}}',
        '{"example":{"litellm_provider":"openai","mode":{"value":"private-marker"}}}',
        '{"example":{"litellm_provider":"openai","input_cost_per_token":NaN}}',
        '{"example":{"litellm_provider":"openai","input_cost_per_token":1e999}}',
        '{"example":{"litellm_provider":"openai","input_cost_per_token":2,"deprecation_date":"private-marker"}}',
    ],
)
def test_invalid_review_input_preserves_all_outputs(tmp_path: Path, payload: str) -> None:
    root = make_tree(tmp_path)
    source = tmp_path / "upstream.json"
    source.write_text(payload, encoding="utf-8")
    directory = root / "model-catalog"
    report = directory / "upstream-review.json"
    previous = {
        path: path.read_bytes()
        for path in [directory / "catalog.json", report, root / "config/litellm.yaml"]
    }
    for strict in (True, False):
        result = run_refresh(root, source, require_map=strict)
        assert result.returncode == int(strict)
        assert "keeping last known catalog" in result.stdout
        assert "private-marker" not in result.stdout + result.stderr
        for path, content in previous.items():
            assert path.read_bytes() == content

    audit = subprocess.run(
        [
            sys.executable,
            str(directory / "audit_upstream.py"),
            "--map",
            str(source),
            "--catalog",
            str(directory / "catalog.json"),
            "--output",
            str(report),
            "--commit",
            "a" * 40,
        ],
        text=True,
        capture_output=True,
    )
    assert audit.returncode != 0
    assert "private-marker" not in audit.stdout + audit.stderr
    assert report.read_bytes() == previous[report]


if __name__ == "__main__":
    raise SystemExit(pytest.main(["-c", "/dev/null", "-p", "no:cacheprovider", __file__, "-v"]))
