#!/usr/bin/env python3
"""Qualify one candidate proxy response on a Docker-internal fixture network."""

import json
import os
import re
import subprocess
import sys
import time
from pathlib import Path

FIXTURE = r"""
import json
from http.server import BaseHTTPRequestHandler, HTTPServer
class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path != '/v1/models':
            self.send_error(404)
            return
        data = json.dumps({'object': 'list', 'data': [{'id': 'fixture-model', 'object': 'model'}]}).encode()
        self.send_response(200)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(data)))
        self.end_headers()
        self.wfile.write(data)
    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        print(json.dumps([self.path, body.get('model'), self.headers.get('Authorization')]), flush=True)
        data = json.dumps({'id': 'fixture', 'object': 'chat.completion', 'created': 1,
            'model': body['model'], 'choices': [{'index': 0, 'message': {'role': 'assistant', 'content': 'fixture response'}, 'finish_reason': 'stop'}],
            'usage': {'prompt_tokens': 1, 'completion_tokens': 1, 'total_tokens': 2}}).encode()
        self.send_response(200)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(data)))
        self.end_headers()
        self.wfile.write(data)
    def log_message(self, *_args): pass
HTTPServer(('0.0.0.0', 18080), Handler).serve_forever()
"""
CLIENT = r"""
import json, sys, urllib.request
opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
body = None if len(sys.argv) == 2 else json.dumps({'model': sys.argv[3] if len(sys.argv) > 3 else 'custom/fixture-model', 'messages': [{'role': 'user', 'content': 'hello'}], 'max_tokens': 8}).encode()
req = urllib.request.Request('http://127.0.0.1:4000' + sys.argv[1], data=body, headers={'Authorization': 'Bearer sk-fixture-master', 'Content-Type': 'application/json'})
with opener.open(req, timeout=5) as response: print(response.read().decode())
"""


def immutable_image(value):
    return (
        re.fullmatch(r"(?:ghcr\.io/[a-z0-9_-]+/decepticon-litellm@)?sha256:[0-9a-f]{64}", value)
        is not None
    )


def main():
    if len(sys.argv) != 2 or not immutable_image(sys.argv[1]):
        raise SystemExit("expected a local image ID or an immutable LiteLLM registry digest")
    image = sys.argv[1]
    suffix = str(os.getpid())
    network = f"decepticon-qualification-{suffix}"
    fixture = f"{network}-fixture"
    proxy = f"{network}-proxy"
    legacy_proxy = f"{network}-legacy-proxy"
    lmstudio_proxy = f"{network}-lmstudio-proxy"
    config = Path("config/litellm.yaml").resolve()
    subprocess.run(
        ["docker", "network", "create", "--internal", network],
        check=True,
        stdout=subprocess.DEVNULL,
    )
    try:
        subprocess.run(
            [
                "docker",
                "run",
                "-d",
                "--name",
                fixture,
                "--network",
                network,
                "--network-alias",
                "fixture",
                "--entrypoint",
                "python",
                image,
                "-u",
                "-c",
                FIXTURE,
            ],
            check=True,
            stdout=subprocess.DEVNULL,
        )
        subprocess.run(
            [
                "docker",
                "run",
                "-d",
                "--name",
                proxy,
                "--network",
                network,
                "-v",
                f"{config}:/app/config.yaml:ro",
                "-e",
                "LITELLM_MASTER_KEY=sk-fixture-master",
                "-e",
                "CUSTOM_OPENAI_API_BASE=http://fixture:18080/v1",
                "-e",
                "CUSTOM_OPENAI_API_KEY=sk-fixture-upstream",
                "-e",
                "CUSTOM_OPENAI_MODEL=fixture-model",
                "-e",
                "OPENAI_API_KEY=your-openai-api-key",
                "-e",
                "LMSTUDIO_API_BASE=http://fixture:18080/v1",
                "-e",
                "LMSTUDIO_MODEL=your-lmstudio-model-here",
                "-e",
                "LMSTUDIO_API_KEY=lm-studio",
                "--entrypoint",
                "python",
                image,
                "/app/litellm_startup.py",
                "--config",
                "/app/config.yaml",
                "--port",
                "4000",
            ],
            check=True,
            stdout=subprocess.DEVNULL,
        )

        def request(path, completion=False):
            args = ["docker", "exec", proxy, "python", "-c", CLIENT, path]
            if completion:
                args.append("completion")
            return json.loads(subprocess.check_output(args, stderr=subprocess.DEVNULL, timeout=10))

        for attempt in range(90):
            try:
                models = request("/v1/models")
                break
            except (subprocess.CalledProcessError, subprocess.TimeoutExpired):
                if attempt < 89:
                    time.sleep(2)
        else:
            raise TimeoutError("candidate LiteLLM did not become ready")
        names = {model["id"] for model in models["data"]}
        if names != {"custom/fixture-model"}:
            raise ValueError(f"unexpected routes, including possible placeholders: {sorted(names)}")
        response = request("/v1/chat/completions", completion=True)
        if response["choices"][0]["message"]["content"] != "fixture response":
            raise ValueError("unexpected first response")
        logs = subprocess.check_output(["docker", "logs", fixture], text=True)
        requests = [json.loads(line) for line in logs.splitlines()]
        if requests != [["/v1/chat/completions", "fixture-model", "Bearer sk-fixture-upstream"]]:
            raise ValueError(f"unexpected fixture requests: {requests!r}")

        # An upgraded v2.2.2 .env can retain its active LM Studio URL and
        # placeholder model. It must not advertise a callable route when no
        # real provider remains.
        subprocess.run(
            [
                "docker",
                "run",
                "-d",
                "--name",
                legacy_proxy,
                "--network",
                network,
                "-v",
                f"{config}:/app/config.yaml:ro",
                "-e",
                "LITELLM_MASTER_KEY=sk-fixture-master",
                "-e",
                "OPENAI_API_KEY=your-openai-api-key",
                "-e",
                "LMSTUDIO_API_BASE=http://fixture:18080/v1",
                "-e",
                "LMSTUDIO_MODEL=your-lmstudio-model-here",
                "-e",
                "LMSTUDIO_API_KEY=lm-studio",
                "--entrypoint",
                "python",
                image,
                "/app/litellm_startup.py",
                "--config",
                "/app/config.yaml",
                "--port",
                "4000",
            ],
            check=True,
            stdout=subprocess.DEVNULL,
        )
        for attempt in range(90):
            try:
                legacy_models = json.loads(
                    subprocess.check_output(
                        ["docker", "exec", legacy_proxy, "python", "-c", CLIENT, "/v1/models"],
                        stderr=subprocess.DEVNULL,
                        timeout=10,
                    )
                )
                break
            except (subprocess.CalledProcessError, subprocess.TimeoutExpired):
                if attempt < 89:
                    time.sleep(2)
        else:
            raise TimeoutError(
                "candidate LiteLLM did not become ready with a legacy placeholder-only env"
            )
        if legacy_models["data"]:
            raise ValueError("legacy placeholder-only env advertised model routes")
        attempted = subprocess.run(
            [
                "docker",
                "exec",
                legacy_proxy,
                "python",
                "-c",
                CLIENT,
                "/v1/chat/completions",
                "completion",
                "lm_studio/your-lmstudio-model-here",
            ],
            capture_output=True,
            timeout=10,
            check=False,
        )
        if attempted.returncode == 0 or b"HTTP Error 400" not in attempted.stderr:
            raise ValueError("legacy placeholder model did not fail with HTTP 400")
        if (
            subprocess.check_output(["docker", "logs", fixture], text=True).splitlines()
            != logs.splitlines()
        ):
            raise ValueError("legacy placeholder-only env reached the upstream fixture")

        # Standard LM Studio onboarding writes base, selected model and a
        # sentinel key. The proxy must register that route without an
        # additional DECEPTICON_MODEL override, then return its first reply.
        subprocess.run(
            [
                "docker",
                "run",
                "-d",
                "--name",
                lmstudio_proxy,
                "--network",
                network,
                "-v",
                f"{config}:/app/config.yaml:ro",
                "-e",
                "LITELLM_MASTER_KEY=sk-fixture-master",
                "-e",
                "OPENAI_API_KEY=your-openai-api-key",
                "-e",
                "DECEPTICON_AUTH_PRIORITY=lmstudio_local",
                "-e",
                "LMSTUDIO_API_BASE=http://fixture:18080/v1",
                "-e",
                "LMSTUDIO_MODEL=fixture-model",
                "-e",
                "LMSTUDIO_API_KEY=lm-studio",
                "--entrypoint",
                "python",
                image,
                "/app/litellm_startup.py",
                "--config",
                "/app/config.yaml",
                "--port",
                "4000",
            ],
            check=True,
            stdout=subprocess.DEVNULL,
        )
        for attempt in range(90):
            try:
                lmstudio_models = json.loads(
                    subprocess.check_output(
                        ["docker", "exec", lmstudio_proxy, "python", "-c", CLIENT, "/v1/models"],
                        stderr=subprocess.DEVNULL,
                        timeout=10,
                    )
                )
                break
            except (subprocess.CalledProcessError, subprocess.TimeoutExpired):
                if attempt < 89:
                    time.sleep(2)
        else:
            raise TimeoutError("candidate LiteLLM did not become ready with LM Studio env")
        if {entry["id"] for entry in lmstudio_models["data"]} != {"lm_studio/fixture-model"}:
            raise ValueError("LM Studio onboarding did not register its selected proxy route")
        lmstudio_response = json.loads(
            subprocess.check_output(
                [
                    "docker",
                    "exec",
                    lmstudio_proxy,
                    "python",
                    "-c",
                    CLIENT,
                    "/v1/chat/completions",
                    "completion",
                    "lm_studio/fixture-model",
                ],
                stderr=subprocess.DEVNULL,
                timeout=15,
            )
        )
        if lmstudio_response["choices"][0]["message"]["content"] != "fixture response":
            raise ValueError("LM Studio route did not return its first fixture response")
        requests = [
            json.loads(line)
            for line in subprocess.check_output(["docker", "logs", fixture], text=True).splitlines()
        ]
        if len(requests) != 2 or requests[1][:2] != ["/v1/chat/completions", "fixture-model"]:
            raise ValueError(
                f"LM Studio proxy did not reach the intended fixture model: {requests!r}"
            )
        print(
            "Candidate LiteLLM returned custom and LM Studio fixture responses; legacy placeholder-only env advertised no routes."
        )
    finally:
        subprocess.run(["docker", "logs", proxy], check=False)
        subprocess.run(["docker", "logs", legacy_proxy], check=False)
        subprocess.run(["docker", "logs", lmstudio_proxy], check=False)
        subprocess.run(
            ["docker", "rm", "-f", proxy, legacy_proxy, lmstudio_proxy, fixture], check=False
        )
        subprocess.run(["docker", "network", "rm", network], check=False)


if __name__ == "__main__":
    main()
