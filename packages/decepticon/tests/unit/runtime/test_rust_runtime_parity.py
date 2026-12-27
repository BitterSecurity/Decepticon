"""Keep ``decepticon.runtime`` recording, CART and shutdown and their Rust ports alike.

The Rust runtime replays ``fixtures/parity-units/runtime_*.json``. To record the
results again, run ``python -m tests.unit.runtime.test_rust_runtime_parity`` from
``packages/decepticon`` and update the Rust port until its replay passes.
"""

from __future__ import annotations

import json
import os
import re
import subprocess
import sys
import tempfile
import time
from collections.abc import Callable
from pathlib import Path
from types import SimpleNamespace
from typing import Any
from unittest import mock

import pytest
from langchain.agents import create_agent
from langchain_core.language_models.fake_chat_models import GenericFakeChatModel
from langchain_core.messages import (
    AIMessage,
    BaseMessage,
    HumanMessage,
    SystemMessage,
    ToolCall,
    ToolMessage,
)
from langchain_core.tools import tool

from decepticon.runtime import cart, recording, shutdown
from decepticon.runtime.task_spec import SubAgentTaskSpec
from decepticon_core.types.kg import Edge, EdgeKind, KnowledgeGraph, Node, NodeKind
from tests.rust_fixtures import read_fixture, write_fixture

_FIXTURES = Path(__file__).resolve().parents[5] / "runtime/quantum-agent/fixtures/parity-units"


def _outcome(call: Callable[[], Any]) -> dict[str, Any]:
    try:
        return {"result": call()}
    except Exception as error:  # the recorded result is the error
        return {"raises": type(error).__name__, "message": str(error)}


# ---------------------------------------------------------------- recording

_VALUES: list[Any] = [
    {"id": "x", "timestamp": "now", "real": 42, "run_id": "r"},
    {"outer": {"id": "drop", "keep": 1}, "thread_id": "t", "created_at": 1.5},
    [{"id": "drop", "n": 1}, {"id": "drop", "n": 2}],
    {"b": 2, "a": 1},
    {"a": 1, "b": 2},
    {"msg": "h\u00e9llo \U0001f600 \x7f\u2028", "n": [1.0, 1e100, -0.0, 12345678901234567890]},
    {"msg": "hi", "timestamp": "2026-12-31"},
    "plain",
    None,
    True,
    {},
    [],
    {"Z": {}, "a": [], "_": [[{"id": 1}]]},
]

_MESSAGES: list[BaseMessage] = [
    HumanMessage(content="hi"),
    HumanMessage(content=[{"type": "text", "text": "block"}], name="operator"),
    AIMessage(content="answer", additional_kwargs={"reasoning_content": "X"}),
    AIMessage(
        content="",
        tool_calls=[ToolCall(name="bash", args={"command": "id"}, id="call-1")],
        usage_metadata={"input_tokens": 5, "output_tokens": 2, "total_tokens": 7},
    ),
    SystemMessage(content="sys"),
]

_TOOL_MESSAGES = [
    ToolMessage(content="uid=0", tool_call_id="tc1", name="bash", status="success"),
    ToolMessage(content="no", tool_call_id="tc2", status="error", artifact={"code": 1}),
    ToolMessage(content=[{"type": "text", "text": "block"}], tool_call_id="tc3", name=""),
]

_REPLAY_FILES = [
    (
        '{"kind":"model_call","req_hash":"H1","response":{"content":"hello"}}\n'
        '{"kind":"tool_call","req_hash":"H2","response":{"content":"world"}}\n'
    ),
    (
        '{"kind":"model_call","req_hash":"H1","response":{}}\nnot json\n'
        '{"kind":"tool_call","req_hash":"H2","response":{}}\n'
    ),
    (
        '{"kind":"model_call","req_hash":"H1","response":{}}\n{"req_hash":"H2","response":{}}\n'
        '{"kind":"tool_call","response":{}}\n{"kind":"other","req_hash":"H3"}\n'
    ),
    (
        '{"kind":"model_call","req_hash":"H1"}\r\n\r\n \t\x1c\u3000\r'
        '{"kind":"model_call","req_hash":"H2"}'
    ),
    '{"kind":"model_call","req_hash":"H1","n":1}\n{"kind":"model_call","req_hash":"H1","n":2}\n',
    '{"kind":"model_call","req_hash":7}\n{"kind":"model_call","req_hash":7.0}\n',
    '{"kind":"model_call","req_hash":["H1"]}\n',
    '{"kind":["model_call"],"req_hash":"H1"}\n{"kind":5,"req_hash":"H1"}\n',
    "[1]\n",
    "null\n",
    "",
]

_ENTRIES: list[dict[str, Any]] = [
    {},
    {"response": None},
    {"response": {}},
    {"response": {"content": "hello"}},
    {
        "response": {
            "content": [{"type": "text", "text": "a"}],
            "tool_calls": [{"name": "bash", "args": {"command": "id"}, "id": "c1"}],
            "usage_metadata": {"input_tokens": 1, "output_tokens": 2, "total_tokens": 3},
            "additional_kwargs": {"reasoning_content": "X"},
        }
    },
    {
        "response": {
            "type": "tool",
            "content": "uid=0",
            "tool_call_id": "tc1",
            "name": "bash",
            "status": "error",
            "artifact": {"code": 1},
        }
    },
    {"response": {"type": "tool", "content": "x", "tool_call_id": None, "name": None}},
    {"response": {"type": "command"}},
]


def _message_view(message: BaseMessage) -> dict[str, Any]:
    names = ("content", "tool_calls", "usage_metadata", "additional_kwargs")
    if isinstance(message, ToolMessage):
        names = ("content", "tool_call_id", "name", "status", "artifact")
    return {name: getattr(message, name) for name in names}


def _open_replay(text: str) -> dict[str, Any]:
    with tempfile.TemporaryDirectory() as root:
        path = Path(root, "in.jsonl")
        path.write_bytes(text.encode())
        replay = recording.open_replay(path)
        return {
            "stats": replay.stats,
            "model": replay.lookup_model("H1"),
            "tool": replay.lookup_tool("H2"),
        }


def _written(entries: list[dict[str, Any]]) -> str:
    with tempfile.TemporaryDirectory() as root:
        path = Path(root, "new/dir/out.jsonl")
        for _ in range(2):
            sink = recording.open_record(path)
            for entry in entries:
                sink.write(dict(entry))
            sink.close()
        return path.read_text(encoding="utf-8")


@tool
def lookup(host: str, depth: int = 1) -> str:
    """Look a host up."""
    return f"{host} is up \u2713 ({depth})"


class _FakeModel(GenericFakeChatModel):
    def bind_tools(self, tools: Any, **_: Any) -> Any:
        return self


def _model_messages() -> list[AIMessage]:
    calls = [
        ToolCall(name="lookup", args={"host": "10.0.0.1"}, id="call-1"),
        ToolCall(name="lookup", args={"host": "10.0.0.2", "depth": 2}, id="call-2"),
    ]
    return [AIMessage(content="", tool_calls=calls), AIMessage(content="Both are up.")]


def _run_agent(middleware: Any, answers: list[AIMessage]) -> list[Any]:
    agent = create_agent(
        model=_FakeModel(messages=iter(answers)),
        tools=[lookup],
        system_prompt="Look hosts up.",
        middleware=[middleware],
    )
    result = agent.invoke({"messages": [HumanMessage(content="Check both hosts")]})
    return [[message.type, message.content] for message in result["messages"]]


def _agent_runs() -> dict[str, Any]:
    """A run of a real agent, its recording, and replays of that recording."""
    with tempfile.TemporaryDirectory() as root:
        path = Path(root, "rec.jsonl")
        recorder = recording.RecordingMiddleware(path=path)
        messages = _run_agent(recorder, _model_messages())
        assert recorder._sink is not None
        recorder._sink.close()
        # Parallel tool calls finish in any order.
        lines = [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines()]
        for line in lines:
            del line["seq"]
        lines.sort(key=lambda line: (line["kind"], line["req_hash"]))
        # The recorded model answers are empty, so give the replay real ones.
        filled = json.loads(json.dumps(lines))
        for line in filled:
            if line["kind"] == "model_call":
                answer = _model_messages()[len(line["request"]["messages"]) > 1]
                line["response"] = recording._serialize_ai_response(answer)
        text = "".join(json.dumps(line) + "\n" for line in filled)
        path.write_text(text, encoding="utf-8")
        strict = recording.ReplayMiddleware(path=path)
        tools = [line for line in filled if line["kind"] == "tool_call"]
        for line in tools:
            line["response"]["content"] = "replayed " + line["request"]["args"]["host"]
        tools_only = "".join(json.dumps(line) + "\n" for line in tools)
        partial = Path(root, "partial.jsonl")
        partial.write_text(tools_only, encoding="utf-8")
        return {
            "messages": messages,
            "lines": lines,
            "replay": text,
            "replayed": _run_agent(strict, []),
            "partial": tools_only,
            "partly_replayed": _run_agent(
                recording.ReplayMiddleware(path=partial, strict=False), _model_messages()
            ),
            "mismatch": _outcome(
                lambda: _run_agent(recording.ReplayMiddleware(path=partial), _model_messages())
            ),
        }


def _record_recording() -> dict[str, Any]:
    replayer = recording.ReplayMiddleware(path=None)
    entries = [{"kind": "model_call", "req_hash": "h1", "x": 1.0}, {"kind": "t\u00f6ol", "x": None}]
    return {
        "values": [
            {
                "value": value,
                "canonical": recording._canonicalize(value),
                "hash": recording._hash_request(value),
            }
            for value in _VALUES
        ],
        "history": {
            "messages": [message.model_dump() for message in [*_MESSAGES, *_TOOL_MESSAGES]],
            "serialized": recording._serialize_messages([*_MESSAGES, *_TOOL_MESSAGES]),
        },
        "ai_responses": [
            {
                "message": message.model_dump(),
                "serialized": recording._serialize_ai_response(message),
            }
            for message in _MESSAGES
        ],
        "tool_responses": [
            {
                "message": message.model_dump(),
                "serialized": recording._serialize_tool_response(message),
            }
            for message in _TOOL_MESSAGES
        ],
        "tool_requests": [
            {
                "tool": name,
                "args": args,
                "serialized": recording._serialize_tool_request(
                    SimpleNamespace(
                        tool=SimpleNamespace(name=name) if name else None, tool_call={"args": args}
                    )
                ),
            }
            for name, args in [("bash", {"command": "ls -la"}), ("bash", None), (None, {"a": 1})]
        ],
        "replay_files": [
            {"text": text} | _outcome(lambda text=text: _open_replay(text))
            for text in _REPLAY_FILES
        ],
        "replies": [
            {
                "entry": entry,
                "model": _message_view(replayer._model_response(entry)),
                "tool": _message_view(replayer._tool_response(entry)),
            }
            for entry in _ENTRIES
        ],
        "written": {"entries": entries, "text": _written(entries)},
        "mismatches": [
            [
                kind,
                digest,
                count,
                str(recording.ReplayMismatchError(kind, digest, available_hashes=count)),
            ]
            for kind, digest, count in [
                ("model_call", "sha256:abc", 42),
                ("tool_call", "sha256:" + "0123456789abcdef" * 4, 0),
            ]
        ],
        "agent": _agent_runs(),
    }


# ---------------------------------------------------------------- CART


def _node(node_id: Any, kind: Any, label: Any, properties: Any = None) -> dict[str, Any]:
    return {"id": node_id, "kind": kind, "label": label, "properties": properties}


def _edge(source: Any, target: Any, kind: Any, properties: Any = None) -> dict[str, Any]:
    return {"source": source, "target": target, "kind": kind, "properties": properties}


_HOST = _node("a", "Host", "10.0.0.1")
_GRAPHS: dict[str, dict[str, Any]] = {
    "none": {},
    "empty": {"nodes": [], "edges": []},
    "host": {"nodes": [_HOST]},
    "same_host_other_id": {"nodes": {"z": _node("z", "host", "10.0.0.1", {})}, "edges": {}},
    "host_up": {"nodes": [_node("a", "host", "10.0.0.1", {"up": 1, "tags": {"x": 1, "y": 2}})]},
    "host_up_as_other_types": {
        "nodes": [_node("a", "host", "10.0.0.1", {"tags": {"y": 2.0, "x": True}, "up": 1.0})]
    },
    "host_down": {
        "nodes": [_node("a", "host", "10.0.0.1", {"up": 0, "technique_id": "T1190"})],
    },
    "chain": {
        "nodes": [
            _HOST,
            _node(
                "b",
                "finding",
                "f1",
                {"mitre_attack": ["T1059", "", 7, "T1003"], "technique_id": "T1190"},
            ),
            _node("c", "finding", "f2", {"mitre_attack": [], "technique_id": "T1190"}),
            _node("d", "finding", "f3", {"mitre_attack": {"id": "T1"}}),
            _node(None, None, None),
            _node(5, "CVE", 2024),
        ],
        "edges": [
            _edge("a", "b", "HAS_VULN", {"weight": 1}),
            _edge("a", "b", "HAS_VULN"),
            _edge("a", "gone", "HAS_VULN"),
            _edge("b", None, None),
            _edge(5.0, "c", "Affects"),
        ],
    },
    "repeated": {
        "nodes": [_node("a", "host", "h", {"n": 1}), _node("b", "HOST", "h", {"n": 2})],
        "edges": {"e": _edge("a", "b", "x")},
    },
    "bad_id": {"nodes": [_node(["a"], "host", "h")]},
}
_DIFFS = [
    ("host", "same_host_other_id"),
    ("host", "host_up"),
    ("host_up", "host_up_as_other_types"),
    ("host_up", "host_down"),
    ("empty", "chain"),
    ("chain", "host"),
    ("host_down", "chain"),
    ("none", "empty"),
]


def _attributes(value: dict[str, Any]) -> SimpleNamespace:
    return SimpleNamespace(**value)


def _graph(name: str) -> SimpleNamespace:
    def convert(items: Any) -> Any:
        if isinstance(items, dict):
            return {key: _attributes(item) for key, item in items.items()}
        return [_attributes(item) for item in items]

    return SimpleNamespace(**{key: convert(items) for key, items in _GRAPHS[name].items()})


def _key(key: Any) -> list[Any]:
    if isinstance(key, tuple):
        return [*_key(key[0]), *_key(key[1]), key[2]]
    return [key.kind, key.label]


def _snapshot(name: str) -> dict[str, Any]:
    snapshot = cart.EngagementSnapshot.from_graph(_graph(name))
    return {
        "id": snapshot.snapshot_id,
        "nodes": [[*_key(key), props] for key, props in snapshot.nodes.items()],
        "edges": [[*_key(key), props] for key, props in snapshot.edges.items()],
    }


def _diff(before: str, after: str) -> dict[str, Any]:
    first, second = (cart.EngagementSnapshot.from_graph(_graph(name)) for name in (before, after))
    delta = cart.diff_snapshots(first, second)
    names = ("added_nodes", "removed_nodes", "changed_nodes", "added_edges", "removed_edges")
    return {name: [_key(key) for key in getattr(delta, name)] for name in names} | {
        "affected_techniques": delta.affected_techniques,
        "is_empty": delta.is_empty,
    }


_OPPLANS: list[dict[str, Any]] = [
    {},
    {"objectives": None},
    {
        "objectives": [
            {"id": "scan", "mitre": "T1190"},
            {"id": "dump", "mitre": "T1003"},
            {"id": "", "name": "named", "mitre": ["T1190", "T1059"]},
            {"id": "by-technique", "mitre": None, "technique_id": "T1190"},
            {"id": "number", "mitre": [1190]},
            {"id": "untagged"},
        ]
    },
]
_TECHNIQUES = [[], [""], ["T1190"], ["T1059", "T1003"], ["1190"], ["T9999"]]


def _opplan(plan: dict[str, Any]) -> SimpleNamespace:
    objectives = plan.get("objectives")
    if objectives:
        plan = {"objectives": [_attributes(item) for item in objectives]}
    return SimpleNamespace(**plan)


def _event(tags: list[str], resource: str = "i-abc") -> cart.ChangeEvent:
    return cart.ChangeEvent("cloudtrail", "EC2 RunInstances", resource, "ec2_instance", tags)


def _replay(case: dict[str, Any]) -> dict[str, Any]:
    specs: list[SubAgentTaskSpec] = []

    def dispatch(spec: SubAgentTaskSpec) -> dict[str, Any]:
        specs.append(spec)
        return {"ran": list(spec.objective_ids)}

    runner = cart.ReplayRunner(
        opplan_adapter=cart.LinearOPPLANAdapter(_opplan(_OPPLANS[2])),
        snapshot_provider=lambda: cart.EngagementSnapshot.from_graph(_graph(case["after"])),
        record_path=case["record_path"],
        dry_run=case["dry_run"],
        dispatcher=dispatch if case["dispatcher"] else None,
    )
    before = cart.EngagementSnapshot.from_graph(_graph(case["before"]))
    with mock.patch.object(time, "time", return_value=1700000000.9):
        plan = runner.plan(_event(case["tags"]), before)
    return {
        "plan_id": plan.plan_id,
        "delta_summary": plan.delta_summary,
        "selected_objectives": plan.selected_objectives,
        "executed": _outcome(lambda: runner.execute(plan)),
        "specs": [spec.to_dict() for spec in specs],
    }


_REPLAYS = [
    {"before": "empty", "after": "chain", "tags": ["T1190"], "dry_run": True},
    {"before": "empty", "after": "chain", "tags": ["T1190"], "dry_run": False},
    {"before": "host", "after": "host", "tags": [], "dry_run": False, "record_path": "/r.jsonl"},
    {"before": "host", "after": "host", "tags": ["T9999"], "dry_run": False, "record_path": "/r"},
    {"before": "host", "after": "host", "tags": ["T1003"], "dry_run": False, "dispatcher": False},
]
_SPECS: list[dict[str, Any]] = [
    {"agent_name": "recon", "prompt": "scan"},
    {
        "agent_name": "exploit",
        "prompt": "pop the box",
        "objective_ids": ["obj-1", "obj-2"],
        "technique_tags": ["T1059"],
        "replay_record_path": "/tmp/record.jsonl",
        "dry_run": True,
    },
    {"agent_name": 5, "prompt": None, "objective_ids": None, "technique_tags": "T1", "dry_run": 1},
    {"prompt": "scan"},
    {"agent_name": "recon"},
    {"agent_name": "recon", "prompt": "x", "objective_ids": 5},
]


def _record_cart() -> dict[str, Any]:
    replays = [{"record_path": None, "dispatcher": True} | case for case in _REPLAYS]
    return {
        "graphs": _GRAPHS,
        "snapshots": {name: _outcome(lambda name=name: _snapshot(name)) for name in _GRAPHS},
        "diffs": [
            {"before": before, "after": after, "delta": _diff(before, after)}
            for before, after in _DIFFS
        ],
        "opplans": [
            {
                "opplan": plan,
                "all": cart.LinearOPPLANAdapter(_opplan(plan)).all_objectives(),
                "selected": [
                    [
                        techniques,
                        cart.LinearOPPLANAdapter(_opplan(plan)).objectives_for_techniques(
                            techniques
                        ),
                    ]
                    for techniques in _TECHNIQUES
                ],
            }
            for plan in _OPPLANS
        ],
        "replays": [case | {"expected": _replay(case)} for case in replays],
        "specs": [
            {"input": spec} | _outcome(lambda spec=spec: SubAgentTaskSpec.from_dict(spec).to_dict())
            for spec in _SPECS
        ],
    }


# ---------------------------------------------------------------- shutdown


def _kg() -> dict[str, Any]:
    graph = KnowledgeGraph()
    for index, (kind, label, props) in enumerate(
        [
            (NodeKind.VULNERABILITY, "SQLi", {"severity": "critical", "validated": True}),
            (NodeKind.VULNERABILITY, "XSS", {"severity": "low"}),
            (NodeKind.ATTACK_PATH, "web to db", {"total_cost": 2.5, "length": 3}),
        ]
    ):
        node = Node(id=f"n{index}", kind=kind, label=label, props=props, created_at=index)
        graph.nodes[node.id] = node.model_copy(update={"updated_at": 0.0})
    graph.edges["e"] = Edge(id="e", src="n0", dst="n2", kind=EdgeKind.ENABLES, created_at=0.0)
    return graph.model_dump(mode="json")


_FULL = {
    "workspace_path": "<workspace>",
    "engagement_name": "unit-shutdown",
    "objectives": [{"id": "OBJ-001", "title": "Map \u00e9xternal surface"}],
    "objective_counter": 1,
    "threat_profile": "lab",
    "plan_revision": 3,
    "plan_facts": [{"fact": "up"}],
    "pending_findings": [
        {
            "title": "Open redirect on /login",
            "severity": "medium",
            "summary": "Reflected query param redirects.",
            "evidence": {"url": "https://target/login?next=//evil", "\u00e9": [1.0, None], "a": {}},
        },
        {"title": None, "severity": None, "summary": None},
        {},
        {"evidence": "text", "severity": "stra\u00dfe"},
        "raw 'text'",
        ["x", 1, None],
    ],
}
_FLUSHES: list[dict[str, Any]] = [
    {"name": "full", "state": _FULL, "files": {"events.jsonl": '{"old":1}\n'}},
    {"name": "no event log", "state": _FULL | {"pending_findings": []}},
    {"name": "no workspace", "state": {"objectives": []}},
    {"name": "empty workspace", "state": {"workspace_path": ""}},
    {"name": "no state", "state": None},
    {"name": "state is a list", "state": [1]},
    {"name": "only a workspace", "state": {"workspace_path": "<workspace>"}},
    {"name": "new workspace", "state": {"workspace_path": "<workspace>/a/./b", "findings": [{}]}},
    {
        "name": "next number",
        "state": {"workspace_path": "<workspace>", "findings": [{"title": "New"}]},
        "files": {
            "findings/FIND-001.md": "old",
            "findings/FIND-007.md": "old",
            "findings/FIND-x9.md": "old",
            "findings/FIND-0_1_2.md": "old",
            "findings/FIND-50.txt": "old",
            "findings/find-60.md": "old",
        },
    },
    {
        "name": "findings is a file",
        "state": _FULL | {"plan_revision": None, "threat_profile": None},
        "files": {"findings": "in the way", "events.jsonl": ""},
    },
    {"name": "findings not a list", "state": _FULL | {"pending_findings": {"a": 1}}},
    {"name": "search state", "state": _FULL | {"search_state": "present"}},
    {"name": "artifact registry", "state": _FULL | {"artifact_registry": {"a": 1}}},
    {
        "name": "objectives not a list",
        "state": {"workspace_path": "<workspace>", "objectives": {"a": 1}, "plan_revision": "x'y"},
    },
    {
        "name": "no objectives",
        "state": {"workspace_path": "<workspace>", "objectives": None, "graph": {"nodes": 1}},
        "files": {"events.jsonl": ""},
    },
    {"name": "empty graph", "state": {"workspace_path": "<workspace>", "graph": {}}},
    {"name": "graph is text", "state": {"workspace_path": "<workspace>", "graph": "g"}},
    {
        "name": "knowledge graph",
        "state": {"workspace_path": "<workspace>", "engagement_name": 7, "knowledge_graph": "<kg>"},
    },
]
_SIGNALS: list[dict[str, Any]] = [
    {"name": "SIGINT", "signals": ["SIGINT"], "state": _FULL, "files": {"events.jsonl": ""}},
    {"name": "SIGTERM", "signals": ["SIGTERM"], "state": _FULL},
    {"name": "no workspace", "signals": ["SIGINT"], "state": {}},
    {"name": "failing provider", "signals": ["SIGTERM"], "state": "<raise>"},
]


def _in_workspace(value: Any, root: str) -> Any:
    if isinstance(value, dict):
        return {key: _in_workspace(item, root) for key, item in value.items()}
    if isinstance(value, list):
        return [_in_workspace(item, root) for item in value]
    return value.replace("<workspace>", root) if isinstance(value, str) else value


def _files_after(root: Path) -> dict[str, str]:
    paths = {path.relative_to(root).as_posix(): path for path in root.rglob("*") if path.is_file()}
    time_field = re.compile(r'("(?:saved_at|ts)": )[\d.]+')
    return {
        name: time_field.sub(r'\1"<time>"', paths[name].read_text(encoding="utf-8"))
        for name in sorted(paths)
    }


def _write_files(root: Path, files: dict[str, str]) -> None:
    for name, text in files.items():
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")


def _flush(case: dict[str, Any]) -> dict[str, Any]:
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        _write_files(root, case.get("files", {}))
        state = _in_workspace(case["state"], directory)
        if isinstance(state, dict) and state.get("knowledge_graph") == "<kg>":
            state["knowledge_graph"] = KnowledgeGraph.model_validate(_kg())
        with mock.patch.object(shutdown, "_state_provider", lambda: state):
            result = shutdown._run_flush("SIGINT", time.monotonic() + 30)
        return {
            "line": result.summary_line("SIGINT").replace(directory, "<workspace>"),
            "files": _files_after(root),
        }


_DRIVER = """
import json, os, signal, sys, time
from decepticon.runtime.shutdown import install_shutdown_handlers
case = json.load(open(sys.argv[1]))
def state():
    if case["state"] == "<raise>":
        raise RuntimeError("no state")
    return case["state"]
install_shutdown_handlers(dict)
install_shutdown_handlers(state)
for name in case["signals"]:
    os.kill(os.getpid(), getattr(signal, name))
time.sleep(10)
sys.exit(99)
"""


def _signal(case: dict[str, Any]) -> dict[str, Any]:
    with tempfile.TemporaryDirectory() as directory, tempfile.TemporaryDirectory() as scripts:
        root = Path(directory)
        _write_files(root, case.get("files", {}))
        Path(scripts, "case.json").write_text(json.dumps(_in_workspace(case, directory)))
        run = subprocess.run(
            [sys.executable, "-c", _DRIVER, str(Path(scripts, "case.json"))],
            capture_output=True,
            text=True,
            timeout=60,
            check=False,
            env=os.environ | {"DECEPTICON_SKIP_BOOT": "1"},
        )
        return {
            "code": run.returncode,
            "stdout": run.stdout.replace(directory, "<workspace>"),
            "files": _files_after(root),
        }


def _record_shutdown() -> dict[str, Any]:
    return {
        "knowledge_graph": _kg(),
        "flushes": [case | {"expected": _flush(case)} for case in _FLUSHES],
        "signals": [case | {"expected": _signal(case)} for case in _SIGNALS],
    }


_RECORDERS: dict[str, Callable[[], dict[str, Any]]] = {
    "runtime_recording": _record_recording,
    "runtime_cart": _record_cart,
    "runtime_shutdown": _record_shutdown,
}


@pytest.mark.skipif(os.name == "nt", reason="signals and paths are recorded on POSIX")
@pytest.mark.parametrize("name", _RECORDERS)
def test_rust_fixture_matches_python(name: str) -> None:
    recorded = json.loads(json.dumps(_RECORDERS[name]()))
    assert recorded == read_fixture(_FIXTURES / f"{name}.json")


if __name__ == "__main__":
    for fixture, record in _RECORDERS.items():
        write_fixture(_FIXTURES / f"{fixture}.json", record())
