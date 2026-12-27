"""Keep the Python graph tools and their Rust ports on the same recorded calls.

Each case in ``runtime/quantum-agent/fixtures/parity-units/kg_*.json`` holds the
inputs of one tool call, the exact text or error it gave, and the rows it wrote
to a fake Neo4j driver behind the real ``KGStore``. The Rust tests replay the
same files. To add or re-record results, run
``python -m tests.unit.research.test_rust_kg_parity <name>.json`` from
``packages/decepticon`` and update the Rust port until its replay passes.
"""

from __future__ import annotations

import asyncio
import contextlib
import json
import re
import sys
import tempfile
from collections.abc import Callable, Iterator
from pathlib import Path
from typing import Any
from unittest.mock import patch

import pytest
from langchain_core.tools import tool as langchain_tool
from neo4j.exceptions import ClientError

from decepticon.middleware.kg_internal import store as kg_store
from decepticon.tools.contracts import slither
from decepticon.tools.research import _state, chain
from decepticon.tools.research import dedupe as research_dedupe
from decepticon.tools.research import tools as research_tools
from decepticon_core.types.kg import Edge, EdgeKind, KnowledgeGraph, Node, NodeKind
from decepticon_core.utils.engagement_scope import (
    reset_active_engagement,
    set_active_engagement,
)

_FIXTURES = Path(__file__).resolve().parents[5] / "runtime/quantum-agent/fixtures/parity-units"
_FILES = sorted(_FIXTURES.glob("kg_*.json"))


# What Neo4j 5.26 answers to a write in a read transaction.
_WRITE_REFUSED = (
    "{neo4j_code: Neo.ClientError.Statement.AccessMode} "
    "{message: Writing in read access mode not allowed. Attempted write to neo4j} "
    "{gql_status: 50N42} {gql_status_description: error: general processing exception"
    " - unexpected error. Unexpected error has occurred. See debug log for details.}"
)


def _tool(name: str) -> Any:
    modules = (research_tools, research_dedupe)
    return next(getattr(module, name) for module in modules if hasattr(module, name))


# ── Fake backend ────────────────────────────────────────────────────────


class _Driver:
    """Stands in for the Neo4j driver and keeps every statement."""

    def __init__(self, rows: list[Any], writable: bool) -> None:
        self.rows = list(rows)
        self.writable = writable
        self.transactions: list[list[tuple[str, dict[str, Any]]]] = []
        self.reads: list[dict[str, Any]] = []

    def session(self, **_: Any) -> _Driver:
        return self

    def __enter__(self) -> _Driver:
        return self

    def __exit__(self, *_: Any) -> None:
        return None

    def execute_write(self, work: Callable[[Any], Any]) -> Any:
        self.transactions.append([])
        return work(self)

    def execute_read(self, work: Callable[[Any], Any]) -> Any:
        return work(_Reader(self))

    def run(self, cypher: str, **params: Any) -> list[dict[str, Any]]:
        self.transactions[-1].append((cypher, params))
        return [{"created": 0, "merged": 0}] if "rows" in params else []


class _Reader:
    def __init__(self, driver: _Driver) -> None:
        self.driver = driver

    def run(self, cypher: str, **params: Any) -> list[dict[str, Any]]:
        if "AS rev" in cypher:
            return [{"rev": 0}]
        shown = {**params, "now": "<time>"} if "now" in params else params
        self.driver.reads.append({"cypher": cypher, "params": shown})
        if "MERGE " in cypher and not self.driver.writable:
            raise ClientError(_WRITE_REFUSED)
        rows = self.driver.rows.pop(0) if self.driver.rows else []
        if not isinstance(rows, list):
            raise ClientError(rows)
        return rows


def _seeded(case: dict[str, Any]) -> KnowledgeGraph:
    graph = KnowledgeGraph()
    seed = case.get("graph", {})
    for at, node in enumerate(seed.get("nodes", []), 1):
        made = Node.make(NodeKind(node["kind"]), node["label"], key=node["key"], **node["props"])
        made.created_at = float(at)
        graph.upsert_node(made)
    for edge in seed.get("edges", []):
        src, dst = (
            Node.make(NodeKind(kind), "", key=key).id
            for kind, key in (edge[end].split("::", 1) for end in ("src", "dst"))
        )
        graph.upsert_edge(Edge.make(src, dst, EdgeKind(edge["kind"]), weight=edge["weight"]))
    return graph


@contextlib.contextmanager
def _backend(case: dict[str, Any], loaded: list[str]) -> Iterator[_Driver]:
    driver = _Driver(case.get("rows", []), case.get("writable", False))

    def load(engagement: str) -> KnowledgeGraph:
        loaded.append(engagement)
        return _seeded(case)

    def get_store() -> _state._LegacyStoreShim:
        if failure := case.get("backend"):
            raise getattr(kg_store, failure[0])(failure[1])
        config = kg_store.KGStoreConfig("bolt://fake", "neo4j", "fake", "neo4j")
        return _state._LegacyStoreShim(kg_store.KGStore(config, driver=driver))

    token = set_active_engagement(case.get("engagement"))
    try:
        with (
            patch.object(_state, "get_store", get_store),
            patch.object(chain, "get_store", get_store),
            patch.object(_state, "load_engagement_graph", load),
        ):
            yield driver
    finally:
        reset_active_engagement(token)


def _written(driver: _Driver, engagements: list[str], cypher: dict[str, str]) -> dict[str, Any]:
    """The rows sent to Neo4j. The Cypher itself is kept once per file."""
    written: dict[str, Any] = {"nodes": [], "edges": []}
    for index, transaction in enumerate(driver.transactions):
        for statement, params in transaction:
            group = "nodes" if "rows" in params else "edges"
            assert (group == "nodes", type(params.pop("now"))) == (
                index == 0,
                int if index == 0 else float,
            )
            engagements.append(params.pop("engagement"))
            assert params.pop("created_by") == "legacy_shim"
            assert params.pop("source_episode_id" if group == "nodes" else "sep") == "legacy"
            found = re.search(r"MERGE \(n:(\w+) |-\[r:(\w+) ", statement)
            assert found is not None
            kind = found[1] or found[2]
            template = statement.replace(f":{kind} ", ":{kind} ", 1)
            assert cypher.setdefault(group, template) == template
            written[group].append({**params, "kind": kind})
    written["engagements"] = [
        name for at, name in enumerate(engagements) if at == 0 or engagements[at - 1] != name
    ]
    written["reads"] = driver.reads
    return written


# ── Running a case ──────────────────────────────────────────────────────


def _replace(value: Any, old: str, new: str) -> Any:
    if isinstance(value, str):
        return value.replace(old, new)
    if isinstance(value, list):
        return [_replace(item, old, new) for item in value]
    if isinstance(value, dict):
        return {_replace(key, old, new): _replace(item, old, new) for key, item in value.items()}
    return value


def _name_ids(actual: dict[str, Any]) -> dict[str, Any]:
    """Names the ids that depend on the workspace path, which are hashes of it."""
    names: dict[str, str] = {}
    for batch in actual["written"]["nodes"]:
        for row in batch["rows"]:
            if "<workspace>" in row["key"]:
                names[row["props"]["_legacy_id"]] = f"<id of {batch['kind']} {row['key']}>"
    for edge in actual["written"]["edges"]:
        if edge["src"] in names or edge["dst"] in names:
            edge["edge_key"] = "<edge id>"
    for old, new in names.items():
        actual = _replace(actual, old, new)
    return actual


def _write_files(case: dict[str, Any], workspace: Path) -> None:
    for group, encoding in (("files", "utf-8"), ("latin1", "latin-1")):
        for name, text in case.get(group, {}).items():
            path = workspace / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(text.encode(encoding))


class _SlitherStore:
    """Keeps the batches of ``kg_ingest_slither``, which bypasses the graph shim."""

    def __init__(self) -> None:
        self.batches: list[dict[str, Any]] = []

    def close(self) -> None:
        return None

    def record_observations(
        self,
        observations: list[dict[str, Any]],
        *,
        engagement: str,
        created_by: str,
        source_episode_id: str,
    ) -> None:
        provenance = [engagement, created_by, source_episode_id]
        keys = [observation["key"] for observation in observations]
        self.batches.append({"provenance": provenance, "keys": keys})


def _run_slither(case: dict[str, Any], workspace: Path) -> dict[str, Any]:
    store = _SlitherStore()

    def from_env() -> _SlitherStore:
        if failure := case.get("backend"):
            raise getattr(kg_store, failure[0])(failure[1])
        return store

    token = set_active_engagement(case.get("engagement"))
    try:
        with patch.object(slither.KGStore, "from_env", from_env):
            actual = {"reply": asyncio.run(_tool(case["tool"]).ainvoke(case["args"]))}
    except Exception as error:
        actual = {"raises": type(error).__name__, "message": str(error)}
    finally:
        reset_active_engagement(token)
    return _replace({**actual, "written": store.batches}, str(workspace), "<workspace>")


def _run(case: dict[str, Any], workspace: Path, cypher: dict[str, str]) -> dict[str, Any]:
    _write_files(case, workspace)
    case = _replace(case, "<workspace>", str(workspace))
    if case["tool"] == "kg_ingest_slither":
        return _run_slither(case, workspace)
    engagements: list[str] = []
    with _backend(case, engagements) as driver:
        try:
            tool = _tool(case["tool"])
            actual = {"reply": asyncio.run(tool.ainvoke(case["args"]))}
        except Exception as error:
            actual = {"raises": type(error).__name__, "message": str(error)}
    actual["written"] = _written(driver, engagements, cypher)
    return _name_ids(_replace(json.loads(json.dumps(actual)), str(workspace), "<workspace>"))


def _spec(tool: Any) -> dict[str, Any]:
    schema = tool.tool_call_schema.model_json_schema()
    kept = ("type", "default", "anyOf", "items", "enum", "additionalProperties")
    return {
        "description": tool.description,
        "properties": {
            key: {part: prop[part] for part in kept if part in prop}
            for key, prop in schema["properties"].items()
        },
        "required": schema.get("required"),
    }


def _load(path: Path) -> dict[str, Any]:
    return json.loads(path.read_text(encoding="utf-8"))


def _specs(recorded: dict[str, Any]) -> dict[str, Any]:
    names = dict.fromkeys(case["tool"] for case in recorded["cases"])
    return {name: _spec(_tool(name)) for name in names}


@pytest.mark.parametrize("path", _FILES, ids=lambda path: path.stem)
def test_recorded_specs_are_current(path: Path) -> None:
    recorded = _load(path)
    assert recorded["specs"] == _specs(recorded)


@pytest.mark.parametrize(
    ("path", "index"),
    [
        pytest.param(path, index, id=f"{path.stem}: {case['tool']}: {case['name']}")
        for path in _FILES
        for index, case in enumerate(_load(path)["cases"])
    ],
)
def test_python_tool_still_gives_the_recorded_result(
    path: Path, index: int, tmp_path: Path
) -> None:
    recorded = _load(path)
    case = recorded["cases"][index]
    assert _run(case, tmp_path, dict(recorded["cypher"])) == case["expected"]


# ── Shared Python behaviour ─────────────────────────────────────────────


def _loads(case: dict[str, Any], _: Path) -> dict[str, Any]:
    return {"dumps": json.dumps(json.loads(case["text"]))}


def _read_text(case: dict[str, Any], workspace: Path) -> dict[str, Any]:
    path = workspace / "case"
    path.write_bytes(bytes(case["bytes"]))
    return {"lines": path.read_text(encoding="utf-8").splitlines()}


def _tool_args(case: dict[str, Any], _: Path) -> dict[str, Any]:
    @langchain_tool
    def sample(text: str, count: int = 3, score: float = 1.5, flag: bool = False) -> list[Any]:
        """Sample."""
        return [text, count, score, flag]

    return {"values": sample.invoke(case["args"])}


def _repr(case: dict[str, Any], _: Path) -> dict[str, Any]:
    return {"text": repr(case["value"])}


_UNITS = {
    "loads": _loads,
    "read_text": _read_text,
    "repr": _repr,
    "tool_args": _tool_args,
}


def _unit(group: str, case: dict[str, Any], workspace: Path) -> dict[str, Any]:
    try:
        return _UNITS[group](case, workspace)
    except Exception as error:
        message = "" if group == "tool_args" else str(error)
        return {"raises": type(error).__name__, "message": message}


@pytest.mark.parametrize("group", _UNITS)
def test_shared_python_behaviour_is_current(group: str, tmp_path: Path) -> None:
    for case in _load(_FIXTURES / "python_values.json")[group]:
        assert _unit(group, case, tmp_path) == case["expected"]


def _record_units(path: Path) -> None:
    recorded = _load(path)
    with tempfile.TemporaryDirectory() as workspace:
        for group in _UNITS:
            for case in recorded[group]:
                case["expected"] = _unit(group, case, Path(workspace))
    path.write_text(json.dumps(recorded, indent=1) + "\n", encoding="utf-8")


def _record(path: Path) -> None:
    recorded = _load(path)
    recorded["cypher"] = {}
    for case in recorded["cases"]:
        with tempfile.TemporaryDirectory() as workspace:
            case["expected"] = _run(case, Path(workspace), recorded["cypher"])
    recorded["specs"] = _specs(recorded)
    path.write_text(json.dumps(recorded, indent=1, ensure_ascii=False) + "\n", encoding="utf-8")


if __name__ == "__main__":
    for file_name in sys.argv[1:]:
        record = _record if file_name.startswith("kg_") else _record_units
        record(_FIXTURES / file_name)
