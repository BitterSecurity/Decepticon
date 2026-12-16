"""TLS trust policy for host-side research probes."""

from __future__ import annotations

import os
import ssl


def probe_tls_context() -> ssl.SSLContext:
    """Verify peers with system roots or an operator-supplied CA bundle.

    ``DECEPTICON_PROBE_VERIFY_TLS`` historically accepted ``false`` to
    disable certificate verification. That setting now fails explicitly;
    set it to a PEM CA bundle path to trust an authorized private CA.
    """
    setting = os.environ.get("DECEPTICON_PROBE_VERIFY_TLS", "true").strip()
    normalized = setting.lower()
    if normalized in {"", "0", "false", "no"}:
        raise ValueError(
            "TLS verification cannot be disabled; set "
            "DECEPTICON_PROBE_VERIFY_TLS to a PEM CA bundle path"
        )
    if normalized in {"1", "true", "yes"}:
        return ssl.create_default_context()
    return ssl.create_default_context(cafile=setting)
