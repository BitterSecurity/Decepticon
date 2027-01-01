"""Cancel and timeout must not report a confirmed stop while leftover work continues.

The independent counter is written by a stub graph with no model
provider. HTTP 200 or run status alone is not proof that leftover
sync work has stopped.
"""

from __future__ import annotations

import json
import os
import socket
import subprocess
import sys
import time
import urllib.error
import urllib.request
from collections.abc import Iterator
from pathlib import Path

import pytest

pytestmark = [pytest.mark.integration, pytest.mark.slow]

REPO_ROOT = Path(__file__).resolve().parents[4]
PLUGINS_API = REPO_ROOT / "packages" / "decepticon" / "decepticon" / "server" / "plugins_api.py"
DECEPTICON_ROOT = REPO_ROOT / "packages" / "decepticon"
TICKS = 80
DELAY = 0.05
CONFIRM_SECS = "1"


def _free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def _http(
    method: str, url: str, body: dict | None = None, timeout: float = 30.0
) -> tuple[int, object]:
    data = None if body is None else json.dumps(body).encode()
    request = urllib.request.Request(
        url,
        data=data,
        method=method,
        headers={"Content-Type": "application/json"} if body is not None else {},
    )
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            raw = response.read()
            payload = json.loads(raw) if raw else None
            return response.status, payload
    except urllib.error.HTTPError as exc:
        raw = exc.read()
        try:
            payload = json.loads(raw) if raw else None
        except json.JSONDecodeError:
            payload = raw.decode("utf-8", "replace")
        return exc.code, payload


def _read_counter(path: Path) -> int:
    if not path.exists():
        return 0
    text = path.read_text(encoding="utf-8").strip()
    return int(text) if text else 0


def _wait_counter(path: Path, minimum: int, timeout: float = 10.0) -> int:
    deadline = time.time() + timeout
    while time.time() < deadline:
        value = _read_counter(path)
        if value >= minimum:
            return value
        time.sleep(0.05)
    raise AssertionError(f"counter did not reach {minimum}: {_read_counter(path)}")


def _write_sync_graph(directory: Path) -> None:
    (directory / "counter_sync.py").write_text(
        "\n".join(
            [
                "import os",
                "import time",
                "from pathlib import Path",
                "from typing import TypedDict",
                "from langgraph.graph import START, StateGraph",
                "COUNTER = Path(os.environ['ISSUE_2272_COUNTER'])",
                "TICKS = int(os.environ.get('ISSUE_2272_TICKS', '80'))",
                "DELAY = float(os.environ.get('ISSUE_2272_DELAY', '0.05'))",
                "class State(TypedDict):",
                "    n: int",
                "def work(state: State) -> State:",
                "    COUNTER.parent.mkdir(parents=True, exist_ok=True)",
                "    for i in range(TICKS):",
                "        COUNTER.write_text(str(i + 1), encoding='utf-8')",
                "        time.sleep(DELAY)",
                "    return {'n': TICKS}",
                "graph = StateGraph(State).add_node('work', work).add_edge(START, 'work').compile()",
                "",
            ]
        ),
        encoding="utf-8",
    )
    (directory / "langgraph.json").write_text(
        json.dumps(
            {
                "dependencies": [str(DECEPTICON_ROOT), "."],
                "graphs": {"counter": "./counter_sync.py:graph"},
                "http": {"app": f"{PLUGINS_API}:app"},
            }
        ),
        encoding="utf-8",
    )


class LangGraphServer:
    def __init__(self, directory: Path, extra_env: dict[str, str] | None = None) -> None:
        self.directory = directory
        self.port = _free_port()
        self.counter = directory / "counter.txt"
        self.extra_env = extra_env or {}
        self.process: subprocess.Popen[str] | None = None

    @property
    def base(self) -> str:
        return f"http://127.0.0.1:{self.port}"

    def start(self) -> None:
        env = os.environ.copy()
        env.pop("PYTHONPATH", None)
        env["ISSUE_2272_COUNTER"] = str(self.counter)
        env["ISSUE_2272_TICKS"] = str(TICKS)
        env["ISSUE_2272_DELAY"] = str(DELAY)
        env["DECEPTICON_CANCEL_CONFIRM_SECS"] = CONFIRM_SECS
        env.update(self.extra_env)
        log_path = self.directory / "langgraph.log"
        self.log_file = log_path.open("w", encoding="utf-8")
        self.process = subprocess.Popen(
            [
                sys.executable,
                "-m",
                "langgraph_cli",
                "dev",
                "--host",
                "127.0.0.1",
                "--port",
                str(self.port),
                "--no-browser",
                "--no-reload",
                "--allow-blocking",
                "--config",
                str(self.directory / "langgraph.json"),
            ],
            cwd=self.directory,
            env=env,
            stdout=self.log_file,
            stderr=subprocess.STDOUT,
            text=True,
        )
        deadline = time.time() + 45
        while time.time() < deadline:
            if self.process.poll() is not None:
                self.log_file.flush()
                raise AssertionError(
                    f"langgraph exited {self.process.returncode}: {log_path.read_text(encoding='utf-8')}"
                )
            try:
                status, _ = _http("GET", f"{self.base}/ok", timeout=1.0)
            except (urllib.error.URLError, TimeoutError, ConnectionError):
                time.sleep(0.2)
                continue
            if status == 200:
                return
            time.sleep(0.2)
        self.log_file.flush()
        raise AssertionError(
            f"langgraph did not become healthy: {log_path.read_text(encoding='utf-8')}"
        )

    def stop(self) -> None:
        if self.process is None:
            return
        if self.process.poll() is None:
            self.process.terminate()
            try:
                self.process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.wait(timeout=5)
        self.log_file.close()
        self.process = None

    def start_run(self) -> tuple[str, str]:
        status, thread = _http("POST", f"{self.base}/threads", {})
        assert status == 200, thread
        assert isinstance(thread, dict)
        thread_id = str(thread["thread_id"])
        status, run = _http(
            "POST",
            f"{self.base}/threads/{thread_id}/runs",
            {"assistant_id": "counter", "input": {"n": 0}},
        )
        assert status == 200, run
        assert isinstance(run, dict)
        return thread_id, str(run["run_id"])


@pytest.fixture
def sync_server(tmp_path: Path) -> Iterator[LangGraphServer]:
    _write_sync_graph(tmp_path)
    server = LangGraphServer(tmp_path)
    server.start()
    try:
        yield server
    finally:
        server.stop()


def _leftover_continued(counter: Path, ack: int, wait_s: float = 1.0) -> tuple[bool, int]:
    time.sleep(wait_s)
    after = _read_counter(counter)
    return after > ack, after


def test_sync_cancel_does_not_confirm_stop_while_leftover_continues(
    sync_server: LangGraphServer,
) -> None:
    thread_id, run_id = sync_server.start_run()
    _wait_counter(sync_server.counter, 3)
    started = time.time()
    status, _ = _http(
        "POST",
        f"{sync_server.base}/threads/{thread_id}/runs/{run_id}/cancel?wait=1&action=rollback",
        timeout=30.0,
    )
    elapsed = time.time() - started
    ack = _read_counter(sync_server.counter)
    leftover, after = _leftover_continued(sync_server.counter, ack)
    run_http, run_payload = _http("GET", f"{sync_server.base}/threads/{thread_id}/runs/{run_id}")
    if leftover:
        assert status != 200, (
            f"cancel reported confirmed stop while leftover continued: {ack} -> {after}"
        )
        assert status == 202
        if run_http == 200 and isinstance(run_payload, dict):
            assert run_payload.get("status") in {"pending", "running"}
    else:
        assert status == 200
    assert elapsed < 8.0, f"cancel wait exceeded deadline: {elapsed:.3f}s"


def test_sync_timeout_does_not_confirm_stop_while_leftover_continues(tmp_path: Path) -> None:
    _write_sync_graph(tmp_path)
    server = LangGraphServer(tmp_path, extra_env={"BG_JOB_TIMEOUT_SECS": "2"})
    server.start()
    try:
        thread_id, run_id = server.start_run()
        _wait_counter(server.counter, 3)
        deadline = time.time() + 8
        run_status = None
        run_http = None
        while time.time() < deadline:
            run_http, run = _http("GET", f"{server.base}/threads/{thread_id}/runs/{run_id}")
            if run_http == 200 and isinstance(run, dict):
                run_status = run.get("status")
                if run_status in {"timeout", "error", "success"}:
                    break
            time.sleep(0.1)
        ack = _read_counter(server.counter)
        leftover, after = _leftover_continued(server.counter, ack)
        if leftover:
            assert run_status != "timeout", (
                f"timeout reported confirmed stop while leftover continued: {ack} -> {after}"
            )
            assert run_http == 200
            assert run_status in {"pending", "running"}
        else:
            assert run_status == "timeout"
    finally:
        server.stop()


def test_thread_reuse_does_not_interrupt_later_run(sync_server: LangGraphServer) -> None:
    thread_a, run_a = sync_server.start_run()
    _wait_counter(sync_server.counter, 3)
    status_a, _ = _http(
        "POST",
        f"{sync_server.base}/threads/{thread_a}/runs/{run_a}/cancel?wait=1&action=rollback",
        timeout=30.0,
    )
    ack = _read_counter(sync_server.counter)
    leftover, after_cancel = _leftover_continued(sync_server.counter, ack)
    if leftover:
        assert status_a != 200, (
            f"run A cancel confirmed while leftover continued: {ack} -> {after_cancel}"
        )

    thread_b, run_b = sync_server.start_run()
    started_b = _read_counter(sync_server.counter)
    time.sleep(1.0)
    after_b = _read_counter(sync_server.counter)
    run_http, run_payload = _http("GET", f"{sync_server.base}/threads/{thread_b}/runs/{run_b}")
    assert after_b > started_b, (
        f"run B made no progress after A stop path: {started_b} -> {after_b}"
    )
    if run_http == 200 and isinstance(run_payload, dict):
        assert run_payload.get("status") in {"pending", "running", "success"}
    elif run_http == 404:
        raise AssertionError("run B disappeared after run A's stop path")


def test_cancel_wait_returns_within_deadline(sync_server: LangGraphServer) -> None:
    thread_id, run_id = sync_server.start_run()
    _wait_counter(sync_server.counter, 3)
    started = time.time()
    status, _ = _http(
        "POST",
        f"{sync_server.base}/threads/{thread_id}/runs/{run_id}/cancel?wait=1&action=rollback",
        timeout=30.0,
    )
    elapsed = time.time() - started
    ack = _read_counter(sync_server.counter)
    leftover, after = _leftover_continued(sync_server.counter, ack, wait_s=0.5)
    assert elapsed < 8.0, f"cancel wait had no deadline: {elapsed:.3f}s"
    if leftover:
        assert status == 202, f"cancel confirmed stop while leftover continued: {ack} -> {after}"
