"""Keep ``decepticon-cli schedule`` and its Rust port on the same calls.

The Rust runtime replays ``runtime/quantum-agent/fixtures/parity-units/cli_schedule.json``.
To record again, run ``python -m tests.unit.cli.test_rust_schedule_parity`` from
``packages/decepticon`` and update the Rust port until its replay passes.
"""

from __future__ import annotations

import contextlib
import io
import json
import os
import threading
from collections.abc import Iterator
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any
from unittest import mock

from decepticon.cli import schedule
from tests.rust_fixtures import read_fixture, write_fixture

_FIXTURE = (
    Path(__file__).resolve().parents[5]
    / "runtime/quantum-agent/fixtures/parity-units/cli_schedule.json"
)
_HEADERS = ("user-agent", "x-api-key", "content-type", "content-length", "accept")
_CREATE = ["create", "--assistant", "recon", "--schedule", "0 2 * * 1", "--prompt", "weekly recon"]
_WORK = ["--engagement", "acme", "--workspace", "/workspace/acme"]
_NEXT = "2026-11-16T02:00:00+00:00"
_CRON = {"cron_id": "c-1", "next_run_date": _NEXT}
_THREAD = {"thread_id": "t-new"}


def _reply(body: Any, status: int = 200) -> dict[str, Any]:
    text = body if isinstance(body, str) else json.dumps(body)
    return {"status": status, "reason": "Told", "body": text}


@contextlib.contextmanager
def _server(replies: list[dict[str, Any]], seen: list[dict[str, Any]]) -> Iterator[str]:
    left = iter(replies)

    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def _answer(self) -> None:
            body = self.rfile.read(int(self.headers.get("Content-Length") or 0)).decode()
            headers = {name: self.headers[name] for name in _HEADERS if name in self.headers}
            seen.append(
                {"method": self.command, "path": self.path, "headers": headers, "body": body}
            )
            reply = next(left)
            data = reply["body"].encode()
            self.send_response(reply["status"], reply["reason"])
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        do_POST = do_DELETE = _answer

        def log_message(self, format: str, *args: object) -> None:
            pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    thread = threading.Thread(target=server.serve_forever, args=(0.01,), daemon=True)
    thread.start()
    try:
        yield f"http://127.0.0.1:{server.server_port}"
    finally:
        server.shutdown()
        server.server_close()
        thread.join()


def _case(name: str, args: list[str], *replies: dict[str, Any], **env: str) -> dict[str, Any]:
    return {"name": name, "args": args, "env": env, "replies": list(replies)}


def _crons(count: int, first: int = 0) -> list[dict[str, Any]]:
    tag = {"mode": "campaign", "engagement": "acme", "workspace_path": None}
    return [
        {
            "cron_id": f"c-{at}",
            "assistant_id": "recon",
            "schedule": "0 2 * * 1",
            "thread_id": f"t-{at}",
            "next_run_date": _NEXT,
            "metadata": {"decepticon_schedule": tag} if at % 40 == 0 else {},
        }
        for at in range(first, first + count)
    ]


def _created() -> list[dict[str, Any]]:
    campaign = [*_CREATE, "--mode", "campaign"]
    return [
        _case("reassess has no thread", [*_CREATE, *_WORK], _reply(_CRON)),
        _case("campaign makes a thread", [*campaign, *_WORK], _reply(_THREAD), _reply(_CRON)),
        _case("campaign keeps a thread", [*campaign, "--thread", "t-old"], _reply(_CRON)),
        _case("reassess ignores a thread", [*_CREATE, "--thread", "t-old"], _reply(_CRON)),
        _case("thread is quoted", [*campaign, "--thread", "a/b ü?"], _reply(_CRON)),
        _case("thread of dots", [*campaign, "--thread", ".."], _reply(_CRON)),
        _case("empty thread", [*campaign, "--thread", ""], _reply(_CRON)),
        _case("thread id is a number", campaign, _reply({"thread_id": 7}), _reply(_CRON)),
        _case("no thread id", campaign, _reply({})),
        _case("multitask", [*_CREATE, "--multitask", "enqueue"], _reply(_CRON)),
        _case("empty options", [*_CREATE, "--engagement", "", "--workspace", ""], _reply(_CRON)),
        _case("engagement only", [*_CREATE, "--engagement", "acme"], _reply(_CRON)),
        _case(
            "other letters",
            ["create", "--assistant", "ré", "--schedule", "* * * * *", "--prompt", 'ü"\n\x7f😀'],
            _reply(_CRON),
        ),
        _case("end time", [*_CREATE, "--end-time", "2027-01-01T00:00:00Z"]),
        _case("end time of a campaign", [*campaign, "--end-time", "2027-01-01"], _reply(_THREAD)),
        _case("empty end time", [*_CREATE, "--end-time", ""], _reply(_CRON)),
        _case("no next run", _CREATE, _reply({"cron_id": "c-1"})),
        _case("no cron id", _CREATE, _reply({"next_run_date": _NEXT})),
        _case("cron is a list", _CREATE, _reply([])),
        _case("reply is not JSON", _CREATE, _reply("<html>")),
    ]


def _listed() -> list[dict[str, Any]]:
    tag = "decepticon_schedule"
    odd = [
        {"cron_id": "bare", "metadata": {tag: {}}},
        {"cron_id": "null", "assistant_id": None, "metadata": {tag: {"mode": None}}},
        {"cron_id": "text", "metadata": {tag: "reassess"}},
        {"cron_id": "none", "metadata": None},
        {"cron_id": "absent"},
    ]
    return [
        _case("list", ["list"], _reply(_crons(3))),
        _case("list nothing", ["list"], _reply([])),
        _case("list pages", ["list"], _reply(_crons(100)), _reply(_crons(30, 100))),
        _case("list full page", ["list"], _reply(_crons(100)), _reply([])),
        _case("list odd crons", ["list"], _reply(odd)),
        _case("list without an id", ["list"], _reply([{"metadata": {tag: {}}}])),
        _case("list metadata is a list", ["list"], _reply([{"metadata": [1]}])),
        _case("list of numbers", ["list"], _reply([1])),
        _case("list is null", ["list"], _reply(None)),
    ]


def _deleted() -> list[dict[str, Any]]:
    return [
        _case("delete", ["delete", "c-1"], _reply("", 204)),
        _case("delete quoted", ["delete", "a/ü"], _reply({"ok": True})),
        _case("delete dots", ["delete", "."], _reply("", 204)),
    ]


def _failed() -> list[dict[str, Any]]:
    cases = [
        _case(f"status {status}", ["list"], _reply({"detail": f"told {status}"}, status))
        for status in (400, 401, 403, 404, 409, 418, 422, 429, 500, 503)
    ]
    bodies = {
        "message": {"message": "m", "detail": "d"},
        "empty message": {"message": "", "error": "e"},
        "nested": {"error": {"message": "inner"}},
        "nested detail": {"error": {"detail": "inner"}},
        "number": {"detail": 7},
        "list": ["x"],
        "text": "plain text",
        "empty": "",
    }
    cases += [_case(f"error body {name}", ["list"], _reply(b, 422)) for name, b in bodies.items()]
    cases.append(_case("no reason", ["list"], {**_reply("", 422), "reason": ""}))
    cases.append(_case("redirect", ["list"], _reply([], 302)))
    return cases


def _configured() -> list[dict[str, Any]]:
    url = ["--url", "{url}/base/", "list"]
    keys = {
        "DECEPTICON_QUANTUM_API_TOKEN": " ",
        "LANGGRAPH_API_KEY": " 'key-b' ",
        "QUANTUM_AGENT_API_KEY": "key-c",
    }
    token = {"DECEPTICON_QUANTUM_API_TOKEN": " token "}
    # A name in the address makes it one that is not this installation's.
    remote = ["--url", "http://me@{host}", "list"]
    remote_token = {"DECEPTICON_QUANTUM_REMOTE_API_TOKEN": " remote "}
    return [
        _case("url option", url, _reply([]), DECEPTICON_API_URL="http://127.0.0.1:1"),
        _case("url without a scheme", ["--url", "", "list"]),
        _case("api key", ["list"], _reply([]), **keys),
        _case("api key of spaces", ["list"], _reply([]), LANGGRAPH_API_KEY="  "),
        _case("tracing key", ["list"], _reply([]), LANGSMITH_API_KEY="key-d"),
        _case("token", ["list"], _reply([]), **(keys | token)),
        _case("empty token file", ["list"], DECEPTICON_QUANTUM_API_TOKEN_FILE="/dev/null"),
        _case("no token file", ["list"], DECEPTICON_QUANTUM_API_TOKEN_FILE="/none/token"),
        _case("remote", remote, _reply([]), **token),
        _case("remote token", remote, _reply([]), **token, **remote_token),
        _case("proxies are ignored", ["list"], _reply([]), HTTP_PROXY="http://127.0.0.1:1"),
    ]


def _refused() -> list[dict[str, Any]]:
    usages: list[list[str]] = [
        [],
        ["--help"],
        ["create", "--help"],
        ["list", "-h"],
        ["delete", "-h"],
        ["nope"],
        ["create"],
        ["create", "--assistant", "a"],
        [*_CREATE, "--mode", "x"],
        [*_CREATE, "--multitask", "x"],
        ["delete"],
        ["list", "extra"],
        ["--url"],
    ]
    return [_case(f"usage {' '.join(args)}", args) for args in usages]


def _cases() -> list[dict[str, Any]]:
    return [*_created(), *_listed(), *_deleted(), *_failed(), *_configured(), *_refused()]


def _run(case: dict[str, Any]) -> dict[str, Any]:
    out, err, seen = io.StringIO(), io.StringIO(), []
    with _server(case["replies"], seen) as url:
        env = {"DECEPTICON_API_URL": url, "COLUMNS": "80"} | case["env"]
        host = url.removeprefix("http://")
        args = [arg.replace("{url}", url).replace("{host}", host) for arg in case["args"]]
        with (
            mock.patch.dict(os.environ, env, clear=True),
            contextlib.redirect_stdout(out),
            contextlib.redirect_stderr(err),
        ):
            try:
                code = schedule.main(args)
            except SystemExit as stop:
                code = stop.code
            except Exception as error:  # noqa: BLE001 — Python would print a traceback
                code = 1
                # orjson words these its own way.
                text = "<text>" if isinstance(error, json.JSONDecodeError) else error
                err.write(f"{type(error).__name__}: {text}\n")
    return {**case, "code": code, "out": out.getvalue(), "err": err.getvalue(), "requests": seen}


def replay() -> dict[str, Any]:
    return {"cases": [_run(case) for case in _cases()]}


def test_rust_schedule_fixture_matches_python() -> None:
    assert read_fixture(_FIXTURE) == replay()


if __name__ == "__main__":
    write_fixture(_FIXTURE, replay())
