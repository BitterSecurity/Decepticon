"""Keep the installation API credential on the local Quantum origin."""

from __future__ import annotations

import ipaddress
import os
from pathlib import Path
from urllib.parse import urlsplit


def local_quantum_origin(base_url: str) -> bool:
    try:
        parsed = urlsplit(base_url)
        host = parsed.hostname
        port = parsed.port
    except ValueError:
        return False
    if parsed.scheme not in {"http", "https"} or not host:
        return False
    if parsed.username is not None or parsed.password is not None:
        return False
    if host.lower() == "localhost":
        return True
    if host.lower() == "langgraph":
        return port == 2024
    try:
        return ipaddress.ip_address(host).is_loopback
    except ValueError:
        return False


def _value(name: str) -> str | None:
    return os.environ.get(name, "").strip() or None


def quantum_api_key(base_url: str) -> str | None:
    """Return a scoped key; ``None`` also disables SDK environment fallback."""
    if not local_quantum_origin(base_url):
        return _value("DECEPTICON_QUANTUM_REMOTE_API_TOKEN")
    token = _value("DECEPTICON_QUANTUM_API_TOKEN")
    if token:
        return token
    token_file = _value("DECEPTICON_QUANTUM_API_TOKEN_FILE")
    if token_file:
        try:
            token = Path(token_file).read_text(encoding="utf-8").strip()
        except (OSError, UnicodeError) as error:
            raise ValueError("Quantum API token file is unreadable") from error
        if not token:
            raise ValueError("Quantum API token file is empty")
        return token
    return _value("LANGGRAPH_API_KEY") or _value("QUANTUM_AGENT_API_KEY")


def quantum_api_headers(base_url: str) -> dict[str, str]:
    token = quantum_api_key(base_url)
    return {"x-api-key": token} if token else {}
