#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.12"
# dependencies = ["pydantic==2.12.3", "PyYAML==6.0.3", "typer==0.20.0", "pytest==8.4.2"]
# ///
# How to run: uv run model-catalog/test_catalog.py
"""Offline CLI scenarios. Synthetic models never contact a provider."""

from __future__ import annotations

import copy
import hashlib
import json
import os
import shutil
import subprocess
import sys
from datetime import date
from pathlib import Path

import pytest
import yaml
from audit_upstream import build_report
from generate import Catalog, Overlay
from pydantic import ValidationError

ROOT = Path(__file__).resolve().parents[1]


def test_generator_preserves_catalog_and_overlay_imports() -> None:
    import schema

    assert Catalog is schema.Catalog
    assert Overlay is schema.Overlay


def test_legacy_overlay_omits_cli_exclusions() -> None:
    # v2.2.2 stored only path and groups in this section.
    cli = {"path": "example", "groups": {}}
    overlay = Overlay.model_validate({"product": "oss", "outputs": {}, "cli": cli})
    assert overlay.cli is not None
    assert overlay.cli.exclude == []
    assert "exclude" not in cli


def test_costs_are_numeric_and_upstream_review_does_not_confuse_resellers() -> None:
    catalog = json.loads((ROOT / "model-catalog/catalog.json").read_text())
    for model in catalog["models"]:
        for key, value in model["info"].items():
            if "cost" in key:
                assert isinstance(value, (int, float)) and not isinstance(value, bool)
    invalid = copy.deepcopy(catalog)
    invalid["models"][0]["info"]["input_cost_per_token"] = "1e-6"
    with pytest.raises(ValidationError, match="Invalid numeric token cost"):
        Catalog.model_validate(invalid)
    report = build_report(
        {
            "models": [
                {"id": "groq/example", "info": {"input_cost_per_token": 1e-6}},
                {"id": "openai/example", "info": {"input_cost_per_token": 1e-6}},
            ]
        },
        {
            "groq/example": {"litellm_provider": "openai", "input_cost_per_token": 2e-6},
            "example": {"litellm_provider": "openai", "input_cost_per_token": 2e-6},
        },
    )
    assert "groq/example" not in report["records"]
    assert report["records"]["openai/example"]["review_differences"]["input_cost_per_token"] == {
        "catalog": 1e-6,
        "upstream": 2e-6,
    }


def test_upstream_review_ignores_unrelated_map_revisions(tmp_path: Path) -> None:
    catalog = tmp_path / "catalog.json"
    upstream = tmp_path / "map.json"
    output = tmp_path / "review.json"
    catalog.write_text(
        json.dumps({"models": [{"id": "openai/example", "info": {"input_cost_per_token": 1e-6}}]})
    )
    first = {
        "example": {"litellm_provider": "openai", "input_cost_per_token": 1e-6},
        "other": {"litellm_provider": "other", "input_cost_per_token": 2e-6},
    }

    def run(commit: str, entries: dict) -> bytes:
        upstream.write_text(json.dumps(entries))
        subprocess.run(
            [
                sys.executable,
                str(ROOT / "model-catalog/audit_upstream.py"),
                "--map",
                str(upstream),
                "--commit",
                commit,
                "--catalog",
                str(catalog),
                "--output",
                str(output),
            ],
            check=True,
            capture_output=True,
        )
        return output.read_bytes()

    original = run("a" * 40, first)
    unrelated = copy.deepcopy(first)
    unrelated["other"]["input_cost_per_token"] = 3e-6
    assert run("b" * 40, unrelated) == original
    changed = copy.deepcopy(unrelated)
    changed["example"]["input_cost_per_token"] = 4e-6
    assert run("c" * 40, changed) != original
    assert json.loads(output.read_text())["upstream_source"]["commit"] == "c" * 40


def test_upstream_deprecation_becomes_actionable_on_its_due_date() -> None:
    catalog = {
        "models": [
            {"id": "openai/retired", "info": {}},
            {"id": "openai/future", "info": {}},
            {"id": "groq/reseller", "info": {}},
        ]
    }
    upstream = {
        "retired": {"litellm_provider": "openai", "deprecation_date": "2026-12-11"},
        "future": {"litellm_provider": "openai", "deprecation_date": "2027-01-01"},
        "groq/reseller": {"litellm_provider": "openai", "deprecation_date": "2020-01-01"},
    }
    before = build_report(catalog, upstream, as_of=date(2026, 12, 10))
    due = build_report(catalog, upstream, as_of=date(2026, 12, 11))
    assert before["past_due_deprecations"] == {}
    assert build_report(catalog, upstream, as_of=date(2026, 11, 10))["upcoming_deprecations"] == {}
    assert build_report(catalog, upstream, as_of=date(2026, 11, 11))["upcoming_deprecations"] == {
        "openai/retired": "2026-12-11"
    }
    assert before["upcoming_deprecations"] == {
        "openai/retired": "2026-12-11",
        "openai/future": "2027-01-01",
    }
    assert due["past_due_deprecations"] == {"openai/retired": "2026-12-11"}
    assert due["upcoming_deprecations"] == {"openai/future": "2027-01-01"}
    assert "groq/reseller" not in due["records"]
    assert build_report(catalog, upstream, as_of=date(2027, 1, 1))["past_due_deprecations"] == {
        "openai/retired": "2026-12-11",
        "openai/future": "2027-01-01",
    }
    assert build_report(catalog, upstream, as_of=date(2027, 1, 1))["upcoming_deprecations"] == {}
    upstream["retired"]["deprecation_date"] = "not-a-date"
    with pytest.raises(ValueError, match="Invalid deprecation date for openai/retired"):
        build_report(catalog, upstream, as_of=date(2026, 12, 11))


def test_upstream_review_changes_before_and_on_due_day_without_a_new_map(tmp_path: Path) -> None:
    catalog = tmp_path / "catalog.json"
    upstream = tmp_path / "map.json"
    output = tmp_path / "review.json"
    catalog.write_text(json.dumps({"models": [{"id": "openai/retired", "info": {}}]}))
    upstream.write_text(
        json.dumps({"retired": {"litellm_provider": "openai", "deprecation_date": "2026-12-11"}})
    )

    def run(as_of: str) -> bytes:
        subprocess.run(
            [
                sys.executable,
                str(ROOT / "model-catalog/audit_upstream.py"),
                "--map",
                str(upstream),
                "--commit",
                "a" * 40,
                "--as-of",
                as_of,
                "--catalog",
                str(catalog),
                "--output",
                str(output),
            ],
            check=True,
            capture_output=True,
        )
        return output.read_bytes()

    before = run("2026-11-10")
    advance = run("2026-11-11")
    due = run("2026-12-11")
    assert before != advance != due
    assert json.loads(advance)["upcoming_deprecations"] == {"openai/retired": "2026-12-11"}
    assert json.loads(due)["past_due_deprecations"] == {"openai/retired": "2026-12-11"}
    assert run("2026-12-12") == due


def test_new_public_models_are_optional_until_proxy_qualified() -> None:
    catalog = json.loads((ROOT / "model-catalog/catalog.json").read_text())
    models = {model["id"]: model for model in catalog["models"]}
    active = {
        row["model_name"]
        for row in yaml.safe_load((ROOT / "config/litellm.yaml").read_text())["model_list"]
    }
    optional = {
        row["model_name"]
        for row in json.loads((ROOT / "config/litellm_prod_catalog.json").read_text())["routes"]
    }
    for identity in (
        "openai/gpt-6.2-sol",
        "openai/gpt-6.2-astra",
        "openai/gpt-6.3-astra",
        "anthropic/claude-opus-5-6",
        "anthropic/claude-sonnet-5-6",
        "anthropic/claude-fable-5-2",
        "mistral/mistral-5-flash",
        "mistral/mistral-5-nano",
        "gemini/gemini-4-neon",
        "gemini/gemini-helium",
    ):
        assert identity in models and identity in optional and identity not in active
    assert "gemini/gemini-4-carbon" in active
    assert "gemini/gemini-4-argon" in optional
    assert "gemini/gemini-4-argon" not in active
    assert models["gemini/gemini-4-argon"]["info"]["input_cost_per_token"] == 4e-6


def test_terra_is_a_responses_model_with_public_prices_and_reasoning() -> None:
    catalog = json.loads((ROOT / "model-catalog/catalog.json").read_text())
    terra = next(m for m in catalog["models"] if m["id"] == "openai/gpt-6.1-terra")
    assert terra["info"]["mode"] == "responses"
    assert terra["info"]["input_cost_per_token"] == 0.000001
    assert terra["info"]["output_cost_per_token"] == 0.000005
    assert terra["info"]["cache_read_input_token_cost"] == 0.00000005
    assert terra["info"]["max_input_tokens"] == 922000
    assert terra["ui"]["reasoningEfforts"] == ["none", "low", "medium", "high", "xhigh", "max"]
    routes = yaml.safe_load((ROOT / "config/litellm.yaml").read_text())["model_list"]
    route = next(r for r in routes if r["model_name"] == terra["id"])
    assert route["model_info"]["mode"] == "responses"
    assert "temperature" in route["litellm_params"]["additional_drop_params"]


def test_minimax_region_is_optional_for_native_routes_only() -> None:
    routes = yaml.safe_load((ROOT / "config/litellm.yaml").read_text())["model_list"]
    routes += json.loads((ROOT / "config/litellm_prod_catalog.json").read_text())["routes"]
    native = [r for r in routes if r["model_name"].startswith("minimax/")]
    plans = [r for r in routes if r["model_name"].startswith("minimax_plan/")]
    assert len(native) == 5
    assert len(plans) == 2
    for route in native:
        params = route["litellm_params"]
        assert params["model"] == route["model_name"]
        assert params["api_key"] == "os.environ/MINIMAX_API_KEY"
        assert "api_base" not in params
    for route in plans:
        params = route["litellm_params"]
        assert params["model"].startswith("openai/")
        assert params["api_base"] == "https://api.minimax.io/v1"


def test_zai_routes_drop_only_the_unsupported_completion_cap() -> None:
    routes = json.loads((ROOT / "config/litellm_prod_catalog.json").read_text())["routes"]
    zai = [route for route in routes if route["model_name"].startswith("zai/")]
    assert len(zai) == 6
    for route in zai:
        assert route["litellm_params"]["additional_drop_params"] == ["max_completion_tokens"]


def test_opencode_go_budget_prices_cover_published_conditional_rates() -> None:
    """LiteLLM spend tags use these static prices to enforce USD budgets."""
    catalog = json.loads((ROOT / "model-catalog/catalog.json").read_text())
    routes = yaml.safe_load((ROOT / "config/litellm.yaml").read_text())["model_list"]
    # OpenCode's Go model API published these maximum USD/1M token rates on
    # 2026-12-05: DeepSeek's weekday multiplier and MiniMax's long context.
    maxima = {
        "opencode_go/deepseek-v4.1-flash": (0.30, 1.20, 0.006),
        "opencode_go/minimax-m3": (0.60, 2.40, 0.12),
    }
    fields = (
        "input_cost_per_token",
        "output_cost_per_token",
        "cache_read_input_token_cost",
    )
    for identity, rates_per_million in maxima.items():
        source = next(model["info"] for model in catalog["models"] if model["id"] == identity)
        generated = next(row["model_info"] for row in routes if row["model_name"] == identity)
        for field, rate in zip(fields, rates_per_million, strict=True):
            expected = rate / 1_000_000
            assert source[field] == pytest.approx(expected)
            assert generated[field] == pytest.approx(expected)


def test_embedding_routes_remain_available_but_not_in_agent_picker(tmp_path: Path) -> None:
    shutil.copytree(ROOT / "model-catalog", tmp_path / "model-catalog")
    subprocess.run(
        [sys.executable, str(tmp_path / "model-catalog/generate.py")],
        check=True,
        capture_output=True,
    )
    picker = (tmp_path / "clients/tui/src/commands/currentProdModels.ts").read_text()
    routes = json.loads((tmp_path / "config/litellm_prod_catalog.json").read_text())["routes"]
    routes += yaml.safe_load((tmp_path / "config/litellm.yaml").read_text())["model_list"]
    available = {row["model_name"] for row in routes}
    # Responses API models are agent models too, despite mode != "chat".
    assert "openai/gpt-6.1-sol" in picker
    for identity in (
        "openai/text-embedding-3-small",
        "gemini/gemini-embedding-001",
        "voyage/voyage-3",
    ):
        assert identity not in picker
        assert identity in available


def test_retired_direct_openai_route_is_not_served_or_offered() -> None:
    historical = json.loads((ROOT / "model-catalog/catalog.json").read_text())
    assert any(model["id"] == "openai/gpt-5-nano" for model in historical["models"])
    config = yaml.safe_load((ROOT / "config/litellm.yaml").read_text())
    active = {row["model_name"] for row in config["model_list"]}
    optional = {
        row["model_name"]
        for row in json.loads((ROOT / "config/litellm_prod_catalog.json").read_text())["routes"]
    }
    assert "openai/gpt-5-nano" not in active | optional
    assert "openai/gpt-6-luna" in active
    assert {"openai/gpt-5.4": ["openai/gpt-6-luna"]} in config["router_settings"]["fallbacks"]
    for path in (
        "clients/tui/src/commands/currentProdModels.ts",
        "clients/tui/src/commands/configuredModelRoutes.ts",
        "clients/tui/src/commands/model.ts",
    ):
        assert "openai/gpt-5-nano" not in (ROOT / path).read_text()


def test_cerebras_current_shared_model_replaces_retired_default() -> None:
    catalog = json.loads((ROOT / "model-catalog/catalog.json").read_text())
    current = next(m for m in catalog["models"] if m["id"] == "cerebras/gpt-oss-120b")
    assert current["info"]["input_cost_per_token"] == 0.35 / 1_000_000
    assert current["info"]["output_cost_per_token"] == 0.75 / 1_000_000
    config = yaml.safe_load((ROOT / "config/litellm.yaml").read_text())
    active = {row["model_name"]: row for row in config["model_list"]}
    optional = {
        row["model_name"]
        for row in json.loads((ROOT / "config/litellm_prod_catalog.json").read_text())["routes"]
    }
    assert "cerebras/llama3.1-8b" not in set(active) | optional
    assert "cerebras/gpt-oss-120b" in active and "cerebras/gpt-oss-120b" not in optional
    assert active["cerebras/gpt-oss-120b"]["litellm_params"]["api_key"] == (
        "os.environ/CEREBRAS_API_KEY"
    )
    assert (
        "cerebras/llama3.1-8b"
        not in (ROOT / "clients/tui/src/commands/currentProdModels.ts").read_text()
    )
    for path in (
        "clients/launcher/internal/config/role_model_catalog.json",
        "runtime/quantum-agent/role_model_catalog.json",
    ):
        roles = json.loads((ROOT / path).read_text())["methods"]["cerebras_api"]["models"]
        assert set(roles.values()) == {"cerebras/gpt-oss-120b"}


def test_mimo_routes_use_inference_host_and_preserve_model_ids(tmp_path: Path) -> None:
    shutil.copytree(ROOT / "model-catalog", tmp_path / "model-catalog")
    subprocess.run(
        [sys.executable, str(tmp_path / "model-catalog/generate.py")],
        check=True,
        capture_output=True,
    )
    rows = yaml.safe_load((tmp_path / "config/litellm.yaml").read_text())["model_list"]
    for slug in ("mimo-vl", "mimo-rl", "mimo-7b"):
        route = next(row for row in rows if row["model_name"] == f"openai/{slug}")
        assert route["litellm_params"]["api_base"] == "https://api.xiaomimimo.com/v1"
        assert route["litellm_params"]["model"] == f"openai/{slug}"
        assert route["litellm_params"]["api_key"] == "os.environ/XIAOMI_MIMO_API_KEY"


def test_new_model_propagates_without_editing_product_inventory(tmp_path: Path) -> None:
    # Given: the real catalog, generator and unchanged product policy.
    shutil.copytree(ROOT / "model-catalog", tmp_path / "model-catalog")
    catalog_path = tmp_path / "model-catalog/catalog.json"
    catalog = json.loads(catalog_path.read_text())
    original = copy.deepcopy(catalog)
    prototype = next(m for m in catalog["models"] if m["id"] == "openai/gpt-6.1-sol")
    candidate = copy.deepcopy(prototype)
    candidate["id"] = "openai/catalog-fixture-only"
    candidate["params"]["model"] = candidate["id"]
    candidate["ui"]["id"] = candidate["id"]
    candidate["ui"]["label"] = "Catalog fixture only"
    unknown = copy.deepcopy(candidate)
    unknown["id"] = "unadmitted/catalog-fixture-only"
    unknown["params"]["model"] = unknown["id"]
    unknown["ui"]["id"] = unknown["id"]
    unknown["ui"]["provider"] = "unadmitted"
    catalog["models"].extend([candidate, unknown])
    catalog_path.write_text(json.dumps(catalog))
    lock_path = tmp_path / "model-catalog/upstream.lock.json"
    if lock_path.exists():
        lock = json.loads(lock_path.read_text())
        lock["sha256"] = hashlib.sha256(catalog_path.read_bytes()).hexdigest()
        lock_path.write_text(json.dumps(lock))
    policy_before = (tmp_path / "model-catalog/overlay.json").read_bytes()
    # When: the real generation CLI consumes one edited public data file.
    result = subprocess.run(
        [sys.executable, str(tmp_path / "model-catalog/generate.py")],
        capture_output=True,
        text=True,
    )
    # Then: admitted provider routes appear; unknown providers remain disabled.
    assert result.returncode == 0, result.stderr
    policy = json.loads(policy_before)
    for path, output in policy["outputs"].items():
        rendered = yaml.safe_load((tmp_path / path).read_text())
        names = [r["model_name"] for r in rendered.get("model_list", rendered.get("routes"))]
        assert candidate["id"] in names
        assert unknown["id"] not in names
        if policy["product"] == "saas":
            rows = rendered["model_list"]
            new_route = next(r for r in rows if r["model_name"] == candidate["id"])
            assert (
                new_route["litellm_params"]["api_key"] == output["providers"]["openai"]["api_key"]
            )
    if "ui" in policy:
        picker = (tmp_path / policy["ui"]["path"]).read_text()
        assert candidate["id"] in picker
        assert unknown["id"] not in picker
        assert '"creditEligible": false' in picker.split("Catalog fixture only", 1)[1]
    assert (tmp_path / "model-catalog/overlay.json").read_bytes() == policy_before
    assert len(catalog["models"]) == len(original["models"]) + 2
    if evidence_dir := os.environ.get("CATALOG_EVIDENCE_DIR"):
        evidence = Path(evidence_dir) / "fixture"
        paths = [*policy["outputs"], "model-catalog/catalog.json", "model-catalog/overlay.json"]
        if "ui" in policy:
            paths.append(policy["ui"]["path"])
        for name in paths:
            destination = evidence / name
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(tmp_path / name, destination)


def test_check_detects_generated_drift(tmp_path: Path) -> None:
    # Given: freshly generated outputs, then an accidental manual edit.
    shutil.copytree(ROOT / "model-catalog", tmp_path / "model-catalog")
    script = str(tmp_path / "model-catalog/generate.py")
    subprocess.run([sys.executable, script], check=True, capture_output=True)
    policy = json.loads((tmp_path / "model-catalog/overlay.json").read_text())
    output = tmp_path / next(iter(policy["outputs"]))
    output.write_text(output.read_text() + "\n# drift\n")
    # When: CI runs the actual drift command.
    result = subprocess.run([sys.executable, script, "--check"], capture_output=True, text=True)
    # Then: the command fails and identifies generated drift.
    assert result.returncode != 0
    assert "Generated drift" in result.stderr


@pytest.mark.parametrize("identity", ["auth/private", "subscription/private", "runyour/private"])
def test_private_catalog_identity_rejected(identity: str) -> None:
    # Given: private identity inserted into an otherwise valid catalog record.
    data = json.loads((ROOT / "model-catalog/catalog.json").read_text())
    data["models"][0]["id"] = identity
    # When / Then: boundary parsing fails before generation.
    with pytest.raises(ValidationError, match="Private route"):
        Catalog.model_validate(data)


def test_duplicate_identity_rejected() -> None:
    # Given: a duplicate record in public data.
    data = json.loads((ROOT / "model-catalog/catalog.json").read_text())
    data["models"].append(data["models"][0])
    # When / Then: boundary parsing rejects ambiguous routes.
    with pytest.raises(ValidationError, match="Duplicate model"):
        Catalog.model_validate(data)


def test_tampered_pinned_snapshot_fails_before_generation(tmp_path: Path) -> None:
    # Given: an isolated consumer fixture with a valid data hash (no remote claim).
    shutil.copytree(ROOT / "model-catalog", tmp_path / "model-catalog")
    policy_path = tmp_path / "model-catalog/overlay.json"
    policy = json.loads(policy_path.read_text())
    policy["product"] = "saas"
    policy_path.write_text(json.dumps(policy))
    catalog_path = tmp_path / "model-catalog/catalog.json"
    lock = {
        "repository": "https://github.com/BitterSecurity/Decepticon.git",
        "commit": "0" * 40,
        "sha256": hashlib.sha256(catalog_path.read_bytes()).hexdigest(),
        "path": "model-catalog/catalog.json",
    }
    (tmp_path / "model-catalog/upstream.lock.json").write_text(json.dumps(lock))
    catalog_path.write_text(catalog_path.read_text() + "\n")
    # When: the actual CLI sees data whose bytes differ from the recorded pin.
    result = subprocess.run(
        [sys.executable, str(tmp_path / "model-catalog/generate.py")],
        capture_output=True,
        text=True,
    )
    # Then: generation fails closed, without writing route outputs.
    assert result.returncode != 0
    assert "Pinned catalog hash mismatch" in result.stderr
    assert all(not (tmp_path / path).exists() for path in policy["outputs"])


if __name__ == "__main__":
    raise SystemExit(pytest.main(["-c", "/dev/null", "-p", "no:cacheprovider", __file__, "-v"]))
