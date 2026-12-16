"""Exercise blue_observer against disposable local services after scripts/dev-rust.sh build --locked --bin blue_observer."""

import http.client
import json
import os
import selectors
import subprocess
import tempfile
import threading
import time
import unittest
from collections.abc import Iterator
from contextlib import ExitStack, contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import urlsplit

ROOT = Path(__file__).resolve().parents[2]
PACKAGE = ROOT / "runtime/quantum-agent"
SECRET = "never-echo-the-fixture"
READ_ONLY = {"mode": "red", "execution_enabled": False, "resume_enabled": False}


@contextmanager
def receiver(
    label: str, calls: list[tuple[str, str, str]], replies: dict[tuple[str, str], object]
) -> Iterator[str]:
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args: object) -> None:
            return

        def do_GET(self) -> None:
            calls.append((label, self.command, self.path))
            reply = replies.get((label, self.path))
            if reply is None:
                self.send_error(404)
                return
            if reply == "delayed":
                time.sleep(4)
                return
            if reply == "redirect":
                self.send_response(307)
                self.send_header("Location", "/private")
                self.end_headers()
                return
            if reply == "huge":
                self.protocol_version = "HTTP/1.1"
                self.send_response(200)
                self.send_header("Connection", "close")
                self.send_header("Transfer-Encoding", "chunked")
                self.end_headers()
                try:
                    for _ in range(5):
                        self.wfile.write(b"10000\r\n" + b"x" * 65536 + b"\r\n")
                    self.wfile.write(b"0\r\n\r\n")
                except ConnectionError:
                    return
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
                # An oversized Content-Length lets the client close before the body arrives.
                if len(content) <= 256 * 1024:
                    raise

        do_POST = do_PUT = do_DELETE = do_GET

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as service:
        thread = threading.Thread(target=service.serve_forever, args=(0.03,), daemon=True)
        thread.start()
        try:
            yield f"http://127.0.0.1:{service.server_port}"
        finally:
            service.shutdown()
            thread.join(timeout=3)


class ObservationTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        target = (
            os.environ.get("CARGO_TARGET_DIR")
            or subprocess.check_output(
                ["scripts/dev-rust.sh", "--print-target-dir"], cwd=ROOT, text=True
            ).strip()
        )
        cls.observer = (PACKAGE / target / "debug/blue_observer").resolve()
        if not cls.observer.is_file():
            raise FileNotFoundError(
                "Build blue_observer with scripts/dev-rust.sh before this check"
            )

    def setUp(self) -> None:
        stack = ExitStack()
        self.addCleanup(stack.close)
        self.home = stack.enter_context(tempfile.TemporaryDirectory())
        self.replies = {
            ("sensor", "/metrics"): {"latest_seq": 7, "collector_available": True},
            ("monitor", "/metrics"): {"watch_enabled": True},
            ("monitor", "/incidents?limit=20"): {"incidents": []},
            ("sensor", "/events?after=6&limit=20"): {"events": [{"seq": 7}], "next_after": 7},
        }
        self.calls = []
        urls = {
            name: stack.enter_context(receiver(name, self.calls, self.replies))
            for name in ("sensor", "monitor", "trap")
        }
        self.env = {
            "HOME": self.home,
            "PATH": os.environ["PATH"],
            "BLUE_SENSOR_URL": urls["sensor"],
            "BLUE_MONITOR_URL": urls["monitor"],
            "HTTP_PROXY": urls["trap"],
            "ALL_PROXY": urls["trap"],
            "NO_PROXY": "",
        }
        self.proc = subprocess.Popen(
            [self.observer, "serve"],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            cwd=self.home,
            env=self.env,
            text=True,
        )
        self.addCleanup(self.stop)
        with selectors.DefaultSelector() as selector:
            selector.register(self.proc.stdout, selectors.EVENT_READ)
            self.assertTrue(selector.select(timeout=10), "server failed to start")
        uri = urlsplit(self.proc.stdout.readline().strip())
        self.assertEqual((uri.scheme, uri.hostname), ("http", "127.0.0.1"))
        self.port = uri.port
        self.assertTrue(self.port)

    def stop(self) -> None:
        if self.proc.poll() is None:
            self.proc.terminate()
        try:
            out, err = self.proc.communicate(timeout=5)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            self.proc.communicate()
            raise
        self.assertNotIn(SECRET, out + err)
        self.assertFalse([c for c in self.calls if c[0] == "trap" or c[1] != "GET"])

    def http(
        self,
        path: str,
        status: int = 200,
        method: str = "GET",
        body: str | None = None,
        headers: dict[str, str] | None = None,
    ) -> dict:
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=8)
        try:
            conn.request(method, path, body=body, headers=headers or {})
            response = conn.getresponse()
            text = response.read().decode()
            self.assertEqual(response.status, status, text)
            self.assertEqual(response.getheader("Cache-Control"), "no-store")
            self.assertNotIn(SECRET, text)
            return json.loads(text)
        finally:
            conn.close()

    def command(self, *words: str, code: int = 0, env: dict[str, str] | None = None) -> dict | str:
        proc = subprocess.run(
            [self.observer, *words],
            env=env or self.env,
            cwd=self.home,
            text=True,
            capture_output=True,
            timeout=9,
            check=False,
        )
        self.assertEqual(proc.returncode, code, proc.stderr)
        self.assertNotIn(SECRET, proc.stdout + proc.stderr)
        if code:
            self.assertEqual(proc.stdout, "")
            self.assertTrue(proc.stderr.strip())
            return proc.stderr.strip()
        return json.loads(proc.stdout)

    def test_execution_and_resume_are_blocked_before_io(self) -> None:
        self.assertEqual(
            self.http("/health"), {"mode": "observation_only", "execution_enabled": False}
        )
        self.assertEqual(self.http("/red/status"), READ_ONLY)
        self.assertEqual(self.command("red", "status"), READ_ONLY)
        for method, path in (
            ("POST", "/blue/status"),
            ("PUT", "/blue/incidents"),
            ("DELETE", "/blue/events"),
            ("POST", "/threads/example/runs"),
            ("POST", "/red/run"),
            ("GET", "/red"),
            ("GET", "/red/status?mode=execute"),
            ("GET", "/unknown"),
            ("POST", "/resume"),
        ):
            with self.subTest(method=method, path=path):
                self.http(path, 403, method)
        self.http("/blue/status", 403, body=SECRET)
        for headers in (
            {"Origin": "http://example.invalid"},
            {"Host": "example.invalid"},
            {"X-HTTP-Method-Override": "POST"},
        ):
            self.http("/blue/status", 403, headers=headers)
        for words in (("red", "start"), ("resume",), ("status", SECRET), ("run",)):
            self.command(*words, code=2)
        self.command("resume", "--watch", SECRET, code=2)
        self.command("serve", "resume", code=2)
        self.command("serve", "run", code=2)
        self.assertEqual(self.calls, [])
        self.assertEqual(list(Path(self.home).iterdir()), [])

    def test_serve_rejects_invalid_and_busy_ports_without_contacting_services(self) -> None:
        for args in (
            ("--port",),
            ("--port", "-1"),
            ("--port", "+1"),
            ("--port", "65536"),
            ("--port", "0", "extra"),
            ("--host", "0.0.0.0"),
        ):
            with self.subTest(args=args):
                self.command("serve", *args, code=2)
        self.command("serve", "--port", str(self.port), code=1)
        self.assertEqual(self.http("/red/status"), READ_ONLY)
        self.assertEqual(self.calls, [])

    def test_observer_status_matches_existing_client_and_detects_stale_delivery(self) -> None:
        result = self.http("/blue/status")
        self.assertTrue(result["watch_enabled"])
        self.assertEqual(result["coverage_state"], "available")
        self.assertIsNone(result.get("events_total"))
        self.assertEqual(result["latest_seq"], 7)
        self.assertCountEqual(
            self.calls, [("sensor", "GET", "/metrics"), ("monitor", "GET", "/metrics")]
        )
        metrics = self.replies[("sensor", "/metrics")]
        metrics.update(
            {
                "events_total": 100,
                "collector_start_time_seconds": 1000,
                "collector_sources": {
                    "proxy": {"records_total": 3},
                    "target_logs": {"records_total": 1, "files_opened_total": 1},
                },
                "proxy_last_received_at": "1970-01-01T00:16:41Z",
                "target_log_last_received_at": "1970-01-01T00:16:39Z",
                "details": SECRET,
            }
        )
        self.replies[("monitor", "/metrics")] = {
            "watch_enabled": False,
            "watch_backlog": 2,
            "details": SECRET,
        }
        status = self.command("status")
        self.assertTrue(status["proxy_current"])
        self.assertFalse(status["target_logs_current"])
        self.assertFalse(status["watch_enabled"])
        self.assertEqual(status["watch_backlog"], 2)
        self.assertEqual(status["coverage_state"], "degraded")
        monitor = self.replies[("monitor", "/metrics")]
        monitor["watch_enabled"] = True
        for source, key in (
            (monitor, "watch_retrying_windows"),
            (metrics, "collector_paused_inputs"),
            (metrics, "collector_dropped_records_total"),
            (metrics, "collector_routing_dropped_records_total"),
            (metrics["collector_sources"]["proxy"], "paused"),
            (metrics["collector_sources"]["target_logs"], "paused"),
        ):
            with self.subTest(key=key):
                source[key] = 1
                self.assertEqual(self.http("/blue/status")["coverage_state"], "degraded")
                del source[key]
                self.assertEqual(self.http("/blue/status")["coverage_state"], "available")
        metrics["collector_available"] = False
        result = self.http("/blue/status")
        self.assertEqual(result["coverage_state"], "unavailable")
        self.assertNotIn("proxy_current", result)

    def test_skipped_log_lines_degrade_cli_and_http_coverage(self) -> None:
        counter = "collector_long_lines_skipped_total"
        for available, counters, expected in (
            (True, {}, "available"),
            (True, {counter: None}, "available"),
            (True, {counter: 3}, "degraded"),
            (False, {counter: 3}, "unavailable"),
            (True, {counter: 0}, "available"),
        ):
            self.replies[("sensor", "/metrics")] = {
                "latest_seq": 7,
                "collector_available": available,
                **counters,
            }
            for client, status in (
                ("CLI", self.command("status")),
                ("HTTP", self.http("/blue/status")),
            ):
                with self.subTest(client=client, available=available, counters=counters):
                    self.assertEqual(status["coverage_state"], expected)
                    self.assertEqual(status[counter], counters.get(counter))

    def test_status_keeps_valid_data_when_one_service_fails(self) -> None:
        sensor = ("sensor", "/metrics")
        monitor = ("monitor", "/metrics")
        for bad, reason in (
            (503, "Blue HTTP error"),
            ({"watch_enabled": "yes"}, "invalid Blue response"),
            ("delayed", "Blue request failed"),
        ):
            with self.subTest(reason=reason):
                self.replies[monitor] = bad
                status = self.http("/blue/status")
                self.assertTrue(status["sensor_available"])
                self.assertEqual(status["latest_seq"], 7)
                self.assertFalse(status["monitor_available"])
                self.assertIsNone(status["watch_enabled"])
                self.assertEqual(status["monitor_error"], reason)
                self.assertEqual(status["coverage_state"], "degraded")
        self.replies[monitor] = 503
        self.assertEqual(self.command("status")["latest_seq"], 7)
        self.replies[sensor] = 503
        self.assertEqual(
            self.http("/blue/status", 502), {"error": "Blue sensor and monitor unavailable"}
        )
        self.command("status", code=1)
        self.replies[monitor] = {"watch_enabled": True}
        status = self.command("status")
        self.assertFalse(status["sensor_available"])
        self.assertIsNone(status["latest_seq"])
        self.assertEqual(status["sensor_error"], "Blue HTTP error")
        self.assertTrue(status["watch_enabled"])
        self.assertTrue(status["monitor_available"])
        self.assertEqual(status["coverage_state"], "unavailable")
        self.replies[sensor] = {"latest_seq": 8, "collector_available": True}
        self.assertEqual(self.http("/blue/status")["coverage_state"], "available")

    def test_missing_collector_flag_and_invalid_monitor_origin(self) -> None:
        self.replies[("sensor", "/metrics")] = {"latest_seq": 7}
        status = self.http("/blue/status")
        self.assertTrue(status["sensor_available"])
        self.assertEqual(status["latest_seq"], 7)
        self.assertFalse(status["collector_available"])
        self.assertEqual(status["coverage_state"], "unavailable")
        self.calls.clear()
        status = self.command("status", env={**self.env, "BLUE_MONITOR_URL": "invalid"})
        self.assertEqual(status["latest_seq"], 7)
        self.assertFalse(status["monitor_available"])
        self.assertEqual(status["monitor_error"], "invalid Blue endpoint")
        self.assertEqual(self.calls, [("sensor", "GET", "/metrics")])

    def test_invalid_service_settings_are_distinct_from_an_outage(self) -> None:
        env = {**self.env, "BLUE_SENSOR_URL": SECRET, "BLUE_MONITOR_URL": SECRET}
        message = self.command("status", code=1, env=env)
        self.assertIn("BLUE_SENSOR_URL", message)
        self.assertIn("BLUE_MONITOR_URL", message)
        self.assertIn("http://127.0.0.1:PORT", message)
        self.assertEqual(self.calls, [])

    def test_incident_pagination_indicates_when_more_are_available(self) -> None:
        key = ("monitor", "/incidents?limit=1")
        self.replies[key] = {"incidents": [{"id": "case-1"}], "has_more": True}
        self.assertEqual(self.command("incidents", "1"), self.replies[key])
        self.replies[key] = {"incidents": [], "has_more": True}
        self.http("/blue/incidents?limit=1", 502)
        self.replies[key] = {"incidents": [{"id": "case-1"}, {"id": "case-2"}]}
        self.http("/blue/incidents?limit=1", 502)

    def test_read_pages_are_filtered_and_cursor_is_preserved(self) -> None:
        source = {"source": "target-log-file", "events_retained": 4, "latest_seq": 7}
        self.replies[("sensor", "/sources?limit=1")] = {
            "sources": [dict(source, sensor_file=SECRET)],
            "has_more": True,
        }
        self.assertEqual(
            self.http("/blue/sources?limit=1"), {"sources": [source], "has_more": True}
        )
        incident = {
            "id": "case-5",
            "rule_id": "R12",
            "severity": "high",
            "analysis_state": "new",
            "event_seq": 7,
        }
        self.replies[("monitor", "/incidents?limit=2")] = {
            "incidents": [dict(incident, details=SECRET)]
        }
        self.assertEqual(self.command("incidents", "2"), {"incidents": [incident]})
        self.assertEqual(self.http("/blue/incidents"), {"incidents": []})
        event = {"seq": 7, "event_type": "http_access", "status": 200}
        self.replies[("sensor", "/events?after=6&limit=20")] = {
            "events": [dict(event, message=SECRET, path=SECRET)],
            "next_after": 7,
            "has_more": False,
        }
        self.assertEqual(
            self.command("events", "6"), {"events": [event], "next_after": 7, "has_more": False}
        )
        self.replies[("sensor", "/events?after=7&limit=1")] = {"events": [], "next_after": 7}
        self.assertEqual(self.http("/blue/events?limit=1&after=7"), {"events": [], "next_after": 7})
        self.assertEqual(len(self.calls), 5)

    def test_minimal_source_and_incident_records_require_identifiers(self) -> None:
        self.replies[("sensor", "/sources?limit=20")] = {"sources": [{"source": "target-log-file"}]}
        self.replies[("monitor", "/incidents?limit=20")] = {"incidents": [{"id": "case-1"}]}
        self.assertEqual(self.command("sources"), {"sources": [{"source": "target-log-file"}]})
        self.assertEqual(self.http("/blue/incidents"), {"incidents": [{"id": "case-1"}]})
        self.replies[("sensor", "/sources?limit=20")] = {"sources": [{}]}
        self.http("/blue/sources", 502)
        self.replies[("monitor", "/incidents?limit=20")] = {"incidents": [{"id": ""}]}
        self.http("/blue/incidents", 502)

    def test_invalid_reads_never_reach_an_upstream(self) -> None:
        for path in (
            "/blue/incidents?limit=0",
            "/blue/events?after=-1",
            "/blue/events?limit=101",
            "/blue/status?other=1",
            "/blue/events?after=1&after=1",
            "/blue/sources?after=4",
            "/blue/events?limit=%32",
            "/blue/events?after=18446744073709551616",
        ):
            self.http(path, 403)
        for words in (("events", "-1"), ("events", "2&limit=1"), ("sources", "101")):
            self.command(*words, code=2)
        for url in (
            "http://localhost:2",
            "http://192.0.2.1:2",
            "http://127.0.0.1:2/path",
            "http://user@127.0.0.1:2",
            "http://127.0.0.1:0",
        ):
            self.command("events", code=1, env={**self.env, "BLUE_SENSOR_URL": url})
        self.assertEqual(self.calls, [])

    def test_upstream_failures_are_not_empty_pages(self) -> None:
        key = ("sensor", "/events?after=6&limit=20")
        good = self.replies[key]
        for bad in (
            "redirect",
            429,
            503,
            b"[[],6]",
            b"{",
            "huge",
            b"0" * 262145,
            {"events": [{"seq": 6}], "next_after": 6},
            {"events": [{"seq": 9}, {"seq": 8}], "next_after": 8},
            {"events": [{"seq": 7}], "next_after": 9},
            {"events": [], "next_after": 7},
            {"events": [], "next_after": 6, "has_more": True},
            {"events": [{"seq": 7, "event_type": "unsafe value"}], "next_after": 7},
        ):
            with self.subTest(bad_type=type(bad).__name__):
                self.replies[key] = bad
                reply = self.http("/blue/events?after=6", 502)
                if bad == "huge" or (isinstance(bad, bytes) and len(bad) > 256 * 1024):
                    self.assertEqual(reply, {"error": "Blue response too large"})
        self.assertNotIn(("sensor", "GET", "/private"), self.calls)
        self.replies[key] = "delayed"
        self.http("/blue/events?after=6", 502)
        self.replies[key] = good
        self.assertEqual(self.http("/blue/events?after=6"), good)


if __name__ == "__main__":
    unittest.main()
