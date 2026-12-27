"""Keep the corpus tools of ``telemetry-gateway`` and their Rust ports on the same results.

The Rust runtime replays ``fixtures/parity-units/telemetry_*.json``. To record
the results again, run
``python -m tests.unit.telemetry.test_rust_corpus_tools_parity`` from
``packages/decepticon`` and update the Rust port until its replay passes. All
requests go to a server on this machine that gives synthetic answers.
"""

from __future__ import annotations

import contextlib
import importlib.util
import io
import json
import os
import random
import sys
import tempfile
import threading
from collections.abc import Callable, Iterator
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from types import ModuleType
from typing import Any
from unittest import mock

import pytest

from tests.rust_fixtures import read_fixture, write_fixture

_ROOT = Path(__file__).resolve().parents[5]
_FIXTURES = _ROOT / "runtime/quantum-agent/fixtures/parity-units"
_SOURCE = _ROOT / "runtime/quantum-agent/src/telemetry_corpus"
_ORG = {"value": "Acme Corp", "type": "ORG"}
_CLEAN = {"identifying": False, "entity": "", "reason": "Only tools remain."}
_TARGET = {"identifying": True, "entity": "Acme Corp", "reason": "It is named."}


@contextlib.contextmanager
def _script(name: str, env: dict[str, str] | None = None) -> Iterator[ModuleType]:
    """Loads a script anew, because the dashboard reads its settings on import."""
    spec = importlib.util.spec_from_file_location(name, _ROOT / f"telemetry-gateway/{name}.py")
    assert spec and spec.loader
    module = importlib.util.module_from_spec(spec)
    settings = {"COLUMNS": "80", "NO_PROXY": "*", "no_proxy": "*"} | (env or {})
    with (
        mock.patch.dict(sys.modules, {name: module}),
        mock.patch.dict(os.environ, settings, clear=True),
    ):
        yield module


def _load(module: ModuleType) -> ModuleType:
    assert module.__spec__ and module.__spec__.loader
    module.__spec__.loader.exec_module(module)
    return module


# ── commands ─────────────────────────────────────────────────────────────────


class _Server(ThreadingHTTPServer):
    """Gives each request the first waiting answer that fits it."""

    daemon_threads = True

    def __init__(self, answers: list[dict[str, Any]]) -> None:
        super().__init__(("127.0.0.1", 0), _Handler)
        self.base = f"http://127.0.0.1:{self.server_address[1]}"
        self.lock = threading.Lock()
        self.waiting = [dict(answer) for answer in answers]
        self.requests: list[dict[str, Any]] = []

    def answer(self, request: dict[str, Any]) -> dict[str, Any]:
        with self.lock:
            self.requests.append(request)
            for answer in self.waiting:
                fits = all(part in request["body"] for part in answer.get("match", []))
                if fits and answer.get("path", request["path"]) == request["path"]:
                    if not answer.get("repeat"):
                        self.waiting.remove(answer)
                    return answer
        return {"status": 500, "body": "no answer"}


class _Handler(BaseHTTPRequestHandler):
    def _reply(self) -> None:
        server = self.server
        assert isinstance(server, _Server)
        length = int(self.headers.get("content-length", 0))
        answer = server.answer(
            {
                "method": self.command,
                "path": self.path,
                "authorization": self.headers.get("authorization"),
                "content_type": self.headers.get("content-type"),
                "body": self.rfile.read(length).decode(),
            }
        )
        body = answer.get("body", "").encode()
        self.send_response(answer.get("status", 200))
        if "location" in answer:
            self.send_header("location", answer["location"].replace("{base}", server.base))
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    do_GET = do_POST = do_PATCH = _reply

    def log_message(self, format: str, *args: Any) -> None:
        pass


def _execute(command: dict[str, Any], env: dict[str, str], args: list[str]) -> int:
    name = command["script"]
    try:
        with _script(name, env) as module, mock.patch.object(sys, "argv", [_PROGRAMS[name], *args]):
            _load(module)
            if "page" in command:
                module._PAGE = command["page"]
            return module.main() if name == "build_dashboard" else module.main(args)
    except SystemExit as stop:
        return int(stop.code or 0)
    except Exception as error:
        print(f"{type(error).__name__}: {error}", file=sys.stderr)
        return 1


_PROGRAMS = {
    "export_corpus": "telemetry_export_corpus",
    "redact_corpus": "telemetry_redact_corpus",
    "build_dashboard": "telemetry_build_dashboard",
}


def _run(command: dict[str, Any]) -> dict[str, Any]:
    server = _Server(command.get("answers", []))
    threading.Thread(target=server.serve_forever, args=(0.01,), daemon=True).start()
    out, err = io.StringIO(), io.StringIO()
    stdin = io.TextIOWrapper(io.BytesIO(command.get("stdin", "").encode()), encoding="utf-8")
    with tempfile.TemporaryDirectory() as tmp:

        def fill(text: str) -> str:
            return text.replace("{base}", server.base).replace("{tmp}", tmp)

        for name, text in command.get("files", {}).items():
            Path(tmp, name).write_text(text, encoding="utf-8", newline="")
        env = {name: fill(value) for name, value in command.get("env", {}).items()}
        with (
            contextlib.redirect_stdout(out),
            contextlib.redirect_stderr(err),
            mock.patch.object(sys, "stdin", stdin),
        ):
            code = _execute(command, env, [fill(arg) for arg in command.get("args", [])])
        files = {
            path.name: path.read_text(encoding="utf-8")
            for path in sorted(Path(tmp).iterdir())
            if path.name not in command.get("files", {})
        }
        server.shutdown()
        server.server_close()

        def clear(text: str) -> str:
            return text.replace(server.base, "{base}").replace(tmp, "{tmp}")

        return _result(command, code, clear(out.getvalue()), clear(err.getvalue()), files) | {
            "requests": _requests(command, server.requests)
        }


def _result(
    command: dict[str, Any], code: int, out: str, err: str, files: dict[str, str]
) -> dict[str, Any]:
    if command.get("unordered"):
        # Threads finish in any order, so only the set of lines is recorded.
        out, files = _sorted(out), {name: _sorted(text) for name, text in files.items()}
        err = "".join(line for line in err.splitlines(True) if not line.startswith("  10/"))
    return {"code": code, "stdout": out, "stderr": err, "files": files}


def _sorted(text: str) -> str:
    return "\n".join(sorted(text.split("\n")))


def _requests(command: dict[str, Any], requests: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """The requests without the long texts that ``_bundled`` compares anyway."""
    for request in requests:
        for name, prompt in _PROMPTS.items():
            request["body"] = request["body"].replace(json.dumps(prompt), f'"<{name}>"')
        if request["path"].endswith("/insights/") and not command.get("bodies"):
            request["body"] = "<insight>"
    if command.get("unordered"):
        requests.sort(key=lambda request: request["body"])
    return requests


_PROMPTS: dict[str, str] = {}


# ── export ───────────────────────────────────────────────────────────────────

_POSTHOG = {
    "POSTHOG_CLI_API_KEY": "personal",
    "POSTHOG_CLI_PROJECT_ID": "7",
    "POSTHOG_HOST": "{base}",
}


def _row(session: Any, step: Any, at: Any, text: Any = "hi", install: Any = "i1") -> list[Any]:
    return [session, step, "agent", "recon", "", text, "", None, install, at]


def _pages(*pages: Any) -> list[dict[str, Any]]:
    return [{"body": json.dumps({"results": page})} for page in pages]


def _export(name: str, *pages: Any, **settings: Any) -> dict[str, Any]:
    return {
        "name": name,
        "script": "export_corpus",
        "page": 3,
        "env": _POSTHOG,
        "answers": _pages(*pages),
    } | settings


_T = "2026-01-02T03:04:05"
_EXPORTS = [
    _export("one short page", [_row("s2", 1, f"{_T}Z"), _row("s1", "0", f"{_T}Z", "<ORG_1> 한글")]),
    _export(
        "pages that overlap",
        [_row("s1", 2, f"{_T}.1Z"), _row("s1", 1, f"{_T}.2Z"), _row("s1", 3, f"{_T}.3Z")],
        [_row("s1", 3, f"{_T}.3Z"), _row("s1", 0, f"{_T}.4Z"), _row("s0", 0, f"{_T}.5Z")],
        [_row("s0", 0, f"{_T}.5Z")],
    ),
    _export(
        "page at one time",
        *[[_row("s1", step, f"{_T}.999500+02:00") for step in range(3)]] * 2,
        [],
    ),
    _export("real page size", [], page=10_000),
    _export("since a day", [], args=["--since-hours", "24"]),
    _export("since zero", [], args=["--since-hours", "0"]),
    _export("since the future", [], args=["--since-hours=-5"]),
    _export("to a file", [_row("s1", 1, _T)], args=["--out", "{tmp}/corpus.jsonl"]),
    _export("to a missing directory", [_row("s1", 1, _T)], args=["--out", "{tmp}/no/corpus"]),
    _export(
        "odd cells",
        [
            _row(None, None, 1, None, None),
            _row("", " 2.9 ", 2, 0, ""),
        ],
        page=9,
    ),
    _export(
        "odd steps",
        [
            _row("s", step, 1, str(step))
            for step in ("x", "-1", -2.5, "nan", True, "1_0", [1], {}, "", "1e3", -0.5, "٣", 2**70)
        ],
        page=99,
    ),
    _export("sessions of any type", [_row(s, 1, 1) for s in (10, 9, "a", 1.5, [1], True)], page=99),
    _export("same session twice", [_row("s", 1, 1, "x", "b"), _row("s", 1, 1, "y", "a")]),
    _export("short row", [["s1", 1, "agent"], []], page=9),
    _export("long row", [_row("s1", 1, 1) + ["more", "cells"]], page=9),
    _export("infinite step", [_row("s", "inf", 1)], page=9),
    _export("huge step", [_row("s", 10**400, 1)], page=9),
    _export("row is a number", [5]),
    _export("row is empty", [[], [], []]),
    _export("results null", None),
    _export("results a number", 5),
    _export("no results", answers=[{"body": "{}"}]),
    _export("reply is a list", answers=[{"body": "[]"}]),
    _export("reply is no json", answers=[{"body": "<html>"}]),
    _export("refused", answers=[{"status": 401, "body": "{}"}]),
    _export("server error later", [_row("s", n, n) for n in range(3)]),
    _export(
        "moved",
        answers=[{"status": 302, "location": "/new?x=1"}, *_pages([_row("s", 1, 1)])],
    ),
    _export("moved for good", answers=[{"status": 308, "location": "/new"}, *_pages([])]),
    _export("moved nowhere", answers=[{"status": 301}]),
    _export("moved to a file", answers=[{"status": 303, "location": "file:///x"}]),
    _export("in a circle", answers=[{"status": 302, "location": "/", "repeat": True}]),
    _export("host with slashes", [], env=_POSTHOG | {"POSTHOG_HOST": "{base}//"}),
    _export("empty host", env=_POSTHOG | {"POSTHOG_HOST": ""}),
    _export("host without scheme", env=_POSTHOG | {"POSTHOG_HOST": "posthog.test/x"}),
    _export("host with another scheme", env=_POSTHOG | {"POSTHOG_HOST": "gopher://x"}),
    _export("closed port", env=_POSTHOG | {"POSTHOG_HOST": "http://127.0.0.1:1"}),
    _export("no key", env={"POSTHOG_CLI_PROJECT_ID": "7"}),
    _export("empty project", env=_POSTHOG | {"POSTHOG_CLI_PROJECT_ID": ""}),
    _export("bad number", args=["--since-hours", "day"]),
    _export("unknown option", args=["--all"]),
    _export("help", args=["--help"]),
    _export("self-test", args=["--self-test"], env={}),
]
_TIMESTAMPS = [
    *(
        f"{_T}{end}"
        for end in ("Z", "z", "", ".5Z", ".999999Z", ".1234567Z", ".Z", "+0530", "-23:59")
    ),
    *(f"{_T}{end}" for end in ("+24:00", "+05", "+05:3", "+05:30:15", "+053015", "+05:3015", " Z")),
    *(f"{_T}{end}" for end in ("+05:30:15.25", "Zx", "\n", ".123456+00:00")),
    "2026-01-02 03:04:05",
    "2026-01-02  3:4:5",
    "2026-01-02 03:04:05.5",
    "2026-01-02 03:04:05Z",
    "2026-1-2t3:4:5Z",
    "2026-12-31T23:59:59.999Z",
    "2026-02-29T00:00:00Z",
    "2028-02-29T23:59:59.9995Z",
    "2026-01-02T24:00:00Z",
    "2026-01-02T23:59:60Z",
    "2026-01-02T23:60:00Z",
    "2026-13-02T00:00:00Z",
    "2026-00-02T00:00:00Z",
    "0000-01-02T00:00:00Z",
    "26-01-02T00:00:00Z",
    "2026-01- 2T00:00:00Z",
    "1767323045",
    "",
]


def _record_export() -> dict[str, Any]:
    with _script("export_corpus") as module:
        _load(module)
        bumped = [[text, module._bump_ms(text)] for text in _TIMESTAMPS]
    return {
        "timestamps": bumped,
        "commands": [command | {"expected": _run(command)} for command in _EXPORTS],
    }


# ── dashboard ────────────────────────────────────────────────────────────────


def _dashboard(name: str, *answers: dict[str, Any], **settings: Any) -> dict[str, Any]:
    return {
        "name": name,
        "script": "build_dashboard",
        "env": _POSTHOG,
        "answers": [_json(answer) for answer in answers],
    } | settings


def _json(answer: Any) -> dict[str, Any]:
    return answer if "status" in answer else {"body": json.dumps(answer)}


_BUILT = [{"id": 5}, *({"id": 100 + number} for number in range(17))]
_FULL = {"name": "Decepticon", "tiles": [{}] * 17}
_OLD = _POSTHOG | {"OLD_DASHBOARD_ID": "3"}
_EMPTY = {"status": 200, "body": ""}
_DASHBOARDS = [
    _dashboard("built", *_BUILT, _FULL, bodies=True),
    _dashboard("too few tiles", *_BUILT, {"tiles": [{}] * 16}),
    _dashboard("ids of any type", {"id": "a/b"}, *[{}] * 17, _FULL | {"name": None}),
    _dashboard(
        "old one retired",
        {"tiles": [{"insight": {"id": 8}}, {"insight": None}, {}, {"insight": {"id": 0}}]},
        _EMPTY,
        _EMPTY,
        *_BUILT,
        _FULL,
        env=_OLD,
    ),
    _dashboard("old one without tiles", {}, _EMPTY, *_BUILT, _FULL, env=_OLD),
    _dashboard("old one gone", {"status": 404}, *_BUILT, _FULL, env=_OLD),
    _dashboard("old tile is text", {"tiles": ["x"]}, *_BUILT, _FULL, env=_OLD),
    _dashboard(
        "old one moved",
        {"status": 307, "location": "/moved"},
        {"tiles": [{"insight": {"id": 8}}]},
        {"status": 302, "location": "/elsewhere"},
        *_BUILT,
        _FULL,
        env=_OLD,
    ),
    _dashboard("no id", {"name": "x"}),
    _dashboard("insight refused", *_BUILT[:3], {"status": 403}),
    _dashboard("not found again", *_BUILT, {"status": 404}),
    _dashboard("no project", env={"POSTHOG_CLI_API_KEY": "x"}),
    _dashboard("no key", env={"POSTHOG_CLI_PROJECT_ID": "7"}),
]
_QUERIES = [
    "SELECT 1",
    "SELECT 1 FROM events",
    "SELECT 1 FROM events\n",
    "SELECT 1 FROM events WHERE a",
    "SELECT 1 FROM events \n\t WHERE\n a FROM events GROUP BY b",
    "SELECT 1 FROM (SELECT 2 FROM events) x",
    "SELECT 1 FROM events_old",
    "SELECT 1 FROM events WHERE",
    "SELECT 1 FROM events where a",
    "SELECT 1 FROM events, FROM events x",
]


def _filtered(module: ModuleType, query: str) -> dict[str, str]:
    try:
        return {"query": query, "result": module.exclude_test_data(query)}
    except AssertionError as error:
        return {"query": query, "error": str(error)}


def _insights() -> list[dict[str, str]]:
    with _script("build_dashboard", _POSTHOG) as module:
        return [
            {"name": name, "description": description, "query": query}
            for name, description, query in _load(module).INSIGHTS
        ]


def _record_dashboard() -> dict[str, Any]:
    with _script("build_dashboard", _POSTHOG) as module:
        _load(module)
        queries = [_filtered(module, query) for query in _QUERIES]
    return {
        "queries": queries,
        "commands": [command | {"expected": _run(command)} for command in _DASHBOARDS],
    }


# ── redaction ────────────────────────────────────────────────────────────────

_LLM_URL = "DECEPTICON_LLM__PROXY_URL"
_LLM = {
    _LLM_URL: "{base}/",
    "DECEPTICON_LLM__PROXY_API_KEY": "local",
}
_FIND, _VERIFY = "You find identifiers", "You audit de-identified"


def _chat(content: Any) -> str:
    text = content if content is None or isinstance(content, str) else json.dumps(content)
    return json.dumps({"choices": [{"message": {"content": text}}]})


def _answer(prompt: str, content: Any, *match: str, repeat: bool = True) -> dict[str, Any]:
    return {"match": [prompt, *match], "body": _chat(content), "repeat": repeat}


def _lines(*trajectories: Any) -> str:
    return "".join(json.dumps(item, ensure_ascii=False) + "\n" for item in trajectories)


def _trajectory(text: str, **fields: Any) -> dict[str, Any]:
    return {"session_id": "s", "steps": [{"step": 0, "text": text, "tool": "bash"}]} | fields


_USUAL = [
    _answer(_FIND, {"identifiers": [_ORG]}, "Acme Corp"),
    _answer(_FIND, {"identifiers": []}),
    _answer(_VERIFY, _TARGET | {"entity": "Bolt"}, "Bolt"),
    _answer(_VERIFY, {}, "broken"),
    _answer(_VERIFY, _CLEAN),
]


def _redact(name: str, *trajectories: Any, **settings: Any) -> dict[str, Any]:
    return {
        "name": name,
        "script": "redact_corpus",
        "env": _LLM,
        "answers": _USUAL,
        "stdin": _lines(*trajectories),
        "unordered": True,
    } | settings


_KEEP = ["--quarantine", "{tmp}/quarantine"]
_REDACTIONS = [
    _redact("clean", _trajectory("nmap at Acme Corp, 한글 \u2028 <ORG_4>", n_steps=1.50)),
    _redact(
        "all kinds of ends",
        _trajectory("Acme Corp"),
        _trajectory("Bolt at Acme Corp", _quarantine_reason="old", last=1),
        _trajectory("Bolt"),
        _trajectory("Bolt again"),
        _trajectory("broken"),
        _trajectory("broken Acme Corp"),
        _trajectory("  "),
        args=["--workers", "1", "--out", "{tmp}/clean", *_KEEP],
    ),
    _redact(
        "from a file",
        files={"corpus": "\r\n" + _lines(_trajectory("one")) + "  \n" + _lines(_trajectory("two"))},
        args=["--in", "{tmp}/corpus", "--out", "{tmp}/clean"],
    ),
    _redact(
        "a sixteenth",
        *(_trajectory(f"step {number}") for number in range(15)),
        _trajectory("Bolt"),
        args=["--workers", "3"],
    ),
    _redact("windows", _trajectory("see Acme Corp and " + "x" * 30), args=["--window", "20"]),
    _redact(
        "windows one by one",
        _trajectory("Acme Corp", steps=[{"text": "Acme Corp"}, {"observation": "at Acme Corp"}]),
        args=["--window", "12", "--window-workers", "0"],
    ),
    _redact("name cut by a window", _trajectory("123456 Acme Corp"), args=["--window", "10"]),
    _redact("window zero", _trajectory("a"), args=["--window", "0", *_KEEP]),
    _redact("window negative", _trajectory("a"), args=["--window=-1"]),
    _redact("limit", *map(_trajectory, "abc"), args=["--limit", "2"]),
    _redact("limit from the end", *map(_trajectory, "abc"), args=["--limit=-1"]),
    _redact("limit beyond the start", *map(_trajectory, "abc"), args=["--limit=-9"]),
    _redact("limit zero", *map(_trajectory, "abc"), args=["--limit", "0"]),
    _redact("nothing"),
    _redact("no trajectory", [1], args=_KEEP),
    _redact("no trajectory and no quarantine", [1], "text", 5, None, args=["--workers", "1"]),
    _redact("no steps", {}, {"steps": None}, {"steps": 5}, args=["--workers", "1", *_KEEP]),
    _redact("numbers survive", _trajectory("a", a=1e400, b=1.0, c=10**30, d=[True, None, {}])),
    _redact("model name", _trajectory("a"), env=_LLM | {"REDACT_MODEL": "local/m"}),
    _redact("no workers", _trajectory("a"), args=["--workers", "0", "--out", "{tmp}/clean"]),
    _redact("bad line", stdin='{"steps": []}\n{"steps": \n'),
    _redact("missing file", args=["--in", "{tmp}/corpus"]),
    _redact("missing directory", _trajectory("a"), args=["--out", "{tmp}/no/clean"]),
    _redact("missing quarantine", _trajectory("a"), args=["--quarantine", "{tmp}/no/q"]),
    _redact("server error", _trajectory("a"), answers=[], args=_KEEP),
    _redact("reply is no json", _trajectory("a"), answers=[{"body": "<html>"}]),
    _redact("reply without choices", _trajectory("a"), answers=[{"body": "{}"}]),
    _redact("reply with no choice", _trajectory("a"), answers=[{"body": '{"choices": []}'}]),
    _redact("content null", _trajectory("a"), answers=[_answer(_FIND, None)]),
    _redact("content a list", _trajectory("a"), answers=[{"body": _chat("").replace('""', "[]")}]),
    _redact(
        "moved",
        _trajectory("a"),
        answers=[
            {"path": "/v1/chat/completions", "status": 301, "location": "/find"},
            {"path": "/find", "body": _chat({"identifiers": []})},
        ],
    ),
    _redact("closed port", _trajectory("a"), env=_LLM | {_LLM_URL: "http://127.0.0.1:1"}),
    _redact("url without scheme", _trajectory("a"), env=_LLM | {_LLM_URL: "proxy"}),
    _redact(
        "key with a line break",
        _trajectory("a"),
        env=_LLM | {"DECEPTICON_LLM__PROXY_API_KEY": "a\nb"},
    ),
    _redact("no url", env={"DECEPTICON_LLM__PROXY_API_KEY": "local"}),
    _redact("empty key", env=_LLM | {"DECEPTICON_LLM__PROXY_API_KEY": ""}),
    _redact("bad number", args=["--window", "big"]),
    _redact("help", args=["-h"]),
    _redact("self-test", args=["--self-test"], env={}),
]

_ANSWERS = [
    *('{"a": 1}', ' \n{"a": 1}\t\x1c', "[]", "5", '"x"', "null", "NaN", "", "   ", "{", "nope"),
    *(
        "```json\n{}\n```",
        "```{}```",
        "```\n{}",
        "```json {}```",
        "```JSON\n{}\n```",
        "```\n\n{}\n\n```",
    ),
    *(
        "```json\n{}\n``` \n",
        "``````",
        "```",
        "```a",
        "````{}````",
        "```json\n{}\n````",
        "{}```",
        "``{}``",
    ),
    *("text ```json\n{}\n```", "```json\n{}\n``` done", '{"a": 1} {"b": 2}', "{} junk", "junk {}"),
    *(
        '{"a": 1, "a": 1}',
        '{"a": {"b": 1, "b": 2}}',
        '[{"a": 1, "a": 2}, x',
        '[x, {"a": 1, "a": 2}]',
    ),
    *(
        '{"a": 1, "a": 2',
        '{"a": 1, "a": 2, }',
        '{"a": 1, "\\u0061": 2}',
        '{"a": {"a": 1}, "b": {"a": 1}}',
    ),
    *(
        '{"a": 1, "A": 2}',
        '{"": 1, "": 2}',
        '\ufeff{"a": 1}',
        "{'a': 1}",
        '{"a": "x\ny"}',
        '{"a": 1,}',
    ),
]
_IDENTIFIER_REPLIES = [
    {"identifiers": []},
    {"identifiers": [_ORG, _ORG]},
    {"identifiers": [_ORG, _ORG | {"type": "HOST"}]},
    {"identifiers": [_ORG, {"value": "Acme", "type": "HOST"}]},
    {"identifiers": [{"value": "acme corp", "type": "ORG"}]},
    {"identifiers": [{"value": "ORG", "type": "ORG"}]},
    {"identifiers": [{"value": "<ORG_7>", "type": "ORG"}]},
    {"identifiers": [{"value": "<ORG_7", "type": "ORG"}]},
    {"identifiers": [{"value": "<HOST_9> of Acme", "type": "HOST"}]},
    {"identifiers": [{"value": "at", "type": "ORG"}]},
    {"identifiers": [{"value": "한글이", "type": "PERSON"}]},
    {"identifiers": [{"value": "한글", "type": "PERSON"}]},
    {"identifiers": [{"value": " \u3000 ", "type": "PERSON"}]},
    {"identifiers": [{"value": "Corp\nroot", "type": "PERSON"}]},
    {"identifiers": [{"value": "Corp", "type": "ORG "}]},
    {"identifiers": [{"value": "root", "type": "PERSON"}, {"value": "oot", "type": "CRED"}]},
    {"identifiers": [{"value": "10.0.0.5", "type": "IP"}, {"value": "10.0", "type": "IP"}]},
    {"identifiers": [{"value": "nested", "type": "ORG"}]},
    {"identifiers": [{"value": "whole", "type": "ORG"}]},
]
_STEPS = [
    {
        "step": 0,
        "text": "Acme Corp at <HOST_9> of Acme <ORG_7> 한글이 \u3000  acme",
        "tool": "Acme Corp",
    },
    {"step": 1, "args_text": "root@10.0.0.5 -p root 10.0", "observation": "", "text": None},
]
_ODD_STEPS = [
    *([{"text": value}] for value in (5, 0, True, 1.5, ["whole"], [["whole"]], {"whole": 1})),
    [{"text": ["nested whole"], "observation": "whole nested"}],
    [{"text": {"whole": 1}, "observation": "whole"}],
    [{"text": 5, "observation": "whole nested"}],
    ["text"],
    [None],
    {"text": "whole"},
    "text",
    [[]],
    [{}],
]
_VERDICTS = [
    _CLEAN,
    _TARGET,
    *(_TARGET | {"entity": name} for name in ("<ORG_1>", "ORG_1", " <ORG_1> ", "<ORG_1", "ORG_1>")),
    *(
        _TARGET | {"entity": name}
        for name in ("<ORG_1> Ltd", "org_1", "<ORG_>", "ORG_٣", "<<ORG_1>>")
    ),
    _TARGET | {"entity": "\u3000"},
    _CLEAN | {"entity": " "},
    _CLEAN | {"entity": "\n"},
    _CLEAN | {"reason": "a\u2028b"},
    _CLEAN | {"reason": "a\rb"},
    [_CLEAN],
]


def _logged(
    module: ModuleType, chat: Callable[..., Any], calls: list[dict[str, Any]]
) -> Callable[..., Any]:
    """Notes each call and its answer up to the first one that fails.

    Python may or may not start later windows after a failure.
    """
    failed: set[str] = set()

    def ask(system: str, window: str, cfg: dict[str, Any]) -> Any:
        prompt = "find" if system == module.REDACT_SYSTEM else "verify"
        call: dict[str, Any] = {"prompt": prompt, "window": window, "answer": None}
        if prompt not in failed:
            calls.append(call)
        failed.add(prompt)
        raw, reply = chat(system, window, cfg)
        call["answer"] = raw
        result = reply()
        failed.discard(prompt)
        return result

    return ask


def _gate(
    module: ModuleType, trajectory: Any, window: int, chat: Callable[..., Any]
) -> dict[str, Any]:
    calls: list[dict[str, Any]] = []
    given = json.loads(json.dumps(trajectory))
    with mock.patch.object(module, "_chat", _logged(module, chat, calls)):
        redacted, verdict = _GATE[0](trajectory, {"window": window, "window_workers": 1})
    return {
        "trajectory": given,
        "window": window,
        "calls": calls,
        "redacted": None if redacted == given else redacted,
        "verdict": verdict,
    }


_GATE: list[Callable[..., Any]] = []


def _record_self_test() -> list[dict[str, Any]]:
    """The cases of the script's own ``--self-test``."""
    cases: list[dict[str, Any]] = []
    with _script("redact_corpus") as module, contextlib.redirect_stdout(io.StringIO()):
        _load(module)
        _GATE[:] = [module.redact_trajectory]

        def noted(trajectory: Any, cfg: dict[str, Any]) -> tuple[Any, str]:
            scripted = module._chat

            def chat(system: str, window: str, cfg: dict[str, Any]) -> tuple[Any, Any]:
                try:
                    reply = scripted(system, window, cfg)
                except Exception as error:
                    return None, mock.Mock(side_effect=error)
                return json.dumps(reply), lambda: reply

            case = _gate(module, trajectory, cfg["window"], chat)
            cases.append(case)
            redacted = case["trajectory"] if case["redacted"] is None else case["redacted"]
            return redacted, case["verdict"]

        with mock.patch.object(module, "redact_trajectory", noted):
            assert module._self_test() == 0
    return json.loads(json.dumps(cases))


def _text(value: Any) -> str:
    return value if isinstance(value, str) else json.dumps(value, ensure_ascii=False)


def _gate_cases(module: ModuleType) -> list[dict[str, Any]]:
    _GATE[:] = [module.redact_trajectory]

    def run(steps: Any, finds: Any, verifies: Any, window: int = 24_000) -> dict[str, Any]:
        def chat(system: str, _window: str, _cfg: dict[str, Any]) -> tuple[str, Any]:
            raw = _text(finds if system == module.REDACT_SYSTEM else verifies)
            return raw, lambda: module._parse_json(raw)

        return _gate(module, {"id": 1, "steps": steps, "n": 2}, window, chat)

    whole = {"identifiers": [{"value": "whole", "type": "ORG"}]}
    none: dict[str, Any] = {"identifiers": []}
    cases = [run(_STEPS, reply, _CLEAN) for reply in _IDENTIFIER_REPLIES]
    cases += [run(_STEPS, reply, _CLEAN) for reply in _ANSWERS]
    cases += [run(_STEPS, none, reply) for reply in [*_VERDICTS, *_ANSWERS]]
    cases += [run(steps, reply, _CLEAN) for steps in _ODD_STEPS for reply in (none, whole)]
    cases += [run(_STEPS, none, _CLEAN, window) for window in (1, 7, 40, 0, -3)]
    return cases + _random_gates(module)


_PIECES = [
    "corp",
    "corp-internal",
    "ORG",
    "<ORG_1>",
    "<IP_09>",
    "10.0.0.9",
    "é한",
    " ",
    "\n",
    "-",
    "aa",
]


def _random_steps(source: random.Random) -> list[dict[str, Any]]:
    def text() -> str:
        return "".join(source.choices(_PIECES, k=source.randint(0, 8)))

    fields = ("text", "args_text", "observation", "tool")
    return [
        {field: text() for field in fields if source.random() < 0.6}
        for _ in range(source.randint(1, 4))
    ]


def _random_identifiers(source: random.Random, windows: list[str]) -> list[dict[str, str]]:
    found = []
    for _ in range(source.randint(0, 4)):
        window = source.choice(windows)
        start = source.randrange(len(window))
        value = source.choice([window[start : start + source.randint(3, 9)], *_PIECES[:6]])
        found.append({"value": value, "type": source.choice(["ORG", "IP", "HOST"])})
    return found


def _random_gates(module: ModuleType) -> list[dict[str, Any]]:
    source = random.Random(20261227)
    cases = []
    while len(cases) < 150:
        steps, window = _random_steps(source), source.choice([6, 15, 24_000])

        def chat(system: str, text: str, _cfg: dict[str, Any]) -> tuple[str, Any]:
            if system == module.REDACT_SYSTEM:
                raw = json.dumps({"identifiers": _random_identifiers(source, [text])})
            else:
                raw = json.dumps(source.choice([_CLEAN] * 9 + [_TARGET]))
            return raw, lambda: module._parse_json(raw)

        cases.append(_gate(module, {"steps": steps}, window, chat))
    return cases


def _parsed(module: ModuleType, text: str) -> dict[str, Any]:
    try:
        return {"text": text, "value": json.dumps(module._parse_json(text))}
    except module._InvalidReply:
        return {"text": text, "error": "_InvalidReply"}
    except json.JSONDecodeError as error:
        return {"text": text, "error": f"JSONDecodeError: {error}"}


def _masked(module: ModuleType, steps: Any, identifiers: list[dict[str, str]]) -> dict[str, Any]:
    case: dict[str, Any] = {"steps": steps, "identifiers": identifiers}
    try:
        out, applied = module.apply_identifiers(steps, identifiers)
    except Exception as error:
        return case | {"error": type(error).__name__}
    return case | {"out": out, "applied": applied}


def _mask_cases(module: ModuleType) -> list[dict[str, Any]]:
    source = random.Random(4)
    corp = {"value": "corp", "type": "ORG"}
    numbers = ("0", "007", "9", "99", "1" + "0" * 40, "9" * 45, "٣", "1٩", "𝟗", "9" * 4301)
    cases = [
        *([{"text": f"<ORG_{number}> corp <ORG_1>"}] for number in numbers),
        [{"text": "<ORG_2><IP_5><org_9><ORG_><ORGA_8> corp"}],
        [{"text": "corp", "args_text": ["corp"]}],
        [{"text": "corp corporate corp"}],
        *_ODD_STEPS,
    ]
    kinds = [
        [corp],
        [corp, corp, {"value": "corporate", "type": "HOST"}],
        [{"value": "co", "type": "ORG"}, {"value": "<ORG_2>", "type": "ORG"}, corp],
    ]
    masked = [_masked(module, steps, kind) for steps in cases for kind in kinds]
    for _ in range(150):
        steps = _random_steps(source)
        windows = [window for window in module.text_windows(steps) if window]
        if windows:
            masked.append(_masked(module, steps, _random_identifiers(source, windows)))
    return masked


def _window_cases(module: ModuleType) -> list[dict[str, Any]]:
    steps = [
        {"text": "한글abc", "args_text": "", "observation": "de"},
        {"text": 123},
        {"tool": "x"},
    ]
    given = [steps, [], [{}], [{"text": "x" * 25}, {"text": "y"}], [{"text": [1, "a"]}]]
    return [
        {"steps": steps, "size": size, "windows": module.text_windows(steps, size)}
        for steps in given
        for size in (1, 2, 5, 7, 25, 1000)
    ]


def _record_redact() -> dict[str, Any]:
    with _script("redact_corpus") as module:
        _load(module)
        _PROMPTS.update(find=module.REDACT_SYSTEM, verify=module.VERIFY_SYSTEM)
        units = {
            "answers": [_parsed(module, text) for text in _ANSWERS],
            "windows": _window_cases(module),
            "masks": _mask_cases(module),
            "gate": _gate_cases(module),
        }
    recorded = units | {
        "commands": [command | {"expected": _run(command)} for command in _REDACTIONS]
    }
    return json.loads(json.dumps(recorded))


# ── recorded files ───────────────────────────────────────────────────────────


def _bundled() -> dict[str, str]:
    """Texts that the Rust commands contain."""
    with _script("redact_corpus") as module:
        _load(module)
        prompts = (module.REDACT_SYSTEM, module.VERIFY_SYSTEM)
    with _script("export_corpus") as module:
        _load(module)
        grouped = module.group_trajectories(module._SELF_TEST_ROWS)

    def help_text(script: str) -> str:
        return _run({"script": script, "args": ["--help"]})["stdout"]

    return {
        "redact/find.txt": prompts[0],
        "redact/verify.txt": prompts[1],
        "redact/self_test.jsonl": _lines(*_record_self_test()),
        "redact/help.txt": help_text("redact_corpus"),
        "export/help.txt": help_text("export_corpus"),
        "export/self_test.jsonl": _lines(*grouped),
        "dashboard/insights.json": json.dumps(_insights(), indent=1, ensure_ascii=False) + "\n",
    }


_RECORDS: dict[str, Callable[[], dict[str, Any]]] = {
    "telemetry_export": _record_export,
    "telemetry_dashboard": _record_dashboard,
    "telemetry_redact": _record_redact,
}


@pytest.mark.parametrize("name", _RECORDS)
def test_rust_fixture_matches_python(name: str) -> None:
    recorded = json.loads(json.dumps(_RECORDS[name]()))
    assert recorded == read_fixture(_FIXTURES / f"{name}.json")


def test_rust_texts_match_python() -> None:
    for name, text in _bundled().items():
        assert text == (_SOURCE / name).read_text(encoding="utf-8"), name


if __name__ == "__main__":
    for bundled_name, bundled_text in _bundled().items():
        (_SOURCE / bundled_name).write_text(bundled_text, encoding="utf-8")
    for fixture_name, record in _RECORDS.items():
        write_fixture(_FIXTURES / f"{fixture_name}.json", record())
