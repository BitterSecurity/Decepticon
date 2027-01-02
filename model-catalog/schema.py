"""Validate model catalog and overlay inputs independently of rendering."""

from __future__ import annotations

import math
import re
from typing import Literal

from pydantic import BaseModel, ConfigDict, Field, JsonValue, model_validator


class CatalogError(ValueError):
    def __init__(self, detail: str) -> None:
        self.detail = detail
        super().__init__(detail)


def require(condition: bool, detail: str) -> None:
    if not condition:
        raise CatalogError(detail)


class Document(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)


class UpstreamLock(Document):
    repository: Literal["https://github.com/BitterSecurity/Decepticon.git"]
    commit: str = Field(pattern=r"^[0-9a-f]{40}$")
    sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    path: Literal["model-catalog/catalog.json"]


class Presentation(Document):
    id: str
    label: str
    provider: str
    reasoningEfforts: list[Literal["none", "low", "medium", "high", "xhigh", "max"]] = []


class PublicModel(Document):
    id: str
    params: dict[str, JsonValue]
    info: dict[str, JsonValue]
    ui: Presentation | None = None

    @model_validator(mode="after")
    def public_only(self) -> PublicModel:
        forbidden = ("auth/", "subscription/", "admin/", "runyour/")
        require(not self.id.startswith(forbidden), "Private route in public catalog")
        require(
            self.params.keys()
            <= {
                "model",
                "api_base",
                "max_tokens",
                "extra_headers",
                "additional_drop_params",
                "allowed_openai_params",
            },
            "Unknown routing parameter",
        )
        require(isinstance(self.params.get("model"), str), "Missing upstream model")
        require(not str(self.params["model"]).startswith(forbidden), "Private upstream")
        require(self.ui is None or self.ui.id == self.id, "UI identity mismatch")
        require(
            re.fullmatch(r"[A-Za-z0-9_.-]+/[^\s]+", self.id) is not None, "Invalid model identity"
        )
        require(
            self.info.keys()
            <= {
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
                "max_input_tokens",
                "max_output_tokens",
                "mode",
                "output_cost_per_token",
                "output_cost_per_token_above_100k_tokens",
                "output_cost_per_token_above_200k_tokens",
                "output_cost_per_token_above_200k_tokens_priority",
                "output_cost_per_token_above_256k_tokens",
                "output_cost_per_token_above_272k_tokens",
                "output_cost_per_token_batches",
                "output_cost_per_token_flex",
                "output_cost_per_token_priority",
                "pricing_checked_at",
                "pricing_next_cache_read_input_token_cost",
                "pricing_next_effective_at",
                "pricing_next_input_cost_per_token",
                "pricing_next_output_cost_per_token",
                "pricing_note",
                "pricing_promotion",
                "pricing_reference_model",
                "pricing_regular_cache_read_input_token_cost",
                "pricing_regular_input_cost_per_token",
                "pricing_regular_output_cost_per_token",
                "pricing_source",
                "pricing_status",
                "pricing_valid_until",
                "pricing_zero_reason",
                "supports_function_calling",
                "supports_prompt_caching",
                "supports_reasoning",
                "supports_xhigh_reasoning_effort",
            },
            "Unknown capability",
        )
        require(
            all(isinstance(v, (str, int, float, bool)) for v in self.info.values()),
            "Invalid capability value",
        )
        for name, value in self.info.items():
            if "cost" in name:
                require(
                    isinstance(value, (int, float))
                    and not isinstance(value, bool)
                    and math.isfinite(value)
                    and value >= 0,
                    f"Invalid numeric token cost: {self.id} {name}",
                )
        base = self.params.get("api_base")
        require(
            base is None
            or (
                isinstance(base, str)
                and base.startswith(("https://", "os.environ/"))
                and not any(c.isspace() for c in base)
            ),
            "Invalid public API base",
        )
        headers = self.params.get("extra_headers", {})
        require(
            isinstance(headers, dict) and headers.keys() <= {"User-Agent"},
            "Credential headers belong in overlays",
        )
        for name in ("additional_drop_params", "allowed_openai_params"):
            values = self.params.get(name, [])
            require(
                isinstance(values, list) and all(isinstance(v, str) for v in values),
                "Invalid parameter list",
            )
        return self


class Catalog(Document):
    schema_version: Literal[1]
    models: list[PublicModel]

    @model_validator(mode="after")
    def unique_models(self) -> Catalog:
        require(len({m.id for m in self.models}) == len(self.models), "Duplicate model")
        return self


class RouteSelection(Document):
    id: str | None = None
    patch: dict[str, JsonValue] = {}
    private: dict[str, JsonValue] | None = None


class Output(Document):
    providers: dict[str, dict[str, JsonValue]]
    exclude: list[str]
    routes: list[RouteSelection]
    settings: dict[str, JsonValue]
    format: Literal["yaml", "optional"]


class Picker(Document):
    path: str
    models: list[RouteSelection]
    exclude: list[str]


class Cli(Document):
    path: str
    groups: dict[str, list[str]]
    exclude: list[str] = Field(default_factory=list)


class Overlay(Document):
    product: Literal["oss", "saas"]
    outputs: dict[str, Output]
    ui: Picker | None = None
    cli: Cli | None = None
