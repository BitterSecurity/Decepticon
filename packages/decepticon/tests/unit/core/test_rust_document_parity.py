"""Keep the engagement documents and event models in step with their Rust port.

``engagement_docs.json`` and ``ocsf_events.json`` hold validated models and saved
bundles, ``pydantic_fields.json`` single values as pydantic reads them. The Rust
runtime replays all three. To re-record, run
``python -m tests.unit.core.test_rust_document_parity`` from ``packages/decepticon``.
"""

from __future__ import annotations

import tempfile
from collections.abc import Callable
from datetime import datetime
from pathlib import Path
from typing import Any

import pytest
from pydantic import BaseModel, TypeAdapter, ValidationError

from decepticon_core.types import engagement, event_store
from decepticon_core.types.ocsf_event import OcsfEvent
from tests.rust_units import FIXTURES, Units, outcome, record, recorded_calls

_PATHS = [
    FIXTURES / name for name in ("engagement_docs.json", "ocsf_events.json", "pydantic_fields.json")
]


def _refusals_only(unit: Callable[[Any], Any]) -> Callable[[Any], Any]:
    """Drops pydantic's error text, which the Rust port does not repeat."""

    def run(args: Any) -> Any:
        try:
            return unit(args)
        except ValidationError:
            return "<ValidationError>"

    return run


def _dump(model: type[BaseModel]) -> Callable[[Any], Any]:
    return _refusals_only(lambda value: model.model_validate(value).model_dump(mode="json"))


def _document(args: dict[str, Any]) -> Any:
    dumped = _dump(getattr(engagement, args["model"]))(args["value"])
    given = isinstance(args["value"], dict) and "last_updated" in args["value"]
    if isinstance(dumped, dict) and "last_updated" in dumped and not given:
        datetime.fromisoformat(dumped["last_updated"])
        dumped["last_updated"] = "<now>"
    return dumped


def _save(args: dict[str, Any]) -> dict[str, Any]:
    with tempfile.TemporaryDirectory() as root:
        bundle = engagement.EngagementBundle.model_validate(args["bundle"])
        paths = {
            name: path.replace(root, "<root>")
            for name, path in bundle.save(root + args["dir"]).items()
        }
        files = sorted(
            [str(path).replace(root, "<root>"), path.read_text(encoding="utf-8")]
            for path in Path(root).rglob("*")
            if path.is_file()
        )
        return {"paths": paths, "order": list(paths), "files": files}


def _read(kind: type) -> Callable[[Any], Any]:
    return _refusals_only(TypeAdapter(kind).validate_python)


def _time(value: Any) -> list[str]:
    adapter = TypeAdapter(datetime)
    time = adapter.validate_python(value)
    return [adapter.dump_python(time, mode="json"), time.isoformat()]


_UNITS: Units = {
    "model": _document,
    "save": _save,
    "OcsfEvent": _dump(OcsfEvent),
    "promoted": lambda value: list(OcsfEvent.model_validate(value).promoted().items()),
    "IngestResult": _dump(event_store.IngestResult),
    "EventPage": _dump(event_store.EventPage),
    "SourceInfo": _dump(event_store.SourceInfo),
    "StoreMetrics": _dump(event_store.StoreMetrics),
    "searchable": lambda _: list(event_store.SEARCHABLE_FIELDS),
    "int": _read(int),
    "bool": _read(bool),
    "float": _read(float),
    "datetime": _refusals_only(_time),
}


@pytest.mark.parametrize(
    ("name", "call"), [call for path in _PATHS for call in recorded_calls(path)]
)
def test_python_still_gives_the_recorded_result(name: str, call: dict[str, Any]) -> None:
    assert outcome(_UNITS[name], call["args"]) == call["expected"]


if __name__ == "__main__":
    for path in _PATHS:
        record(path, _UNITS)
