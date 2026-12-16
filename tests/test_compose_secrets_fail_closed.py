"""Fail-closed secret invariants for compose + gateway config.

These are static-text assertions (no Docker needed) complementing the
rendered-config tests:

1. Every installation secret in ``docker-compose.yml`` is a required
   ``${VAR:?…}`` interpolation with no ``:-default`` fallback, so a
   missing secret fails closed instead of silently using a published
   default. (Render-only paths such as the installers' ``pull`` supply
   explicit placeholder values; the launcher persists real secrets.)
2. The shipped OpenShell gateway TOMLs keep
   ``allow_unauthenticated_users = false``. The launcher may render
   ``true`` into its private copy only under the explicit loopback
   opt-in; the files in git must never opt in by themselves.
"""

from __future__ import annotations

import re
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
COMPOSE = ROOT / "docker-compose.yml"

REQUIRED_SECRETS = [
    "LITELLM_MASTER_KEY",
    "LITELLM_SALT_KEY",
    "POSTGRES_PASSWORD",
    "NEO4J_PASSWORD",
    "BHCE_POSTGRES_PASSWORD",
    "BHCE_NEO4J_PASSWORD",
    "BHCE_DEFAULT_ADMIN_PASSWORD",
    "BHCE_JWT_SIGNING_KEY",
]


def test_every_installation_secret_is_required() -> None:
    text = COMPOSE.read_text()
    for var in REQUIRED_SECRETS:
        assert re.search(rf"\$\{{{var}:\?", text), (
            f"{var} must be a required ${{{var}:?…}} interpolation in docker-compose.yml"
        )
        assert not re.search(rf"\$\{{{var}:-", text), (
            f"{var} must not carry a :-default fallback in docker-compose.yml"
        )


def test_gateway_tomls_default_to_authenticated() -> None:
    for name in ("gateway.docker.toml", "gateway.podman.toml"):
        text = (ROOT / "containers" / "openshell" / name).read_text()
        assert "allow_unauthenticated_users = false" in text, (
            f"containers/openshell/{name} must default to authenticated admission"
        )
        assert "allow_unauthenticated_users = true" not in text
