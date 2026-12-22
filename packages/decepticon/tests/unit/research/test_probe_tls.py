"""Host research probes must keep certificate verification enabled."""

import ssl

import certifi
import pytest

from decepticon.tools.research._probe_tls import probe_tls_context


@pytest.mark.parametrize("setting", [None, "true", "yes", "1"])
def test_default_and_enabled_tls_verify_peers(monkeypatch, setting):
    if setting is None:
        monkeypatch.delenv("DECEPTICON_PROBE_VERIFY_TLS", raising=False)
    else:
        monkeypatch.setenv("DECEPTICON_PROBE_VERIFY_TLS", setting)
    context = probe_tls_context()
    assert context.verify_mode is ssl.CERT_REQUIRED
    assert context.check_hostname


@pytest.mark.parametrize("setting", ["", "0", "false", "no"])
def test_disabled_tls_is_refused(monkeypatch, setting):
    monkeypatch.setenv("DECEPTICON_PROBE_VERIFY_TLS", setting)
    with pytest.raises(ValueError, match="cannot be disabled"):
        probe_tls_context()


def test_private_ca_bundle_still_verifies_peers(monkeypatch):
    monkeypatch.setenv("DECEPTICON_PROBE_VERIFY_TLS", certifi.where())
    context = probe_tls_context()
    assert context.verify_mode is ssl.CERT_REQUIRED
    assert context.check_hostname
