from __future__ import annotations

from typing import Any

from benchmark.product_runtime.contracts import ImplementationContract, ScenarioContract
from benchmark.product_runtime.evidence import RunManifest


def schema_documents() -> dict[str, dict[str, Any]]:
    models = {
        "implementation.v1.schema.json": ImplementationContract,
        "scenario.v1.schema.json": ScenarioContract,
        "evidence.v1.schema.json": RunManifest,
    }
    documents: dict[str, dict[str, Any]] = {}
    for filename, model in models.items():
        document = model.model_json_schema(by_alias=True)
        if filename == "implementation.v1.schema.json":
            document["$defs"]["InstallItem"]["allOf"] = [
                {
                    "if": {
                        "properties": {"kind": {"const": "image"}},
                        "required": ["kind"],
                    },
                    "then": {
                        "properties": {
                            "runtime_reference": {
                                "minLength": 1,
                                "pattern": r".*\S.*",
                                "type": "string",
                            }
                        },
                        "required": ["runtime_reference"],
                    },
                    "else": {"properties": {"runtime_reference": {"type": "null"}}},
                }
            ]
        document["$schema"] = "https://json-schema.org/draft/2020-12/schema"
        document["$id"] = f"https://decepticon.local/schemas/{filename}"
        documents[filename] = document
    return documents
