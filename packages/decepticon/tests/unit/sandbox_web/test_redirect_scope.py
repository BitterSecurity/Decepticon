"""Real loopback regressions for the active Python HTTP redirect boundary."""

from __future__ import annotations

import threading
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import pytest
from decepticon_sandbox.web.phase0 import _cffi_get, _PhaseBlocked
from decepticon_sandbox.web.transport import SessionPool


@contextmanager
def redirect_server():
    paths: list[str] = []

    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            paths.append(self.path)
            if self.path == "/start":
                self.send_response(302)
                self.send_header("Location", "/outside")
            else:
                self.send_response(200)
            self.end_headers()

        def log_message(self, format: str, *args: object) -> None:
            pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    worker = threading.Thread(target=server.serve_forever, daemon=True)
    worker.start()
    try:
        yield f"http://127.0.0.1:{server.server_port}/start", paths
    finally:
        server.shutdown()
        worker.join(timeout=2)
        server.server_close()


def test_warmup_refuses_out_of_scope_redirect_before_second_request(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("INSANE_ALLOW_PRIVATE", "1")
    with redirect_server() as (url, paths):
        pool = SessionPool()
        assert not pool.warmup(
            "127.0.0.1", "chrome", url, timeout=2, scope_check=lambda candidate: candidate == url
        )
        assert paths == ["/start"]
        pool.reset()


def test_phase0_refuses_out_of_scope_redirect_before_second_request(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("INSANE_ALLOW_PRIVATE", "1")
    with redirect_server() as (url, paths):
        with pytest.raises(_PhaseBlocked, match="roe_redirect_blocked"):
            _cffi_get(url, timeout=2, scope_check=lambda candidate: candidate == url)
        assert paths == ["/start"]


def test_pooled_request_refuses_out_of_scope_redirect_before_second_request(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("INSANE_ALLOW_PRIVATE", "1")
    with redirect_server() as (url, paths):
        pool = SessionPool()
        resp, err = pool.request(
            url, impersonate="chrome", timeout=2, scope_check=lambda candidate: candidate == url
        )
        assert resp is None
        assert err == f"roe_redirect_blocked:{url.removesuffix('/start')}/outside"
        assert paths == ["/start"]
        pool.reset()


def test_pooled_request_without_scope_follows_allowed_redirect(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("INSANE_ALLOW_PRIVATE", "1")
    with redirect_server() as (url, paths):
        pool = SessionPool()
        resp, err = pool.request(url, impersonate="chrome", timeout=2)
        assert err is None
        assert resp.status_code == 200
        assert paths == ["/start", "/outside"]
        pool.reset()
