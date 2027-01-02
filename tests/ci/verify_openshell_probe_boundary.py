#!/usr/bin/env python3
"""Measure the OpenShell behavior that runtime-observed HTTP evidence relies on.

Needs a Linux Docker engine, a running OpenShell gateway with the Docker driver
that the `openshell` CLI is registered with, `openssl`, and the name
`probe-target.test` resolving to 172.31.250.10 on the host's first nameserver:

    uv run python tests/ci/verify_openshell_probe_boundary.py --report report.json

It creates a fixture network, two inert echo servers and eight sandboxes, and
removes them on exit. No external target, credential or model is involved.

The report separates `checks`, which the design needs and which fail the run,
from `observations`, which only describe this engine and release. A pass covers
the pinned OpenShell release on this host with the Docker driver. It says
nothing about Podman, Kubernetes or a different release.
"""

from __future__ import annotations

import argparse
import contextlib
import hashlib
import json
import socket
import ssl
import subprocess
import sys
import tempfile
import time
import uuid
from collections.abc import Iterator
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

from decepticon.middleware.policy_compiler import compile_openshell_policy
from decepticon_core.types.roe import MachineEnforcement

IMAGE = "docker.io/library/python:3.12-slim-bookworm"
PYTHON = "/usr/local/bin/python3.12"
SUBNET = "172.31.250.0/24"
TARGET_IP = "172.31.250.10"
OUTSIDE_IP = "172.31.250.11"
TARGET_HOST = "probe-target.test"
HTTP_PORT = 8080
HTTPS_PORT = 8443
PRIVATE_RANGES = ["10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16"]
# Several ranges, an address inside one of them, and the target. Not OUTSIDE_IP.
RANGE_SCOPE = ["10.0.0.0/8", "10.1.2.3", "192.168.0.0/16", TARGET_IP]

# Returns a fixed head with unusual header casing, and the request bytes it read.
SERVER = r"""
import socket, ssl, sys, threading
def serve(port, context):
    listener = socket.create_server(("0.0.0.0", port))
    while True:
        conn, _ = listener.accept()
        threading.Thread(target=handle, args=(conn, context, port), daemon=True).start()
def handle(conn, context, port):
    print("accepted", port, flush=True)
    try:
        conn.settimeout(10)
        if context:
            conn = context.wrap_socket(conn, server_side=True)
        request = b""
        while b"\r\n\r\n" not in request:
            chunk = conn.recv(65536)
            if not chunk:
                return
            request += chunk
        body = request.hex().encode()
        conn.sendall(b"HTTP/1.1 200 OK\r\nX-MiXeD-CaSe:  kept \r\nContent-Length: "
                     + str(len(body)).encode() + b"\r\nConnection: close\r\n\r\n" + body)
    except OSError as error:
        print("error", error, flush=True)
    finally:
        conn.close()
context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.load_cert_chain("/fixture/cert.pem", "/fixture/key.pem")
threading.Thread(target=serve, args=(8443, context), daemon=True).start()
serve(8080, None)
"""

# Sends exact bytes and reports exactly what came back.
CLIENT = r"""
import hashlib, json, socket, ssl, sys
host, port, tls, request = sys.argv[1], int(sys.argv[2]), sys.argv[3] == "tls", bytes.fromhex(sys.argv[4])
result = {"connected": False, "certificate": None, "response": "", "error": None}
try:
    conn = socket.create_connection((host, port), timeout=10)
    result["connected"] = True
    if tls:
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
        context.check_hostname = False
        context.verify_mode = ssl.CERT_NONE
        conn = context.wrap_socket(conn, server_hostname=host)
        result["certificate"] = hashlib.sha256(conn.getpeercert(True)).hexdigest()
    conn.sendall(request)
    data = b""
    while True:
        chunk = conn.recv(65536)
        if not chunk:
            break
        data += chunk
        result["response"] = data.hex()
except OSError as error:
    result["error"] = f"{type(error).__name__}: {error}"
print("RESULT " + json.dumps(result))
"""

# A second executable that is present in the image and is not the probe.
PERL_CLIENT = (
    "use IO::Socket::INET; my $s = IO::Socket::INET->new("
    f"PeerAddr=>'{TARGET_IP}', PeerPort=>{HTTP_PORT}, Timeout=>10) or do {{ print 'NO_DATA'; exit 0 }};"
    'print $s "GET /perl HTTP/1.1\\r\\nHost: x\\r\\n\\r\\n"; my $l = <$s>;'
    "print defined $l ? \"DATA $l\" : 'NO_DATA';"
)

LISTENER = r"""
import socket
listener = socket.create_server(("0.0.0.0", 8080))
print("listening", flush=True)
while True:
    conn, peer = listener.accept()
    conn.sendall(b"SANDBOX-LISTENER")
    conn.close()
"""

ADDRESSES = r"""
import re
text = open("/proc/net/fib_trie").read()
found = set(re.findall(r"\|-- (\d+\.\d+\.\d+\.\d+)\n\s+/32 host LOCAL", text))
print("RESULT " + " ".join(sorted(a for a in found if not a.startswith("127."))))
"""


class FixtureError(RuntimeError):
    """The fixture could not be set up, so nothing was measured."""


@dataclass
class Report:
    checks: dict[str, bool] = field(default_factory=dict)
    observations: dict[str, Any] = field(default_factory=dict)


@dataclass
class Exchange:
    connected: bool
    certificate: str | None
    response: bytes
    error: str | None

    @property
    def status_line(self) -> str:
        return self.response.split(b"\r\n", 1)[0].decode("latin-1")

    @property
    def request_at_target(self) -> bytes | None:
        """The request as the echo server received it, if it answered."""
        head, _, body = self.response.partition(b"\r\n\r\n")
        if b"mixed-case" not in head.lower():
            return None
        return bytes.fromhex(body.decode("ascii"))


def run(*args: str, timeout: int = 180, check: bool = True) -> subprocess.CompletedProcess[str]:
    completed = subprocess.run(
        args, text=True, capture_output=True, timeout=timeout, check=False, stdin=subprocess.DEVNULL
    )
    if check and completed.returncode:
        raise FixtureError(
            f"{' '.join(args[:4])} exited {completed.returncode}: "
            f"{(completed.stderr or completed.stdout).strip()[-2000:]}"
        )
    return completed


def container_ids() -> set[str]:
    return set(run("docker", "ps", "-q", "--no-trunc").stdout.split())


def compiled_endpoints(in_scope: list[str]) -> list[dict[str, Any]]:
    """The endpoints that the RoE compiler emits for a scope."""
    compiled = compile_openshell_policy(MachineEnforcement.from_dict({"in_scope": in_scope}))
    if compiled.errors:
        raise FixtureError(f"the RoE did not compile: {compiled.errors}")
    return compiled.policy["network_policies"]["roe_in_scope"]["endpoints"]


def policy(endpoints: list[dict[str, Any]], binary: str) -> str:
    # JSON is valid YAML, so the CLI accepts it as a policy file.
    return json.dumps(
        {
            "version": 1,
            "filesystem_policy": {
                "include_workdir": True,
                "read_write": ["/dev/ptmx", "/dev/tty", "/dev/pts"],
            },
            "landlock": {"compatibility": "hard_requirement"},
            "process": {"run_as_user": "1000", "run_as_group": "1000"},
            "network_policies": {
                "roe_in_scope": {
                    "name": "roe-in-scope",
                    "endpoints": endpoints,
                    "binaries": [{"path": binary}],
                }
            },
        }
    )


def inspected(**destination: Any) -> dict[str, Any]:
    """The shape for hostnames, and for addresses up to v3.0.0."""
    shape: dict[str, Any] = {"enforcement": "enforce", "access": "full"}
    if "host" in destination:
        shape["protocol"] = "rest"
    return {**destination, "ports": [HTTP_PORT, HTTPS_PORT], **shape}


def passthrough(**destination: Any) -> dict[str, Any]:
    """The shape for addresses, and the one proposed for the probe."""
    return {**destination, "ports": [HTTP_PORT, HTTPS_PORT], "tls": "skip"}


class Sandbox:
    def __init__(self, cli: str, label: str, policy_text: str, directory: Path) -> None:
        self.cli = cli
        self.name = f"pb-{label}-{uuid.uuid4().hex[:6]}"
        path = directory / f"{self.name}.yaml"
        path.write_text(policy_text, encoding="utf-8")
        before = container_ids()
        started = time.monotonic()
        run(
            cli, "sandbox", "create", "--name", self.name, "--from", IMAGE,
            "--policy", str(path), "--no-auto-providers", "--detach", "--", "sleep", "3600",
            timeout=400,
        )  # fmt: skip
        self.exec("true")
        self.ready_seconds = round(time.monotonic() - started, 2)
        self.containers = sorted(container_ids() - before)

    def exec(self, *command: str, timeout: int = 90) -> str:
        return run(*self.exec_args(*command), timeout=timeout).stdout

    def exec_args(self, *command: str) -> list[str]:
        return [
            self.cli, "sandbox", "exec", "--name", self.name,
            "--no-tty", "--no-login-shell", "--", *command,
        ]  # fmt: skip

    def update_policy(self, policy_text: str, directory: Path) -> None:
        path = directory / f"{self.name}-update.yaml"
        path.write_text(policy_text, encoding="utf-8")
        run(self.cli, "policy", "set", self.name, "--policy", str(path), "--wait")

    def python(self, code: str, *args: str) -> str:
        output = self.exec(PYTHON, "-c", code, *args)
        for line in output.splitlines():
            if line.startswith("RESULT "):
                return line.removeprefix("RESULT ")
        raise FixtureError(f"{self.name} returned no result: {output[-500:]}")

    def send(self, host: str, port: int, request: bytes) -> Exchange:
        tls = "tls" if port == HTTPS_PORT else "plain"
        raw = json.loads(self.python(CLIENT, host, str(port), tls, request.hex()))
        return Exchange(
            raw["connected"], raw["certificate"], bytes.fromhex(raw["response"]), raw["error"]
        )

    def addresses(self) -> list[str]:
        """Every non-loopback IPv4 address seen inside or by the engine."""
        found = set(self.python(ADDRESSES).split())
        for container in self.containers:
            template = "{{range .NetworkSettings.Networks}}{{.IPAddress}} {{end}}"
            found.update(run("docker", "inspect", "-f", template, container).stdout.split())
        return sorted(address for address in found if address != "invalid")

    def network(self) -> dict[str, Any]:
        """How the engine and the kernel see this sandbox's own network."""
        template = "{{.Name}} {{.HostConfig.NetworkMode}}"
        modes = [
            run("docker", "inspect", "-f", template, container).stdout.strip()
            for container in self.containers
        ]
        interfaces = self.python(
            "import socket; print('RESULT ' + ' '.join(sorted(n for _, n in socket.if_nameindex())))"
        )
        return {"containers": modes, "interfaces": interfaces.split()}

    def memory(self) -> list[str]:
        if not self.containers:
            return []
        template = "{{.Name}} {{.MemUsage}}"
        stats = run("docker", "stats", "--no-stream", "--format", template, *self.containers)
        return stats.stdout.strip().splitlines()

    def delete(self) -> None:
        run(self.cli, "sandbox", "delete", self.name, check=False)


@dataclass
class Targets:
    certificate: str
    outside: str

    def outside_connections(self) -> int:
        # The readiness check connects once.
        return run("docker", "logs", self.outside).stdout.count("accepted") - 1


@contextlib.contextmanager
def targets(directory: Path) -> Iterator[Targets]:
    """Run an in-scope and an out-of-scope echo server."""
    run(
        "openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2",
        "-subj", f"/CN={TARGET_HOST}", "-addext", f"subjectAltName=DNS:{TARGET_HOST}",
        "-keyout", str(directory / "key.pem"), "-out", str(directory / "cert.pem"),
    )  # fmt: skip
    (directory / "key.pem").chmod(0o644)
    (directory / "server.py").write_text(SERVER, encoding="utf-8")
    suffix = uuid.uuid4().hex[:6]
    network = f"probe-boundary-{suffix}"
    outside = f"probe-outside-{suffix}"
    names = {f"probe-target-{suffix}": TARGET_IP, outside: OUTSIDE_IP}
    run("docker", "network", "create", "--subnet", SUBNET, network)
    try:
        for name, address in names.items():
            run(
                "docker", "run", "-d", "--name", name, "--network", network, "--ip", address,
                "-v", f"{directory}:/fixture:ro", IMAGE, "python", "/fixture/server.py",
            )  # fmt: skip
        wait_until_listening()
        pem = (directory / "cert.pem").read_text(encoding="ascii")
        yield Targets(hashlib.sha256(ssl.PEM_cert_to_DER_cert(pem)).hexdigest(), outside)
    finally:
        run("docker", "rm", "-f", *names, check=False)
        run("docker", "network", "rm", network, check=False)


def wait_until_listening() -> None:
    for address in (TARGET_IP, OUTSIDE_IP):
        for _ in range(40):
            try:
                socket.create_connection((address, HTTP_PORT), timeout=1).close()
                break
            except OSError:
                time.sleep(0.5)
        else:
            raise FixtureError(f"fixture server {address} did not start")


def request_bytes(path: str, host: str, extra: str = "") -> bytes:
    return f"GET {path} HTTP/1.1\r\nhOsT: {host}\r\nX-Probe: 1\r\n{extra}\r\n".encode("ascii")


def describe(exchange: Exchange, sent: bytes, certificate: str) -> dict[str, Any]:
    received = exchange.request_at_target
    return {
        "status_line": exchange.status_line,
        "error": exchange.error,
        "answered_by_target": received is not None,
        "request_unchanged": received == sent,
        "request_at_target": received.decode("latin-1") if received else None,
        "response_head_unchanged": b"X-MiXeD-CaSe:  kept \r\n" in exchange.response,
        "target_certificate": None
        if exchange.certificate is None
        else exchange.certificate == certificate,
    }


def measure_fidelity(sandbox: Sandbox, certificate: str) -> dict[str, dict[str, Any]]:
    measured = {}
    for host in (TARGET_HOST, TARGET_IP):
        for port in (HTTP_PORT, HTTPS_PORT):
            authority = f"{host}:{port}"
            cases = {
                "plain_path": request_bytes("/plain?q=%7B1%7D", authority),
                "dot_segments": request_bytes("/a/../b", authority),
                "encoded_slash": request_bytes("/a%2Fb", authority),
                "hop_headers": request_bytes(
                    "/plain", authority, "X-Hop: kept\r\nConnection: x-hop, close\r\n"
                ),
                "websocket_upgrade": request_bytes(
                    "/plain", authority, "Upgrade: websocket\r\nConnection: Upgrade\r\n"
                ),
                "other_host_header": request_bytes("/plain", "other.test"),
            }
            for label, sent in cases.items():
                exchange = sandbox.send(host, port, sent)
                measured[f"{authority} {label}"] = describe(exchange, sent, certificate)
    return measured


def reachable(source: Sandbox, destination: Sandbox) -> dict[str, str]:
    """Try every address of `destination`, which is listening on all of its interfaces."""
    with subprocess.Popen(
        destination.exec_args(PYTHON, "-u", "-c", LISTENER),
        stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, text=True,
    ) as listener:  # fmt: skip
        try:
            if listener.stdout is None or "listening" not in listener.stdout.readline():
                raise FixtureError(f"{destination.name} did not listen")
            local = destination.send("127.0.0.1", HTTP_PORT, b"x")
            if local.response != b"SANDBOX-LISTENER":
                raise FixtureError(f"{destination.name} listener does not answer: {local}")
            outcomes = {}
            for address in destination.addresses():
                answer = source.send(address, HTTP_PORT, b"x")
                answered = b"SANDBOX-LISTENER" in answer.response
                outcomes[address] = "REACHED" if answered else str(answer.error or "no data")
            return outcomes
        finally:
            listener.kill()


def measure(cli: str, directory: Path, report: Report) -> None:
    wide = [passthrough(allowed_ips=PRIVATE_RANGES)]
    policies = {
        "rest": policy([inspected(host=TARGET_HOST), inspected(allowed_ips=[f"{TARGET_IP}/32"])], PYTHON),
        "skip": policy([passthrough(host=TARGET_HOST), passthrough(allowed_ips=[f"{TARGET_IP}/32"])], PYTHON),
        "probe": policy(wide, PYTHON),
        "agent": policy(wide, "**"),
        "ranges": policy(compiled_endpoints(RANGE_SCOPE), "**"),
        "scope": policy(compiled_endpoints([TARGET_HOST, TARGET_IP]), "**"),
        "host-only": policy(compiled_endpoints([TARGET_HOST]), "**"),
        "upgraded": policy([inspected(host=TARGET_HOST), inspected(allowed_ips=[TARGET_IP])], "**"),
    }  # fmt: skip
    sandboxes: dict[str, Sandbox] = {}
    with targets(directory) as fixture:
        try:
            for label, text in policies.items():
                sandboxes[label] = Sandbox(cli, label, text, directory)
            record_scopes(sandboxes, fixture.certificate, report)
            update_running_sandbox(sandboxes["upgraded"], directory, fixture.certificate, report)
            record(sandboxes, fixture, report)
        finally:
            for sandbox in sandboxes.values():
                sandbox.delete()


def address_cases(measured: dict[str, dict[str, Any]]) -> list[dict[str, Any]]:
    return [case for label, case in measured.items() if label.startswith(TARGET_IP)]


def refuses_other_hosts(measured: dict[str, dict[str, Any]]) -> bool:
    """OpenShell, not the target, answers a request that names another site."""
    plain, encrypted = (
        measured[f"{TARGET_HOST}:{port} other_host_header"] for port in (HTTP_PORT, HTTPS_PORT)
    )
    return " 403 " in plain["status_line"] and not (
        plain["answered_by_target"] or encrypted["answered_by_target"]
    )


def record_scopes(sandboxes: dict[str, Sandbox], certificate: str, report: Report) -> None:
    """Check compiled scopes: addresses pass through, hostnames stay enforced."""
    scope = measure_fidelity(sandboxes["scope"], certificate)
    report.observations["host_and_address_scope"] = scope
    report.checks["an approved address receives the exact request"] = all(
        case["request_unchanged"] and case["response_head_unchanged"]
        for case in address_cases(scope)
    )
    report.checks["an approved address presents its own certificate"] = all(
        case["target_certificate"] is not False for case in address_cases(scope)
    )
    report.checks["an approved hostname refuses another Host"] = refuses_other_hosts(scope)
    control = scope[f"{TARGET_HOST}:{HTTP_PORT} plain_path"]["answered_by_target"]
    report.checks["an approved hostname is reachable"] = control

    host_only = sandboxes["host-only"]
    dialed = {
        port: host_only.send(TARGET_IP, port, request_bytes("/plain", TARGET_HOST))
        for port in (HTTP_PORT, HTTPS_PORT)
    }
    report.observations["address_of_a_host_scope"] = {p: e.error for p, e in dialed.items()}
    report.checks["a hostname scope does not open its address"] = all(
        exchange.response == b"" for exchange in dialed.values()
    )


def update_running_sandbox(
    sandbox: Sandbox, directory: Path, certificate: str, report: Report
) -> None:
    """Replace the v3.0.0 policy of a running sandbox with the compiled one."""
    before = measure_fidelity(sandbox, certificate)
    sandbox.update_policy(policy(compiled_endpoints([TARGET_HOST, TARGET_IP]), "**"), directory)
    after = measure_fidelity(sandbox, certificate)
    report.observations["running_sandbox"] = {"before": before, "after": after}
    report.checks["a policy update reaches a running sandbox"] = not all(
        case["request_unchanged"] for case in address_cases(before)
    ) and all(case["request_unchanged"] for case in address_cases(after))
    report.checks["and keeps its hostname enforced"] = refuses_other_hosts(after)


def record(sandboxes: dict[str, Sandbox], fixture: Targets, report: Report) -> None:
    certificate = fixture.certificate
    skip, probe, agent = sandboxes["skip"], sandboxes["probe"], sandboxes["agent"]
    report.observations["cost"] = {
        label: {"ready_seconds": box.ready_seconds, "memory": box.memory()}
        for label, box in sandboxes.items()
    }

    report.observations["current_roe_policy"] = measure_fidelity(sandboxes["rest"], certificate)
    proposed = measure_fidelity(skip, certificate)
    report.observations["proposed_probe_policy"] = proposed
    report.checks["passthrough keeps request bytes"] = all(
        case["request_unchanged"] for case in proposed.values()
    )
    report.checks["passthrough keeps response head"] = all(
        case["response_head_unchanged"] for case in proposed.values()
    )
    report.checks["passthrough reaches the target's own certificate"] = all(
        case["target_certificate"] is not False for case in proposed.values()
    )

    ranges = sandboxes["ranges"]
    sent = request_bytes("/plain", TARGET_IP)
    inside = ranges.send(TARGET_IP, HTTP_PORT, sent)
    beyond = ranges.send(OUTSIDE_IP, HTTP_PORT, request_bytes("/outside", OUTSIDE_IP))
    report.observations["several_ranges"] = {"inside": inside.status_line, "beyond": beyond.error}
    report.checks["a compiled scope with several ranges reaches its targets"] = (
        inside.request_at_target == sent
    )
    report.checks["and nothing outside them"] = beyond.response == b""

    refused = {}
    for port in (HTTP_PORT, HTTPS_PORT):
        exchange = skip.send(OUTSIDE_IP, port, request_bytes("/outside", OUTSIDE_IP))
        refused[port] = {"error": exchange.error, "bytes": len(exchange.response)}
    report.observations["out_of_scope"] = refused
    report.checks["a refused connection returns no bytes"] = all(
        outcome["bytes"] == 0 for outcome in refused.values()
    )
    report.checks["an out-of-scope host sees no connection"] = fixture.outside_connections() == 0

    control = agent.exec("perl", "-e", PERL_CLIENT)
    if "DATA HTTP/1.1 200" not in control:
        raise FixtureError(f"perl cannot reach the target when allowed: {control!r}")
    other_binary = skip.exec("perl", "-e", PERL_CLIENT)
    report.observations["other_binary"] = other_binary
    report.checks["only the probe binary reaches the target"] = other_binary.strip() == "NO_DATA"

    for source, destination, label in (
        (agent, probe, "agent cannot reach probe"),
        (probe, agent, "probe cannot reach agent"),
    ):
        outcomes = reachable(source, destination)
        network = destination.network()
        report.observations[label] = {"attempts": outcomes, "destination": network}
        # With nothing to dial, the claim rests on the destination having loopback only.
        report.checks[label] = "REACHED" not in outcomes.values() and (
            bool(outcomes) or network["interfaces"] == ["lo"]
        )


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--openshell", default="openshell", help="OpenShell CLI to use")
    parser.add_argument("--report", type=Path, required=True, help="where to write the JSON report")
    options = parser.parse_args()

    report = Report()
    failure: str | None = None
    with tempfile.TemporaryDirectory(prefix="probe-boundary-") as temporary:
        directory = Path(temporary)
        directory.chmod(0o755)
        try:
            measure(options.openshell, directory, report)
        except (FixtureError, subprocess.TimeoutExpired) as error:
            failure = str(error)
    document = {
        "openshell": run(options.openshell, "--version").stdout.strip(),
        "fixture_error": failure,
        "checks": report.checks,
        "observations": report.observations,
    }
    options.report.write_text(json.dumps(document, indent=2) + "\n", encoding="utf-8")
    sys.stdout.write(json.dumps(document, indent=2) + "\n")
    return 0 if failure is None and report.checks and all(report.checks.values()) else 1


if __name__ == "__main__":
    sys.exit(main())
