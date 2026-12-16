"""Status-only Blue observer checks against disposable local loopback services."""

import json
import os
import subprocess
import tempfile
import threading
import time
import unittest
from collections.abc import Iterator
from contextlib import ExitStack, contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SECRET = "never-echo-the-fixture"


@contextmanager
def receiver(label: str, calls: list[tuple[str, str]], replies: dict[str, object]) -> Iterator[str]:
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_args: object) -> None:
            return

        def do_GET(self) -> None:
            calls.append((label, self.path))
            reply = replies.get(self.path, 404)
            if reply == "redirect":
                self.send_response(307)
                self.send_header("Location", "/private")
                self.end_headers()
                return
            if reply == "delayed":
                time.sleep(4)
                return
            if isinstance(reply, int):
                self.send_error(reply, SECRET)
                return
            content = reply if isinstance(reply, bytes) else json.dumps(reply).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(content)))
            self.end_headers()
            try:
                self.wfile.write(content)
            except ConnectionError:
                return

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}"
        finally:
            server.shutdown()
            worker.join(timeout=3)


class BlueStatusTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        target = subprocess.check_output(
            ["scripts/dev-rust.sh", "--print-target-dir"], cwd=ROOT, text=True
        ).strip()
        cls.observer = Path(target) / "debug/blue_observer"
        if not cls.observer.is_file():
            raise FileNotFoundError("Build blue_observer before this check")

    def setUp(self) -> None:
        stack = ExitStack()
        self.addCleanup(stack.close)
        self.home = stack.enter_context(tempfile.TemporaryDirectory())
        self.calls: list[tuple[str, str]] = []
        self.sensor: dict[str, object] = {
            "/metrics": {"latest_seq": 7, "collector_available": True}
        }
        self.monitor: dict[str, object] = {"/metrics": {"watch_enabled": True}}
        sensor_url = stack.enter_context(receiver("sensor", self.calls, self.sensor))
        monitor_url = stack.enter_context(receiver("monitor", self.calls, self.monitor))
        trap_url = stack.enter_context(receiver("trap", self.calls, {}))
        self.env = {
            "HOME": self.home,
            "PATH": os.environ["PATH"],
            "BLUE_SENSOR_URL": sensor_url,
            "BLUE_MONITOR_URL": monitor_url,
            "HTTP_PROXY": trap_url,
            "ALL_PROXY": trap_url,
            "NO_PROXY": "",
        }

    def command(self, *args: str, code: int = 0, env: dict[str, str] | None = None) -> dict:
        result = subprocess.run(
            [self.observer, *args],
            cwd=self.home,
            env=env or self.env,
            capture_output=True,
            text=True,
            timeout=8,
            check=False,
        )
        self.assertEqual(result.returncode, code, result.stderr)
        self.assertNotIn(SECRET, result.stdout + result.stderr)
        self.assertFalse([call for call in self.calls if call[0] == "trap"])
        self.assertEqual(list(Path(self.home).iterdir()), [])
        if code:
            self.assertEqual(result.stdout, "")
            self.assertTrue(result.stderr.strip())
            return {"error": result.stderr.strip()}
        return json.loads(result.stdout)

    def test_status_is_filtered_and_skipped_lines_degrade_coverage(self) -> None:
        status = self.command("status")
        self.assertEqual(status["coverage_state"], "available")
        self.assertEqual(status["latest_seq"], 7)
        self.assertCountEqual(self.calls, [("sensor", "/metrics"), ("monitor", "/metrics")])
        self.sensor["/metrics"] = {
            "latest_seq": 7,
            "collector_available": True,
            "collector_long_lines_skipped_total": 3,
            "secret": SECRET,
        }
        status = self.command("status")
        self.assertEqual(status["coverage_state"], "degraded")
        self.assertEqual(status["collector_long_lines_skipped_total"], 3)
        self.assertNotIn("secret", status)

    def test_one_outage_keeps_valid_status_and_both_fail_closed(self) -> None:
        self.monitor["/metrics"] = 503
        status = self.command("status")
        self.assertTrue(status["sensor_available"])
        self.assertFalse(status["monitor_available"])
        self.assertEqual(status["monitor_error"], "Blue HTTP error")
        self.sensor["/metrics"] = 503
        self.assertIn("unavailable", self.command("status", code=1)["error"])

    def test_invalid_endpoints_redirects_and_large_bodies_fail_without_proxy(self) -> None:
        self.assertIn(
            "BLUE_SENSOR_URL",
            self.command(
                "status",
                code=1,
                env={**self.env, "BLUE_SENSOR_URL": SECRET, "BLUE_MONITOR_URL": SECRET},
            )["error"],
        )
        self.sensor["/metrics"] = "redirect"
        status = self.command("status")
        self.assertEqual(status["sensor_error"], "Blue HTTP error")
        self.assertNotIn(("sensor", "/private"), self.calls)
        self.sensor["/metrics"] = b"x" * (256 * 1024 + 1)
        self.assertEqual(self.command("status")["sensor_error"], "Blue response too large")
        self.sensor["/metrics"] = "delayed"
        self.assertEqual(self.command("status")["sensor_error"], "Blue request failed")

    def test_only_read_only_status_commands_are_admitted(self) -> None:
        self.assertEqual(
            self.command("red", "status"),
            {"mode": "red", "execution_enabled": False, "resume_enabled": False},
        )
        for args in (("run",), ("resume",), ("sources",), ("serve",), ("status", SECRET)):
            with self.subTest(args=args):
                self.command(*args, code=2)
        self.assertEqual(self.calls, [])


if __name__ == "__main__":
    unittest.main()
