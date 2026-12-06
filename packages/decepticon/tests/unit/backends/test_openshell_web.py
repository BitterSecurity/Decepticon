"""Public web OpenShell policy and fixed-command execution tests."""

from __future__ import annotations

import ipaddress
from types import SimpleNamespace

import pytest
from decepticon_sandbox.web import safety

from decepticon.backends import openshell_web
from decepticon.backends.http_transport import SandboxError
from decepticon.backends.public_web_policy import (
    _BLOCKED_IPV4,
    _PUBLIC_DOH_HOST,
    compile_public_web_policy,
    public_ipv4_cidrs,
)


def test_public_web_policy_excludes_non_public_addresses() -> None:
    allowed = [ipaddress.ip_network(cidr) for cidr in public_ipv4_cidrs()]
    assert all(
        not network.overlaps(ipaddress.ip_network(denied))
        for network in allowed
        for denied in _BLOCKED_IPV4
    )
    for ip in ("1.1.1.1", "8.8.8.8", "93.184.216.34"):
        assert any(ipaddress.ip_address(ip) in network for network in allowed)
    for ip in (
        "0.0.0.1",
        "10.1.2.3",
        "100.100.100.200",
        "127.0.0.1",
        "169.254.169.254",
        "172.16.0.1",
        "192.0.2.1",
        "192.168.1.1",
        "198.18.0.2",
        "198.51.100.1",
        "203.0.113.1",
        "224.0.0.1",
        "255.255.255.255",
    ):
        assert not any(ipaddress.ip_address(ip) in network for network in allowed)

    policy = compile_public_web_policy().policy
    endpoint = policy["network_policies"]["public_web"]["endpoints"][0]
    assert endpoint["allowed_ips"] == list(public_ipv4_cidrs())
    assert endpoint["ports"] == [80, 443]
    assert endpoint["tls"] == "skip"
    assert "protocol" not in endpoint
    assert "access" not in endpoint
    assert "enforcement" not in endpoint
    assert "host" not in endpoint
    doh = policy["network_policies"]["public_web"]["endpoints"][1]
    assert doh == {**endpoint, "host": _PUBLIC_DOH_HOST}
    assert _PUBLIC_DOH_HOST == safety._PUBLIC_DOH_HOST
    assert policy["network_policies"]["public_web"]["binaries"] == [
        {"path": "/usr/bin/python3.*"},
    ]


def test_public_web_policy_converts_with_actual_openshell_sdk() -> None:
    pytest.importorskip("openshell")
    from decepticon.backends.openshell_local import _policy_spec

    compiled = compile_public_web_policy()
    spec = _policy_spec(compiled)
    endpoint = spec.policy.network_policies["public_web"].endpoints[0]
    assert endpoint.allowed_ips == list(public_ipv4_cidrs())
    tls_enum = endpoint.DESCRIPTOR.fields_by_name["tls"].enum_type
    assert tls_enum is not None
    assert endpoint.tls == tls_enum.values_by_name["NETWORK_TLS_MODE_SKIP"].number
    assert spec.policy.network_policies["public_web"].endpoints[1].host == _PUBLIC_DOH_HOST


class _FakeClient:
    def __init__(self) -> None:
        self.commands: list[tuple] = []
        self.ref = SimpleNamespace(
            id="web-sandbox-1",
            current_policy_version=1,
            status=SimpleNamespace(main_process_started_at_ms=1, restart_count=0),
        )
        self.session = SimpleNamespace(id=self.ref.id, exec=self._exec)

    def __enter__(self):
        return self

    def __exit__(self, *args):
        return None

    def get_session(self, name, *, workspace):
        return self.session

    def _exec(self, command, **kwargs):
        self.commands.append((command, kwargs))
        return SimpleNamespace(stdout='{"ok":true}', stderr="")


def test_web_execution_uses_fixed_argv_without_engagement_files(monkeypatch, tmp_path) -> None:
    client = _FakeClient()
    monkeypatch.setattr(openshell_web, "_client", lambda: client)
    monkeypatch.setattr(openshell_web, "_attach_or_create", lambda *a, **k: client.ref)
    monkeypatch.setattr(openshell_web, "_verified_runtime", lambda *a, **k: client.ref)
    url = "https://example.com/?x=$(touch /tmp/unwanted)"
    output = openshell_web.execute_public_web(
        ["fetch", url], workspace_path=str(tmp_path), timeout=90
    )
    assert output == '{"ok":true}'
    command, options = client.commands[0]
    assert command == [
        "/usr/bin/python3",
        "-I",
        "-m",
        "decepticon_sandbox.web",
        "fetch",
        url,
    ]
    assert options["env"] == {
        "DECEPTICON_MANAGED_SESSION": "1",
        "DECEPTICON_OPEN_WEB_SESSION": "1",
        "DECEPTICON_WORKSPACE_PATH": "",
        "INSANE_LEARN": "0",
    }
    assert options["timeout_seconds"] == 90
    assert options["no_login_shell"] is True


def test_web_execution_refuses_changed_sandbox_identity(monkeypatch, tmp_path) -> None:
    client = _FakeClient()
    client.session.id = "other-sandbox"
    monkeypatch.setattr(openshell_web, "_client", lambda: client)
    monkeypatch.setattr(openshell_web, "_attach_or_create", lambda *a, **k: client.ref)
    with pytest.raises(SandboxError, match="changed before execution"):
        openshell_web.execute_public_web(
            ["search", "query"], workspace_path=str(tmp_path), timeout=60
        )
    assert client.commands == []


def test_web_execution_refuses_policy_change_during_request(monkeypatch, tmp_path) -> None:
    client = _FakeClient()
    changed = SimpleNamespace(
        id=client.ref.id,
        current_policy_version=2,
        status=client.ref.status,
    )
    monkeypatch.setattr(openshell_web, "_client", lambda: client)
    monkeypatch.setattr(openshell_web, "_attach_or_create", lambda *a, **k: client.ref)
    monkeypatch.setattr(openshell_web, "_verified_runtime", lambda *a, **k: changed)
    with pytest.raises(SandboxError, match="changed during execution"):
        openshell_web.execute_public_web(
            ["search", "query"], workspace_path=str(tmp_path), timeout=60
        )
