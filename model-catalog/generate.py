#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.12"
# dependencies = ["pydantic==2.12.3", "PyYAML==6.0.3", "typer==0.20.0"]
# ///
# How to run: install uv, then uv run model-catalog/generate.py [--check]
"""Render reviewed public data with local product policy; never fetch at runtime."""

from __future__ import annotations

import copy
import hashlib
import json
from pathlib import Path

import typer
import yaml
from pydantic import JsonValue
from schema import Catalog as Catalog
from schema import CatalogError as CatalogError
from schema import Cli as Cli
from schema import Document as Document
from schema import Output as Output
from schema import Overlay as Overlay
from schema import Picker as Picker
from schema import Presentation as Presentation
from schema import PublicModel as PublicModel
from schema import RouteSelection as RouteSelection
from schema import UpstreamLock as UpstreamLock
from schema import require as require


class RouteDumper(yaml.SafeDumper):
    def increase_indent(self, flow: bool = False, indentless: bool = False) -> None:
        return super().increase_indent(flow, False)


def merge(base: dict[str, JsonValue], patch: dict[str, JsonValue]) -> dict[str, JsonValue]:
    """Apply a local JSON merge patch (null removes a field)."""
    result = copy.deepcopy(base)
    for key, value in patch.items():
        previous = result.get(key)
        if value is None:
            result.pop(key, None)
        elif isinstance(value, dict) and isinstance(previous, dict):
            result[key] = merge(previous, value)
        else:
            result[key] = value
    return result


def route(model: PublicModel, output: Output) -> dict[str, JsonValue]:
    params = merge(model.params, output.providers[model.id.split("/")[0]])
    result: dict[str, JsonValue] = {"model_name": model.id, "litellm_params": params}
    if model.info:
        result["model_info"] = model.info
    return result


def render_routes(catalog: Catalog, output: Output) -> list[dict[str, JsonValue]]:
    models = {m.id: m for m in catalog.models}
    rows = []
    selected = set()
    for selection in output.routes:
        if selection.private is not None:
            rows.append(selection.private)
        else:
            assert selection.id is not None
            rows.append(merge(route(models[selection.id], output), selection.patch))
            selected.add(selection.id)
    for model in catalog.models:
        if (
            model.id not in selected
            and model.id not in output.exclude
            and model.id.split("/")[0] in output.providers
        ):
            rows.append(route(model, output))
    return rows


def render_picker(catalog: Catalog, overlay: Overlay) -> str:
    assert overlay.ui is not None
    models = {m.id: m for m in catalog.models}
    rows = []
    selected = set()
    for selection in overlay.ui.models:
        assert selection.id is not None
        ui = models[selection.id].ui
        assert ui is not None
        rows.append(merge(ui.model_dump(exclude_unset=True), selection.patch))
        selected.add(selection.id)
    providers = {models[n].ui.provider for n in selected if models[n].ui is not None}
    routed = {
        r["model_name"]
        for output in overlay.outputs.values()
        for r in render_routes(catalog, output)
    }
    for model in catalog.models:
        if (
            model.ui is not None
            and model.ui.provider in providers
            and model.id in routed
            and model.id not in selected
            and model.id not in overlay.ui.exclude
        ):
            rows.append(
                {
                    **model.ui.model_dump(exclude_unset=True),
                    "note": model.ui.label,
                    "creditEligible": False,
                }
            )
    return (
        '// Generated; edit model-catalog/catalog.json and overlay.json.\nimport type { SelectableModel } from "./models";\nexport const PUBLIC_MODELS = '
        + json.dumps(rows, indent=2)
        + " as const satisfies readonly SelectableModel[];\n"
    )


def generate(root: Path, check: bool = False) -> None:
    catalog = Catalog.model_validate_json((root / "model-catalog/catalog.json").read_text())
    overlay = Overlay.model_validate_json((root / "model-catalog/overlay.json").read_text())
    lock_path = root / "model-catalog/upstream.lock.json"
    if overlay.product == "saas":
        lock = UpstreamLock.model_validate_json(lock_path.read_text())
        require(
            lock.sha256
            == hashlib.sha256((root / "model-catalog/catalog.json").read_bytes()).hexdigest(),
            "Pinned catalog hash mismatch",
        )
    outputs: dict[str, str] = {}
    for path, output in overlay.outputs.items():
        rows = render_routes(catalog, output)
        match output.format:
            case "optional":
                outputs[path] = (
                    json.dumps(
                        {
                            "source": "model-catalog/catalog.json + overlay.json (generated)",
                            "routes": rows,
                        },
                        indent=2,
                    )
                    + "\n"
                )
            case "yaml":
                outputs[path] = (
                    "# Generated by model-catalog/generate.py; edit catalog/overlay sources.\n"
                    + yaml.dump(
                        {"model_list": rows, **output.settings},
                        Dumper=RouteDumper,
                        sort_keys=False,
                        allow_unicode=True,
                    )
                )
    if overlay.ui is not None:
        outputs[overlay.ui.path] = render_picker(catalog, overlay)
    if overlay.cli is not None:
        non_chat = {model.id for model in catalog.models if model.info.get("mode") == "embedding"}
        groups = {
            label: [name for name in names if name not in non_chat]
            for label, names in copy.deepcopy(overlay.cli.groups).items()
        }
        present = {name for names in groups.values() for name in names}
        for model in catalog.models:
            if (
                model.id not in present
                and model.id not in non_chat
                and model.id not in overlay.cli.exclude
                and "*" not in model.id
                and any(
                    model.id.split("/")[0] in output.providers
                    for output in overlay.outputs.values()
                )
            ):
                groups.setdefault("Shared catalog / " + model.id.split("/")[0], []).append(model.id)
        outputs[overlay.cli.path] = (
            "// Generated by model-catalog/generate.py.\nexport const CURRENT_PROD_MODELS: Record<string, string[]> = "
            + json.dumps(groups, indent=2)
            + ";\n"
        )
    if overlay.cli is not None and overlay.product == "oss":
        # Keep the terminal picker aligned with every route registered by the
        # static LiteLLM config and its credential-gated current catalog.
        requirements: dict[str, list[str]] = {}
        for output in overlay.outputs.values():
            for entry in render_routes(catalog, output):
                required = sorted(
                    {
                        value.removeprefix("os.environ/")
                        for value in entry["litellm_params"].values()
                        if isinstance(value, str) and value.startswith("os.environ/")
                    }
                )
                requirements[entry["model_name"]] = required
        outputs["clients/tui/src/commands/configuredModelRoutes.ts"] = (
            "// Generated by model-catalog/generate.py; contains env names, never secrets.\n"
            "export const CONFIGURED_MODEL_ROUTES: Record<string, readonly string[]> = "
            + json.dumps(dict(sorted(requirements.items())), indent=2)
            + ";\n"
        )
    for path, content in outputs.items():
        destination = root / path
        if check:
            require(destination.read_text() == content, f"Generated drift: {path}")
        else:
            destination.parent.mkdir(parents=True, exist_ok=True)
            destination.write_text(content)
    print(
        f"{overlay.product}: {len(catalog.models)} public models, {len(outputs)} outputs; "
        + ("clean" if check else "generated")
    )


def main(check: bool = False) -> None:
    generate(Path(__file__).resolve().parents[1], check)


if __name__ == "__main__":
    typer.run(main)
