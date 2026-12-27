"""Keep ``decepticon.skillogy.evaluation`` and its Rust port on the same results.

The Rust runtime replays ``fixtures/parity-units/skillogy_evaluation.json``. To
record the results again, run
``python -m tests.unit.skillogy.test_rust_evaluation_parity`` from
``packages/decepticon`` and update the Rust port until its replay passes.
"""

from __future__ import annotations

import contextlib
import io
import json
import re
import sys
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from typing import Any
from unittest import mock

from pydantic import ValidationError

from decepticon.skillogy import evaluation
from tests.rust_fixtures import read_fixture, write_fixture

_ROOT = Path(__file__).resolve().parents[5]
_FIXTURE = _ROOT / "runtime/quantum-agent/fixtures/parity-units/skillogy_evaluation.json"
_HELP = _ROOT / "runtime/quantum-agent/src/skillogy/evaluation/help.txt"
_PREFIX = "/skills/standard/exploit/"
_A, _B, _C = (f"{_PREFIX}web/{name}/SKILL.md" for name in ("ssrf", "sqli", "xss"))
_CASE = {
    "id": "a",
    "query": "q",
    "allowed_path_prefixes": [_PREFIX],
    "expected_paths": [_A],
}
_SUITE = {
    "version": 1,
    "cases": [
        _CASE | {"id": "positive-1", "query": "ssrf", "forbidden_paths": [_B]},
        _CASE | {"id": "positive-2", "query": "xss", "expected_paths": [_C]},
        _CASE
        | {"id": "negative-\u00e9", "query": "wedding", "expected_paths": [], "abstain": True},
    ],
}


def _suite(**changes: Any) -> str:
    return json.dumps({"version": 1, "cases": [_CASE | changes]})


_DATASETS = [
    json.dumps(_SUITE),
    _suite(),
    *(json.dumps({"version": version, "cases": [_CASE]}) for version in (1.0, True, "1", 2, None)),
    *(_suite(abstain=flag) for flag in (False, 0, 1, "yes", "no", "OFF", " no", "maybe", 0.0, 1.0)),
    *(_suite(abstain=flag) for flag in (2, 2.0, 1.5, None, [], "n", "F", "T", "")),
    _suite(id=5, query=None, x=1, allowed_path_prefixes="abc", expected_paths=[1, "a", None]),
    _suite(id=" \u3000"),
    _suite(query=""),
    _suite(allowed_path_prefixes=[]),
    _suite(allowed_path_prefixes=[_PREFIX, "/etc/"]),
    _suite(expected_paths=[]),
    _suite(forbidden_paths=[_A]),
    _suite(expected_paths=["/etc/SKILL.md"]),
    _suite(forbidden_paths=[f"{_PREFIX}web/README.md"]),
    _suite(forbidden_paths=["/skills/standard/recon/SKILL.md"]),
    json.dumps({"version": 1, "cases": [_CASE, _CASE]}),
    json.dumps({"version": 1, "cases": []}),
    json.dumps({"version": 1, "cases": {}}),
    json.dumps({"version": 1, "cases": [1, {"id": ""}], "z": 1}),
    '{"version": 2, "version": 1, "cases": [NaN]}',
    "[]",
    "{}",
    "null",
]
_INVALID_JSON = ["", "{bad", '{"version": 1} x', "\ufeff{}"]
_HITS: list[dict[str, list[Any]]] = [
    {"ssrf": [{"path": _B}, {"path": _A}], "xss": [], "wedding": []},
    {"ssrf": [{"path": _A}], "xss": [{"path": _C, "score": 1}], "wedding": [{"path": _A}]},
    {"ssrf": [{"path": _C}] * 3 + [{"path": _B}, {"path": _A}], "xss": [{"path": _C}]},
    {},
    {"ssrf": [{"path": "/skills/private/secret/SKILL.md"}]},
    {"ssrf": [{"path": _A}, {}]},
    {"xss": [{"path": 5}]},
]
_BODIES = {_A: {"body": "\u00e9vidence"}, _B: {"body": 7}, _C: None}
_LATENCY = re.compile(r'("(?:p95_latency_ms|latency_ms)": )[\d.e-]+')


class _Backend:
    def __init__(self, hits: dict[str, list[Any]]) -> None:
        self.hits = hits
        self.calls: list[Any] = []

    def find_skill(self, *, query: str, limit: int, allowed_path_prefixes: list[str]) -> Any:
        self.calls.append(["find", query, limit, allowed_path_prefixes])
        return self.hits.get(query, [])

    def load_skill(self, path: str, *, allowed_path_prefixes: list[str]) -> Any:
        self.calls.append(["load", path, allowed_path_prefixes])
        return _BODIES[path]


def _validate(text: str) -> dict[str, Any]:
    try:
        suite = evaluation.EvaluationSuite.model_validate_json(text)
    except ValidationError as error:
        return {
            "errors": [[".".join(map(str, item["loc"])), item["msg"]] for item in error.errors()]
        }
    return {"suite": suite.model_dump(mode="json")}


def _evaluate(hits: dict[str, list[Any]]) -> dict[str, Any]:
    backend = _Backend(hits)
    suite = evaluation.EvaluationSuite.model_validate(_SUITE)
    try:
        report = evaluation.evaluate_suite(backend, suite, source_revision="abc123")
        outcome = {"report": _LATENCY.sub(r"\g<1>0.0", report.model_dump_json(indent=2))}
    except ValueError as error:
        outcome = {"error": str(error)}
    return outcome | {"calls": backend.calls}


def _percentiles() -> list[Any]:
    lists = [[], [3.5], [2.0, 1.0], [float(n) for n in range(19)], [float(n) for n in range(40)]]
    return [[values, evaluation._percentile_95(tuple(values))] for values in lists]


#: Replies of the service: status and body, one after the other.
_HIT = json.dumps({"hits": [{"path": _A}]})
_COMMANDS: list[dict[str, Any]] = [
    {"args": ["<dataset>", "--skills-root", "<skills>", "--source-revision", "r", "--check"]},
    {"args": ["<dataset>", "--skills-root", "<root>", "--source-revision", "r"]},
    {"args": ["<dataset>"]},
    {"args": ["<root>/none.json", "--skills-root", "<skills>", "--source-revision", "r"]},
    {
        "args": [
            "<dataset>",
            "--skills-root=<skills>",
            "--source-rev",
            "r\u00e9",
            "--url",
            "<url>/",
        ],
        "env": {"SKILLOGY_API_KEY": "from-env"},
        "replies": [
            [200, _HIT],
            [200, json.dumps({"props": {"body": "\u00e9vidence"}})],
            [404, '{"detail": "none"}'],
            [200, json.dumps({"hits": [{"path": _B}]})],
            [404, '{"detail": "none"}'],
        ],
    },
    {
        "args": [
            "<dataset>",
            "--skills-root=<skills>",
            "--source-revision=r",
            "--api-key",
            "given",
        ],
        "env": {"SKILLOGY_API_KEY": "from-env", "DECEPTICON_SKILLOGY_URL": "<url>"},
        "replies": [[200, '{"hits": null}']] * 2 + [[200, _HIT], [200, '{"props": null}']],
    },
    {
        "args": ["<dataset>", "--skills-root=<skills>", "--source-revision=r", "--url=<url>"],
        "replies": [[400, "no query"]],
    },
    {
        "args": ["<dataset>", "--skills-root=<skills>", "--source-revision=r", "--url=<url>"],
        "replies": [[200, _HIT], [503, "busy"]],
    },
    {
        "args": ["<dataset>", "--skills-root=<skills>", "--source-revision=r", "--url=<url>"],
        "replies": [[200, '{"hits": ["text"]}']],
    },
]


class _Service:
    """A loopback service that gives the recorded replies."""

    def __init__(self, replies: list[Any]) -> None:
        self.requests: list[Any] = []
        waiting = list(replies)
        requests = self.requests

        class Handler(BaseHTTPRequestHandler):
            def do_POST(self) -> None:
                body = self.rfile.read(int(self.headers["Content-Length"]))
                requests.append([self.path, self.headers.get("Authorization"), json.loads(body)])
                status, text = waiting.pop(0)
                self.send_response(status)
                self.send_header("Content-Length", str(len(text.encode())))
                self.end_headers()
                self.wfile.write(text.encode())

            def log_message(self, format: str, *args: Any) -> None:
                return

        self.server = HTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_port}"

    def __enter__(self) -> _Service:
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        return self

    def __exit__(self, *_: object) -> None:
        self.server.shutdown()
        self.server.server_close()


def _run(command: dict[str, Any]) -> dict[str, Any]:
    out, err = io.StringIO(), io.StringIO()
    with tempfile.TemporaryDirectory() as root, _Service(command.get("replies", [])) as service:
        for path in (_A, _B, _C):
            skill = Path(root, "tree", path.removeprefix("/skills/"))
            skill.parent.mkdir(parents=True)
            skill.touch()
        dataset = Path(root, "cases.json")
        dataset.write_text(json.dumps(_SUITE), encoding="utf-8")
        places = {"<root>": root, "<dataset>": str(dataset), "<url>": service.url}
        places["<skills>"] = str(Path(root, "tree"))

        def fill(text: str) -> str:
            for name, place in places.items():
                text = text.replace(name, place)
            return text

        env = {name: fill(value) for name, value in command.get("env", {}).items()}
        env |= {"COLUMNS": "80", "NO_PROXY": "127.0.0.1"}
        argv = ["skillogy_evaluation", *map(fill, command["args"])]
        with (
            mock.patch.object(sys, "argv", argv),
            mock.patch.dict("os.environ", env, clear=True),
            contextlib.redirect_stdout(out),
            contextlib.redirect_stderr(err),
        ):
            try:
                code: Any = evaluation.main()
            except SystemExit as stop:
                code = stop.code
            except Exception as error:  # Python shows a traceback and exits with 1
                code = 1
                err.write(f"{type(error).__name__}: {error}\n")
        return {
            "code": code,
            "stdout": _LATENCY.sub(r"\g<1>0.0", out.getvalue()),
            "stderr": err.getvalue().replace(root, "<root>"),
            "requests": service.requests,
        }


def _help() -> str:
    out = io.StringIO()
    with (
        mock.patch.object(sys, "argv", ["skillogy_evaluation", "--help"]),
        mock.patch.dict("os.environ", {"COLUMNS": "80"}),
        contextlib.redirect_stdout(out),
        contextlib.suppress(SystemExit),
    ):
        evaluation.main()
    return out.getvalue()


def _record() -> dict[str, Any]:
    recorded = {
        "datasets": [{"text": text} | _validate(text) for text in _DATASETS],
        "invalid_json": [
            {"text": text, "count": len(_validate(text)["errors"])} for text in _INVALID_JSON
        ],
        "suite": _SUITE,
        "bodies": _BODIES,
        "evaluations": [{"hits": hits} | _evaluate(hits) for hits in _HITS],
        "percentiles": _percentiles(),
        "commands": [command | {"expected": _run(command)} for command in _COMMANDS],
    }
    return json.loads(json.dumps(recorded))


def test_rust_fixture_matches_python() -> None:
    assert _record() == read_fixture(_FIXTURE)


def test_rust_help_matches_python() -> None:
    assert _help() == _HELP.read_text(encoding="utf-8")


if __name__ == "__main__":
    write_fixture(_FIXTURE, _record())
    _HELP.write_text(_help(), encoding="utf-8")
