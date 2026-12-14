"""The OpenShell backend authenticates to the gateway with the mTLS bundle.

The gateway no longer accepts unauthenticated calls, so the client must load
the client-only bundle written by ``openshell-gateway-init`` and must never
fall back to a plaintext channel when that bundle is configured but missing.
"""

from __future__ import annotations

from pathlib import Path

import pytest

from decepticon.backends import openshell_local

openshell = pytest.importorskip("openshell")


def _write_bundle(
    directory: Path, names: tuple[str, ...] = ("ca.crt", "tls.crt", "tls.key")
) -> None:
    directory.mkdir(parents=True, exist_ok=True)
    for name in names:
        (directory / name).write_text(f"-----BEGIN TEST {name}-----\n", encoding="utf-8")


class _RecordingClient:
    calls: list[dict] = []

    def __init__(self, endpoint: str, **kwargs) -> None:
        _RecordingClient.calls.append({"endpoint": endpoint, **kwargs})


@pytest.fixture(autouse=True)
def _record_clients(monkeypatch: pytest.MonkeyPatch):
    _RecordingClient.calls = []
    monkeypatch.setattr(openshell, "SandboxClient", _RecordingClient)
    monkeypatch.setenv("DECEPTICON_OPENSHELL_ENDPOINT", "host.docker.internal:8080")


def test_client_presents_the_mounted_mtls_bundle(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # Given the client bundle mounted where compose points the backend.
    _write_bundle(tmp_path)
    monkeypatch.setenv("DECEPTICON_OPENSHELL_TLS_DIR", str(tmp_path))

    # When the backend builds its gateway client.
    openshell_local._client()

    # Then it dials the gateway with CA, client certificate and key.
    (call,) = _RecordingClient.calls
    tls = call["tls"]
    assert call["endpoint"] == "host.docker.internal:8080"
    assert tls.ca_path == tmp_path / "ca.crt"
    assert tls.cert_path == tmp_path / "tls.crt"
    assert tls.key_path == tmp_path / "tls.key"


@pytest.mark.parametrize("missing", ["ca.crt", "tls.crt", "tls.key"])
def test_incomplete_bundle_fails_closed(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, missing: str
) -> None:
    # Given a configured bundle directory with one file absent.
    _write_bundle(tmp_path, tuple(n for n in ("ca.crt", "tls.crt", "tls.key") if n != missing))
    monkeypatch.setenv("DECEPTICON_OPENSHELL_TLS_DIR", str(tmp_path))

    # When / Then the backend refuses instead of opening a plaintext channel.
    with pytest.raises(RuntimeError, match=missing):
        openshell_local._client()
    assert _RecordingClient.calls == []


def test_without_a_configured_bundle_the_channel_is_unchanged(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    # Given an operator-run gateway with no bundle configured.
    monkeypatch.delenv("DECEPTICON_OPENSHELL_TLS_DIR", raising=False)

    # When the backend builds its client.
    openshell_local._client()

    # Then no TLS material is attached (the operator's own gateway decides).
    (call,) = _RecordingClient.calls
    assert call["tls"] is None
