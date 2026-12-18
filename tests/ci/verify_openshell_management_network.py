#!/usr/bin/env python3
"""Qualify a proposed loopback-published topology, not OpenShell itself.

Run on a local Linux engine: python tests/ci/verify_openshell_management_network.py
--engine docker (or --engine podman). Preload docker.io/library/python:3.12-alpine first; this
script never pulls images. It creates a management bridge and a separate
internal bridge. The HTTP fixture is inert; no engine socket, gateway,
sandbox, credentials, or external targets are involved. The only
host-published port is a random IPv4 loopback
port. Failure or unsupported networking is an error, never a skip.

Passing establishes connectivity only for this fixture on this engine/host;
it does not validate the real gateway, supervisor, Compose, other engine modes,
IPv6, firewall policy, or authentication. Same-network containers and host
users can reach the fixture; this is not tenant isolation.
"""

from __future__ import annotations

import argparse
import json
import subprocess
import sys
import time
import urllib.request
import uuid

IMAGE = "docker.io/library/python:3.12-alpine"
MARKER = "openshell-management-fixture-v1"
PORT = 18080
SERVER = f"""from http.server import BaseHTTPRequestHandler, HTTPServer
class Handler(BaseHTTPRequestHandler):
 def do_GET(self):
  self.send_response(200); self.end_headers(); self.wfile.write({MARKER.encode()!r})
HTTPServer(("0.0.0.0", {PORT}), Handler).serve_forever()
"""
CLIENT = """import sys, urllib.error, urllib.request
try:
 with urllib.request.build_opener(urllib.request.ProxyHandler({})).open(sys.argv[1], timeout=3) as response:
  data = response.read().decode()
except urllib.error.HTTPError as exc:
 print("UNEXPECTED_HTTP_RESPONSE: " + str(exc), file=sys.stderr)
 sys.exit(3)
except urllib.error.URLError as exc:
 print("CONNECT_DENIED: " + str(exc), file=sys.stderr)
 sys.exit(2)
print(data)
"""


def run(*args: str, check: bool = True) -> subprocess.CompletedProcess[str]:
    result = subprocess.run(args, text=True, capture_output=True, timeout=60, check=False)
    if check and result.returncode:
        raise RuntimeError(
            f"{' '.join(args[:3])} failed ({result.returncode}): {result.stderr.strip()}"
        )
    return result


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--engine", choices=("docker", "podman"), required=True)
    args = parser.parse_args()
    engine = args.engine
    prefix = "openshell-qualification-" + uuid.uuid4().hex[:12]
    management, isolated, server = prefix + "-mgmt", prefix + "-isolated", prefix + "-fixture"
    networks: list[str] = []
    started = False
    status = 0
    try:
        run(engine, "image", "inspect", IMAGE)
        # Docker does not publish ports from an internal-only bridge. The
        # proposed gateway uses a normal management bridge.
        for network, flags in ((management, ()), (isolated, ("--internal",))):
            run(
                engine,
                "network",
                "create",
                *flags,
                "--label",
                "purpose=openshell-management-qualification",
                network,
            )
            networks.append(network)
        run(
            engine,
            "run",
            "-d",
            "--name",
            server,
            "--label",
            "purpose=openshell-management-qualification",
            "--network",
            management,
            "--network-alias",
            "fixture",
            "--publish",
            f"127.0.0.1::{PORT}",
            "--pull",
            "never",
            IMAGE,
            "python",
            "-u",
            "-c",
            SERVER,
        )
        started = True
        port_output = run(engine, "port", server, f"{PORT}/tcp").stdout.strip()
        if not port_output.startswith("127.0.0.1:") or "\n" in port_output:
            raise RuntimeError(
                f"boundary failure: expected one IPv4 loopback publication, got {port_output!r}"
            )
        port = int(port_output.rsplit(":", 1)[1])
        url = f"http://127.0.0.1:{port}/"
        deadline = time.monotonic() + 15
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        while True:
            try:
                with opener.open(url, timeout=1) as response:
                    body = response.read().decode()
                break
            except OSError:
                if time.monotonic() >= deadline:
                    raise RuntimeError(
                        "host loopback could not reach fixture; publishing or local-engine assumption failed"
                    ) from None
                time.sleep(0.2)
        if body != MARKER:
            raise RuntimeError("host loopback reached an unexpected service")
        print("PASS host loopback -> published fixture")

        def client(network: str, target: str) -> subprocess.CompletedProcess[str]:
            return run(
                engine,
                "run",
                "--rm",
                "--network",
                network,
                "--pull",
                "never",
                IMAGE,
                "python",
                "-c",
                CLIENT,
                target,
                check=False,
            )

        for name, network, target in (
            ("host-network client", "host", url),
            ("management bridge client", management, f"http://fixture:{PORT}/"),
        ):
            result = client(network, target)
            if result.returncode != 0 or result.stdout.strip() != MARKER:
                raise RuntimeError(
                    f"{name} failed: exit={result.returncode}, stderr={result.stderr.strip()}"
                )
            print(f"PASS {name} -> fixture")

        inspect = json.loads(run(engine, "inspect", server).stdout)[0]
        address = inspect["NetworkSettings"]["Networks"][management]["IPAddress"]
        if not address:
            raise RuntimeError("fixture has no inspectable management IPv4 address")
        result = client(isolated, f"http://{address}:{PORT}/")
        if result.returncode != 2 or not result.stderr.startswith("CONNECT_DENIED: "):
            raise RuntimeError(
                f"boundary failure: isolated bridge client exit={result.returncode}, stdout={result.stdout.strip()!r}, stderr={result.stderr.strip()!r}"
            )
        print("PASS isolated bridge -> management fixture denied")
    except (OSError, ValueError, KeyError, subprocess.TimeoutExpired, RuntimeError) as exc:
        print(f"FAIL management topology qualification: {exc}", file=sys.stderr)
        status = 1
    finally:
        cleanup_failed = False
        if started:
            cleanup_failed |= run(engine, "rm", "-f", server, check=False).returncode != 0
        for network in reversed(networks):
            cleanup_failed |= run(engine, "network", "rm", network, check=False).returncode != 0
        if cleanup_failed:
            print(f"FAIL cleanup: inspect resources named {prefix}*", file=sys.stderr)
            status = 1
    return status


if __name__ == "__main__":
    sys.exit(main())
