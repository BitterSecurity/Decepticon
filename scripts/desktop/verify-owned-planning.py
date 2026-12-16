#!/usr/bin/env python3
"""Exercise the native host against a real Rust child and a local model mock."""

import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Thread
from time import sleep


class Model(BaseHTTPRequestHandler):
    requests = 0

    def log_message(self, *_args):
        pass

    def do_POST(self):
        if self.path != "/v1/chat/completions":
            self.send_error(404)
            return
        body = json.loads(self.rfile.read(int(self.headers["content-length"])))
        if body.get("stream") or body.get("model") != "test-only-model":
            self.send_error(422)
            return
        type(self).requests += 1
        if type(self).requests > 1:
            sleep(8)
        payload = json.dumps({
            "id": "chatcmpl-local",
            "object": "chat.completion",
            "created": 1,
            "model": "test-only-model",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "Define the authorized review scope first."},
                "finish_reason": "stop",
            }],
            "usage": {"prompt_tokens": 10, "completion_tokens": 10, "total_tokens": 20},
        }).encode()
        try:
            self.send_response(200)
            self.send_header("content-type", "application/json")
            self.send_header("content-length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)
        except (BrokenPipeError, ConnectionResetError):
            pass


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--server-binary", type=Path, required=True)
    args = parser.parse_args()
    binary = args.server_binary.resolve(strict=True)
    server = ThreadingHTTPServer(("127.0.0.1", 0), Model)
    worker = Thread(target=server.serve_forever, daemon=True)
    worker.start()
    try:
        with tempfile.TemporaryDirectory() as temp:
            key_file = Path(temp) / "model-key"
            key_file.write_text("test-only-key\n")
            env = {
                name: value for name, value in os.environ.items()
                if not name.startswith(("DECEPTICON_", "QUANTUM_AGENT_"))
                and name not in {"DATABASE_URI", "POSTGRES_URI", "PORT"}
            }
            env.update({
                "DECEPTICON_DESKTOP_SERVER_BIN": str(binary),
                "DECEPTICON_QUANTUM_MODEL_BASE_URL": f"http://127.0.0.1:{server.server_port}/v1",
                "DECEPTICON_QUANTUM_MODEL_KEY_FILE": str(key_file),
                "DECEPTICON_QUANTUM_PLANNING_ROOT": temp,
                "DECEPTICON_FORCED_MODEL": "test-only-model",
                "DECEPTICON_TEST_MODEL_MODE": "success_then_slow",
            })
            root = Path(__file__).resolve().parents[2]
            build_slot = Path.home() / ".local/bin/with-build-slot"
            command = ["bash", str(build_slot)] if build_slot.is_file() else []
            result = subprocess.run(command + [
                "cargo", "test", "--manifest-path",
                "clients/desktop/src-tauri/Cargo.toml",
                "owned::tests::starts_a_real_child_and_reads_its_signed_session",
                "--", "--ignored", "--exact",
            ], cwd=root, env=env, check=False)
            if result.returncode:
                return result.returncode
            if Model.requests != 2:
                raise RuntimeError(f"Expected one completed and one cancelled model request, got {Model.requests}")
            print(f"Local model requests: {Model.requests}; successful planning and rollback checked.")
            return 0
    finally:
        server.shutdown()
        server.server_close()
        worker.join(timeout=2)


if __name__ == "__main__":
    raise SystemExit(main())
