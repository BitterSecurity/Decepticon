"""Keep the Python engagement graph and its Rust port on the same recorded calls.

``graph_store.json`` holds in-memory graph changes, the exact Cypher and
parameters of the scoped store and the migration runner, and scoped SARIF
imports. The Rust runtime replays the same file. To re-record, run
``python -m tests.unit.research.test_rust_graph_store_parity`` from
``packages/decepticon``.
"""

from __future__ import annotations

import hashlib
import tempfile
from collections.abc import Callable, Iterator
from contextlib import contextmanager
from pathlib import Path
from types import SimpleNamespace
from typing import Any
from unittest.mock import patch

import pytest

from decepticon.middleware import scoped_reporting_io
from decepticon.middleware.kg_internal import migration_runner
from decepticon.middleware.kg_internal import store as kg_store
from decepticon_core.types import kg
from tests.rust_units import FIXTURES, Units, outcome, record, recorded_calls

_PATH = FIXTURES / "graph_store.json"
_NOW = 1_700_000_000


# ── In-memory graph ─────────────────────────────────────────────────────


def _change(graph: kg.KnowledgeGraph, operation: list[Any]) -> Any:
    name, *args = operation
    if name == "node":
        kind, label, props = args
        node = kg.Node.make(kg.NodeKind(kind), label, **props)
        node.created_at = float(len(graph.nodes))
        return graph.upsert_node(node).id
    if name == "edge":
        src, dst, kind, weight, props = args
        return graph.upsert_edge(kg.Edge.make(src, dst, kg.EdgeKind(kind), weight, **props)).id
    if name == "bulk":
        nodes = [kg.Node.make(kg.NodeKind(kind), label) for kind, label in args[0]]
        edges = [kg.Edge.make(src, dst, kg.EdgeKind(kind)) for src, dst, kind in args[1]]
        return [graph.bulk_upsert_nodes(nodes), graph.bulk_upsert_edges(edges)]
    assert name == "remove"
    return graph.remove_node(args[0])


def _query(graph: kg.KnowledgeGraph, query: list[Any]) -> Any:
    name, *args = query
    if name == "by_kind":
        return [node.id for node in graph.by_kind(kg.NodeKind(args[0]))]
    if name == "find":
        kind = args[0] and kg.NodeKind(args[0])
        return [node.id for node in graph.find(kind, **args[1])]
    if name == "neighbors":
        node_id, kind, direction = args
        found = graph.neighbors(node_id, kind and kg.EdgeKind(kind), direction)
        return [[edge.id, node.id] for edge, node in found]
    if name == "adjacency":
        return {
            node: [[other, edge.id] for other, edge in out]
            for node, out in graph.adjacency().items()
        }
    if name == "stats":
        return list(graph.stats().items())
    if name == "severity":
        return [node.id for node in graph.vulnerabilities_by_severity(kg.Severity(args[0]))]
    assert name == "paths"
    return list(graph.iter_paths(*args))


def _graph(args: dict[str, Any]) -> dict[str, Any]:
    graph = kg.KnowledgeGraph()
    changes = [_change(graph, operation) for operation in args["changes"]]
    return {
        "changes": changes,
        "answers": [outcome(lambda query: _query(graph, query), query) for query in args["asks"]],
        "nodes": [[node.id, node.label, node.props] for node in graph.nodes.values()],
        "edges": [[edge.id, edge.weight, edge.props] for edge in graph.edges.values()],
    }


def _vocabulary(_: Any) -> dict[str, Any]:
    return {
        "nodes": list(kg.NodeKind),
        "edges": list(kg.EdgeKind),
        "categories": list(kg.TechnologyCategory),
        "scores": list(kg.SEVERITY_SCORE.items()),
        "costs": list(kg.SEVERITY_COST_MULTIPLIER.items()),
    }


def _technology_key(args: list[str]) -> str:
    return kg.technology_key(kg.TechnologyCategory(args[0]), args[1])


# ── Store ───────────────────────────────────────────────────────────────


class ClientError(Exception):
    """Stands in for the Neo4j driver's error of the same name."""


class _Driver:
    """Keeps every statement and answers with the next recorded rows."""

    def __init__(self, replies: list[Any]) -> None:
        self.sent: list[dict[str, Any]] = []
        self._replies = iter(replies)
        self._mode = ""

    @contextmanager
    def session(self, *, database: str) -> Iterator[_Driver]:
        assert database == "neo4j"
        yield self

    def execute_read(self, work: Callable[[Any], Any]) -> Any:
        self._mode = "read"
        return work(self)

    def execute_write(self, work: Callable[[Any], Any]) -> Any:
        self._mode = "write"
        return work(self)

    def run(self, cypher: str, **params: Any) -> list[dict[str, Any]]:
        self.sent.append({"mode": self._mode, "cypher": cypher, "params": params})
        reply = next(self._replies, [])
        if isinstance(reply, str):
            raise ClientError(reply)
        return reply


def _store(replies: list[Any]) -> tuple[kg_store.KGStore, _Driver]:
    driver = _Driver(replies)
    config = kg_store.KGStoreConfig(uri="bolt://graph", user="reader", password="unused")
    return kg_store.KGStore(config, driver=driver), driver


def _snapshot(snapshot: Any) -> dict[str, Any]:
    def name(node: Any) -> list[str]:
        return [node.kind, node.label]

    return {
        "id": snapshot.snapshot_id,
        "nodes": [[name(node), props] for node, props in snapshot.nodes.items()],
        "edges": [
            [name(src), name(dst), kind, props]
            for (src, dst, kind), props in snapshot.edges.items()
        ],
    }


def _call(store: kg_store.KGStore, args: dict[str, Any]) -> Any:
    method, given, engagement = args["method"], args.get("args", {}), args["engagement"]
    if method in ("execute_read", "execute_write"):
        return getattr(store, method)(given["cypher"], given["params"], engagement=engagement)
    if method == "record_observations":
        observations = given.pop("observations")
        return store.record_observations(observations, engagement=engagement, **given)
    result = getattr(store, method)(engagement=engagement, **given)
    return _snapshot(result) if method == "snapshot" else result


def _client(args: dict[str, Any]) -> dict[str, Any]:
    store, driver = _store(args.get("rows", []))
    with patch.object(kg_store.time, "time", return_value=_NOW + 0.5):
        reply = outcome(lambda call: _call(store, call), {**args, "args": dict(args["args"])})
    return {"reply": reply, "sent": driver.sent}


# ── Migrations ──────────────────────────────────────────────────────────


def _migrations(args: dict[str, Any]) -> dict[str, Any]:
    """Applies recorded files, or the shipped ones, whose text stays out of the fixture."""
    store, driver = _store(args["rows"])
    files = args.get("files")
    with tempfile.TemporaryDirectory() as root:
        for name, text in (files or {}).items():
            (Path(root) / name).write_text(text, encoding="utf-8", newline="")
        chosen = None if files is None else Path(root)
        with patch.object(migration_runner.time, "time", return_value=_NOW + 0.5):
            reply = outcome(
                lambda chosen: migration_runner.apply_migrations(store, migrations_dir=chosen),
                chosen,
            )
    if files is None:
        for sent in driver.sent:
            if not sent["params"].get("name"):
                sent["cypher"] = hashlib.sha256(sent["cypher"].encode()).hexdigest()
    return {"reply": reply, "sent": driver.sent}


# ── Scoped SARIF ────────────────────────────────────────────────────────


def _content(reply: dict[str, Any]) -> bytes | None:
    if "bytes" in reply:
        return bytes(reply["bytes"])
    text = reply.get("text")
    return None if text is None else (text + " " * reply.get("padding", 0)).encode()


def _sarif(args: dict[str, Any]) -> dict[str, Any]:
    downloads: list[list[str]] = []

    def download_files(paths: list[str]) -> list[Any]:
        downloads.append(paths)
        return [
            SimpleNamespace(
                path=reply.get("path", paths[0]), error=reply.get("error"), content=_content(reply)
            )
            for reply in args["replies"]
        ]

    store, driver = _store([[{"created": 2, "merged": 0}], [], [{"written": 1}]])
    backend = SimpleNamespace(download_files=download_files)
    with (
        patch.object(scoped_reporting_io, "build_sandbox_backend", return_value=backend),
        patch.object(kg_store.time, "time", return_value=_NOW + 0.5),
    ):
        reply = outcome(
            lambda call: scoped_reporting_io.ingest_sarif_scoped(
                call["path"],
                store=store,
                state=call["state"],
                config=call["config"],
                created_by="analyst",
                source_episode_id="call-1",
            ),
            args,
        )
    return {"reply": reply, "downloads": downloads, "sent": driver.sent}


_UNITS: Units = {
    "vocabulary": _vocabulary,
    "node_kind": lambda kind: kg.NodeKind(kind).value,
    "edge_kind": lambda kind: kg.EdgeKind(kind).value,
    "technology_key": _technology_key,
    "graph": _graph,
    "client": _client,
    "migrations": _migrations,
    "sarif": _sarif,
}


@pytest.mark.parametrize(("name", "call"), recorded_calls(_PATH))
def test_python_still_gives_the_recorded_result(name: str, call: dict[str, Any]) -> None:
    assert outcome(_UNITS[name], call["args"]) == call["expected"]


if __name__ == "__main__":
    record(_PATH, _UNITS)
