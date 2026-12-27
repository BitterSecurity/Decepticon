"""Keep ``containers/rea_service.py`` and its Rust port on the same calls.

Each case runs the real service with ``fake_rea.py`` as its ``node`` and records
the HTTP answers, the MCP messages the child received and the files it left. The
Rust runtime replays ``runtime/quantum-agent/fixtures/parity-units/rea_service.json``.

The service needs ``fastmcp==4.0.11``, as in ``containers/rea.Dockerfile``. The project
does not depend on it, so this test is skipped where it is not installed. To record
again, run ``python -m tests.unit.tools.test_rust_rea_service_parity`` from
``packages/decepticon`` in an environment that has it and ``uvicorn``.
"""

from __future__ import annotations

import http.client
import json
import os
import re
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any

import pytest

from tests.rust_fixtures import read_fixture, write_fixture

_ROOT = Path(__file__).resolve().parents[5]
_UNITS = _ROOT / "runtime/quantum-agent/fixtures/parity-units"
_FIXTURE = _UNITS / "rea_service.json"
_HEADERS = ("content-type", "allow", "location")


def _mask(text: str, root: Path, port: int) -> str:
    text = text.replace(str(root / "workspace"), "<workspace>").replace(str(root), "<root>")
    text = text.replace(f"127.0.0.1:{port}", "<host>")
    text = re.sub(r"run_[0-9a-f]{32}", "run_<id>", text)
    return re.sub(r"(decepticon-rea-(?:source|export)-)\w+", r"\1<id>", text)


def _request(step: dict[str, Any], port: int, root: Path) -> dict[str, Any]:
    for name, text in step.get("write", {}).items():
        (root / "workspace" / name).write_text(text, encoding="utf-8")
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=60)
    body = step.get("body")
    if isinstance(body, dict):
        body = json.dumps(body).replace("<workspace>", str(root / "workspace"))
    connection.request(step["method"], step["path"], body=body)
    reply = connection.getresponse()
    text = _mask(reply.read().decode(), root, port)
    headers = {
        name: _mask(value, root, port) for name in _HEADERS if (value := reply.getheader(name))
    }
    connection.close()
    return {"status": reply.status, "headers": headers, "body": text}


def _wait(port: int, process: subprocess.Popen[bytes]) -> bool:
    for _ in range(600):
        if process.poll() is not None:
            return False
        try:
            socket.create_connection(("127.0.0.1", port), timeout=1).close()
            return True
        except OSError:
            time.sleep(0.05)
    raise TimeoutError("the service did not start")


def _after(root: Path, port: int) -> list[list[str]]:
    """The stored files, sorted without the run ids, which are random."""
    files = (path for path in (root / "workspace/.analysis").rglob("*") if path.is_file())
    return sorted(
        [
            _mask(str(path.relative_to(root)), root, port),
            _mask(path.read_text(encoding="utf-8"), root, port),
        ]
        for path in files
    )


def _run(case: dict[str, Any], root: Path) -> dict[str, Any]:
    for name in ("workspace", "fake", "bin", "tmp"):
        (root / name).mkdir()
    for name, text in case.get("files", {}).items():
        path = root / "workspace" / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")
    (root / "fake/scenario.json").write_text(json.dumps(case["scenario"]), encoding="utf-8")
    shutil.copy(_UNITS / "fake_rea.py", root / "bin/node")
    (root / "bin/node").chmod(0o755)
    with socket.socket() as free:
        free.bind(("127.0.0.1", 0))
        port = free.getsockname()[1]
    env = os.environ | {
        "PATH": f"{root / 'bin'}:{os.environ['PATH']}",
        "PYTHONPATH": str(_ROOT / "containers"),
        "REA_WORKSPACE_ROOT": str(root / "workspace"),
        "REA_ENTRY_PATH": "/opt/entry.mjs",
        "FAKE_REA": str(root / "fake"),
        "TMPDIR": str(root / "tmp"),
    }
    command = [sys.executable, "-m", "uvicorn", "rea_service:app", "--port", str(port)]
    with (root / "service.log").open("wb") as output:
        process = subprocess.Popen(command, env=env, stdout=output, stderr=output)
    try:
        started = _wait(port, process)
        steps = [_request(step, port, root) for step in case["steps"]] if started else []
    finally:
        process.send_signal(signal.SIGTERM)
        process.wait(timeout=30)
    log = (root / "fake/log.jsonl").read_text(encoding="utf-8")
    return {
        "started": started,
        "steps": steps,
        "log": [json.loads(_mask(line, root, port)) for line in log.splitlines()],
        "after": _after(root, port),
        "left_in_tmp": len(list((root / "tmp").iterdir())),
    }


def replay(recorded: dict[str, Any]) -> dict[str, Any]:
    cases = []
    for case in recorded["cases"]:
        with tempfile.TemporaryDirectory() as root:
            cases.append(case | {"expected": _run(case, Path(root).resolve())})
    return {"cases": cases}


def test_python_matches_the_recorded_service() -> None:
    pytest.importorskip("fastmcp")
    pytest.importorskip("uvicorn")
    recorded = read_fixture(_FIXTURE)
    assert replay(recorded) == recorded


if __name__ == "__main__":
    write_fixture(_FIXTURE, replay(read_fixture(_FIXTURE)))
