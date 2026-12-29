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
3. Pre-onboard Compose commands that must render before any ``.env``
   exists (the ``dogfood`` image build, like the installers' ``pull``)
   supply render-only placeholder values for every required secret.
"""

from __future__ import annotations

import json
import os
import re
import shutil
import subprocess
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
COMPOSE = ROOT / "docker-compose.yml"

REQUIRED_SECRETS = [
    "LITELLM_MASTER_KEY",
    "LITELLM_SALT_KEY",
    "POSTGRES_PASSWORD",
    "QUANTUM_ASSISTANT_JOURNAL_KEY_HEX",
    "QUANTUM_CRON_AUTH_KEY_HEX",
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
        # "$${VAR:-}" is shell text inside an inline script, not interpolation.
        assert not re.search(rf"(?<!\$)\$\{{{var}:-", text), (
            f"{var} must not carry a :-default fallback in docker-compose.yml"
        )


def test_bhce_admin_recreation_is_not_persisted_in_compose() -> None:
    text = COMPOSE.read_text()
    assert "bhe_recreate_default_admin" not in text
    assert "BHCE_RECREATE_DEFAULT_ADMIN" not in text


def test_gateway_tomls_default_to_authenticated() -> None:
    for name in ("gateway.docker.toml", "gateway.podman.toml"):
        text = (ROOT / "containers" / "openshell" / name).read_text()
        assert "allow_unauthenticated_users = false" in text, (
            f"containers/openshell/{name} must default to authenticated admission"
        )
        assert "allow_unauthenticated_users = true" not in text


def test_dogfood_build_supplies_render_only_placeholders() -> None:
    text = (ROOT / "Makefile").read_text()
    dogfood = text.split("\ndogfood:", 1)[1].split("\nsmoke:", 1)[0]
    # Join backslash-continued recipe lines into logical lines: env
    # assignments only reach compose if they prefix it within the same
    # logical line (same shell); as separate recipe lines each would run
    # in its own shell and be lost.
    logical_lines: list[str] = []
    current = ""
    for line in dogfood.splitlines():
        if line.endswith("\\"):
            current += line[:-1] + " "
        else:
            logical_lines.append(current + line)
            current = ""
    build_lines = [line for line in logical_lines if "$(COMPOSE)" in line and " build" in line]
    assert build_lines, "dogfood recipe must contain a compose build command"
    prefix = build_lines[0].split("$(COMPOSE)", 1)[0]
    for var in REQUIRED_SECRETS:
        placeholder = f"{var}=decepticon-render-only-placeholder"
        assert placeholder in prefix, (
            f"dogfood build must prefix the compose invocation with a "
            f"render-only placeholder for {var} in the same logical "
            "recipe line: no .env exists until the launcher onboards, "
            "and Compose resolves required interpolations even for build"
        )


def test_pre_onboard_compose_renders_without_env_file(tmp_path: Path) -> None:
    if shutil.which("docker") is None:
        pytest.skip("Docker Compose CLI is unavailable")
    if subprocess.run(["docker", "compose", "version"], capture_output=True).returncode:
        pytest.skip("Docker Compose plugin is unavailable")
    shutil.copyfile(COMPOSE, tmp_path / "docker-compose.yml")
    env = os.environ.copy()
    for key in tuple(env):
        if key in REQUIRED_SECRETS or key.startswith("COMPOSE_"):
            env.pop(key)

    def render() -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [
                "docker",
                "compose",
                "--profile",
                "cli",
                "--profile",
                "openshell",
                "config",
                "--quiet",
            ],
            cwd=tmp_path,
            env=env,
            capture_output=True,
            text=True,
        )

    missing = render()
    assert missing.returncode != 0, "missing secrets must fail closed before onboarding"
    for key in REQUIRED_SECRETS:
        env[key] = "decepticon-render-only-placeholder"
    rendered = render()
    assert rendered.returncode == 0, rendered.stderr


@pytest.mark.parametrize(
    "password,expected", [("DecepticonBhceLocal2026!", 1), ("random-installation-secret", 0)]
)
def test_bhce_admin_legacy_guard(password: str, expected: int) -> None:
    guard = ROOT / "containers/postgres-init/reject-legacy-bhce-admin.sh"
    result = subprocess.run(
        ["bash", str(guard)],
        env={"PATH": os.environ["PATH"], "BHCE_DEFAULT_ADMIN_PASSWORD": password},
        capture_output=True,
        text=True,
    )
    assert result.returncode == expected
    assert password not in result.stdout + result.stderr


def test_postgres_init_receives_bhce_admin_password() -> None:
    if shutil.which("docker") is None:
        pytest.skip("Docker Compose CLI is unavailable")
    env = os.environ.copy()
    for key in REQUIRED_SECRETS:
        env[key] = "render-only-test-value"
    result = subprocess.run(
        ["docker", "compose", "config", "--format", "json"],
        cwd=ROOT,
        env=env,
        capture_output=True,
        text=True,
    )
    assert result.returncode == 0, result.stderr
    postgres = json.loads(result.stdout)["services"]["postgres"]
    assert postgres["environment"]["BHCE_DEFAULT_ADMIN_PASSWORD"] == "render-only-test-value"
    init_mounts = [
        mount["source"]
        for mount in postgres["volumes"]
        if str(mount.get("target", "")).endswith("docker-entrypoint-initdb.d")
        or "postgres-init" in str(mount.get("source", ""))
    ]
    assert init_mounts, "postgres must mount the init scripts that run the admin guard"
    entrypoint = postgres["entrypoint"]
    assert entrypoint[:2] == ["bash", "-ec"]
    assert entrypoint[3] == "--"
    assert postgres["command"][:2] == ["postgres", "-c"]
    guard = (ROOT / "containers/postgres-init/reject-legacy-bhce-admin.sh").read_text()
    script = entrypoint[2].replace("$$", "$")
    assert script == guard + 'exec /usr/local/bin/docker-entrypoint.sh "$@"'
    rejected = subprocess.run(
        ["bash", "-ec", script, "--", "postgres"],
        env={"PATH": os.environ["PATH"], "BHCE_DEFAULT_ADMIN_PASSWORD": "DecepticonBhceLocal2026!"},
        capture_output=True,
        text=True,
        check=False,
    )
    assert rejected.returncode == 1
    assert "published legacy default" in rejected.stderr


def test_bhce_sidecar_invokes_admin_guard() -> None:
    if shutil.which("docker") is None:
        pytest.skip("Docker Compose CLI is unavailable")
    env = os.environ.copy()
    for key in REQUIRED_SECRETS:
        env[key] = "render-only-test-value"
    result = subprocess.run(
        ["docker", "compose", "--profile", "ad", "config", "--format", "json"],
        cwd=ROOT,
        env=env,
        capture_output=True,
        text=True,
    )
    assert result.returncode == 0, result.stderr
    sidecar = json.loads(result.stdout)["services"]["bhce-postgres-init"]
    assert sidecar["environment"]["BHCE_DEFAULT_ADMIN_PASSWORD"] == "render-only-test-value"
    assert any("published legacy default" in part for part in sidecar["command"])


def test_openshell_and_ad_host_ports_do_not_collide() -> None:
    if shutil.which("docker") is None:
        pytest.skip("Docker Compose CLI is unavailable")
    env = os.environ.copy()
    for key in REQUIRED_SECRETS:
        env[key] = "render-only-test-value"
    env.pop("BHCE_PORT", None)
    result = subprocess.run(
        [
            "docker",
            "compose",
            "--profile",
            "openshell",
            "--profile",
            "ad",
            "config",
            "--format",
            "json",
        ],
        cwd=ROOT,
        env=env,
        capture_output=True,
        text=True,
    )
    assert result.returncode == 0, result.stderr
    services = json.loads(result.stdout)["services"]
    gateway = {str(port["published"]) for port in services["openshell-gateway"]["ports"]}
    bhce = {str(port["published"]) for port in services["bhce"]["ports"]}
    assert gateway.isdisjoint(bhce), f"OpenShell and BHCE host ports collide: {gateway & bhce}"
