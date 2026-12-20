from __future__ import annotations

import json
from pathlib import Path
from typing import Literal

from pydantic import BaseModel, ConfigDict, Field, field_validator, model_validator


class ContractModel(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True, populate_by_name=True)


class SourceAnchor(ContractModel):
    path: str
    marker: str

    @field_validator("path")
    @classmethod
    def relative_source_path(cls, value: str) -> str:
        path = Path(value)
        if path.is_absolute() or ".." in path.parts:
            raise ValueError("source anchor must be a repository-relative path")
        return value


PathRole = Literal[
    "agent_execution",
    "control_adapter",
    "support_service",
    "state_owner",
    "preview_work_shell",
]


class ProductPath(ContractModel):
    id: str
    role: PathRole
    entrypoint: str
    execution_owner: str
    measured: bool


class ApiContract(ContractModel):
    service: str
    port: int = Field(gt=0, le=65535)
    graph_id: str


class ExecutionOwner(ContractModel):
    kind: str
    expected_executable: str


class InstallItem(ContractModel):
    kind: Literal["launcher", "configuration", "service", "image"]
    id: str
    required: bool = True
    runtime_reference: str | None = None

    @model_validator(mode="after")
    def exact_image_reference(self) -> InstallItem:
        if self.kind == "image":
            if self.runtime_reference is None or not self.runtime_reference.strip():
                raise ValueError("image install item requires an exact runtime reference")
        elif self.runtime_reference is not None:
            raise ValueError("only image install items may define a runtime reference")
        return self


class ExcludedOwner(ContractModel):
    id: str
    reason: str


class ImplementationContract(ContractModel):
    schema_id: Literal["decepticon.product-runtime-implementation/v1"] = Field(alias="schema")
    id: str
    source_commit: str = Field(pattern=r"^[0-9a-f]{40}$")
    compose_files: list[str]
    profiles: list[str]
    api: ApiContract
    execution_owner: ExecutionOwner
    paths: list[ProductPath]
    required_services: list[str]
    install_set: list[InstallItem]
    excluded_owners: list[ExcludedOwner]
    source_anchors: list[SourceAnchor]

    @field_validator("paths")
    @classmethod
    def unique_path_ids(cls, value: list[ProductPath]) -> list[ProductPath]:
        ids = [path.id for path in value]
        if len(ids) != len(set(ids)):
            raise ValueError("product path ids must be unique")
        return value

    @model_validator(mode="after")
    def complete_product_boundary(self) -> ImplementationContract:
        expected_paths = {
            "cli-start": "agent_execution",
            "cli-attach": "control_adapter",
            "service-serve": "control_adapter",
            "mcp-stdio": "control_adapter",
            "langgraph-api": "state_owner",
            "time-window-resumer": "support_service",
            "desktop-work-shell": "preview_work_shell",
            "quantum-preview": "preview_work_shell",
        }
        actual_paths = {path.id: path.role for path in self.paths}
        if actual_paths != expected_paths:
            raise ValueError("supported product paths are incomplete")
        if not self.required_services:
            raise ValueError("required service closure must not be empty")
        install_services = {
            item.id for item in self.install_set if item.kind == "service" and item.required
        }
        if install_services != set(self.required_services):
            raise ValueError("install service closure differs from required services")
        if self.id != "python-langgraph":
            return self
        expected_services = [
            "postgres",
            "litellm",
            "neo4j",
            "sandbox",
            "langgraph",
            "cli",
            "openshell-gateway-init",
            "openshell-public-web-image",
            "openshell-gateway",
            "skillogy",
            "time-window-resumer",
        ]
        if self.required_services != expected_services:
            raise ValueError("python-langgraph required service closure is incomplete")
        return self


class ScenarioTimings(ContractModel):
    stabilize_seconds: int = Field(ge=0)
    idle_seconds: int = Field(gt=0)
    sample_interval_ms: int = Field(gt=0, le=100)
    maximum_sample_gap_ms: int = Field(gt=0)


class TrialPolicy(ContractModel):
    warmups: Literal[1]
    baseline: Literal[5]
    host_noise_replacements: Literal[0]
    pairs: Literal[10]
    pair_order: Literal["alternating"]


class ExpectedWork(ContractModel):
    bash_calls: Literal[1]
    questions: Literal[1]
    resumes: Literal[1]
    artifact_text: str
    final_text: str


class ScenarioContract(ContractModel):
    schema_id: Literal["decepticon.product-runtime-scenario/v1"] = Field(alias="schema")
    id: str
    phases: list[
        Literal[
            "startup",
            "idle",
            "existing_data_read",
            "representative_task",
            "interrupt_resume",
            "mcp_resumer_smoke",
            "shutdown",
        ]
    ]
    timings: ScenarioTimings
    trials: TrialPolicy
    expected: ExpectedWork
    replay_live_fallback: Literal[False]

    @model_validator(mode="after")
    def complete_ordered_workload(self) -> ScenarioContract:
        expected = [
            "startup",
            "idle",
            "existing_data_read",
            "representative_task",
            "interrupt_resume",
            "mcp_resumer_smoke",
            "shutdown",
        ]
        if self.phases != expected:
            raise ValueError("scenario must contain the complete ordered phase list")
        return self


def _load_json(path: Path) -> object:
    return json.loads(path.read_text(encoding="utf-8"))


def load_implementation(path: Path) -> ImplementationContract:
    return ImplementationContract.model_validate(_load_json(path))


def load_scenario(path: Path) -> ScenarioContract:
    return ScenarioContract.model_validate(_load_json(path))


def validate_source_anchors(contract: ImplementationContract, source_root: Path) -> int:
    root = source_root.resolve(strict=True)
    for anchor in contract.source_anchors:
        target = (root / anchor.path).resolve(strict=True)
        if not target.is_relative_to(root):
            raise ValueError(f"source anchor escapes repository: {anchor.path}")
        if anchor.marker not in target.read_text(encoding="utf-8"):
            raise ValueError(f"source marker missing: {anchor.path}: {anchor.marker}")
    return len(contract.source_anchors)
