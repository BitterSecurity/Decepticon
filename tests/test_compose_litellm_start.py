"""Render the LiteLLM Compose start contract for the published image."""

from __future__ import annotations

import json
import os
import shutil
import subprocess
from pathlib import Path

import pytest

COMPOSE = Path(__file__).resolve().parents[1] / "docker-compose.yml"


def _rendered_litellm(tmp_path: Path, extra_env: dict[str, str] | None = None) -> dict:
    if shutil.which("docker") is None:
        pytest.skip("Docker CLI is unavailable")
    env = {
        **os.environ,
        "LITELLM_MASTER_KEY": "test-fixture-master-key",
        "LITELLM_SALT_KEY": "test-fixture-salt-key",
        "POSTGRES_PASSWORD": "test-fixture-postgres",
        "QUANTUM_ASSISTANT_JOURNAL_KEY_HEX": "11" * 32,
        "QUANTUM_CRON_AUTH_KEY_HEX": "33" * 32,
        "NEO4J_PASSWORD": "test-fixture-neo4j",
        "BHCE_POSTGRES_PASSWORD": "test-fixture-bhce-postgres",
        "BHCE_NEO4J_PASSWORD": "test-fixture-bhce-neo4j",
        "BHCE_DEFAULT_ADMIN_PASSWORD": "test-fixture-bhce-admin",
        "BHCE_JWT_SIGNING_KEY": "test-fixture-bhce-jwt",
    }
    if extra_env:
        env.update(extra_env)
    dotenv = tmp_path / ".env"
    dotenv.write_text("")
    result = subprocess.run(
        [
            "docker",
            "compose",
            "--project-directory",
            str(tmp_path),
            "--env-file",
            str(dotenv),
            "-f",
            str(COMPOSE),
            "config",
            "--format",
            "json",
        ],
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    assert result.returncode == 0, result.stderr
    return json.loads(result.stdout)["services"]["litellm"]


def test_litellm_compose_starts_root_and_passes_runtime_user(tmp_path: Path) -> None:
    service = _rendered_litellm(tmp_path)
    assert service["user"] in {"0:0", "0"}
    environment = service["environment"]
    assert environment["HOME"] == "/tmp/decepticon-home"
    assert environment["DECEPTICON_LITELLM_USER"] == "10001:10001"
    assert service["entrypoint"][:3] == ["python", "-I", "-c"]
    assert "def drop_privileges" in service["entrypoint"][3]


def test_litellm_compose_keeps_selected_runtime_user(tmp_path: Path) -> None:
    service = _rendered_litellm(tmp_path, {"DECEPTICON_LITELLM_USER": "1000:1000"})
    assert service["user"] in {"0:0", "0"}
    assert service["environment"]["DECEPTICON_LITELLM_USER"] == "1000:1000"


def test_make_limits_optional_mounts_to_configured_providers(tmp_path: Path) -> None:
    if shutil.which("make") is None:
        pytest.skip("GNU Make is unavailable")
    providers = ("gemini", "copilot", "grok", "perplexity")
    tokens = {}
    for name in providers:
        path = tmp_path / ".config" / name / "tokens.json"
        path.parent.mkdir(parents=True)
        path.write_text("{}")
        tokens[name] = path
    vertex = tmp_path / "vertex.json"
    vertex.write_text("{}")

    def mounts(settings: str) -> list[str]:
        (tmp_path / ".env").write_text(settings)
        names = [f"{name.upper()}_TOKENS_VOLUME" for name in providers]
        names.append("VERTEX_CREDENTIALS_VOLUME")
        recipe = "show-mounts:\n\t@printf '%s\\n' " + " ".join('"$$' + name + '"' for name in names)
        result = subprocess.run(
            [
                "make",
                "--no-print-directory",
                "-f",
                str(COMPOSE.parent / "Makefile"),
                "-f",
                "-",
                "show-mounts",
            ],
            input=recipe + "\n",
            env={"HOME": str(tmp_path), "PATH": os.environ["PATH"]},
            cwd=tmp_path,
            capture_output=True,
            check=True,
            timeout=10,
            text=True,
        )
        return result.stdout.splitlines()

    empty = ["/dev/null"] * 5
    assert mounts("") == empty
    assert mounts(f"GOOGLE_APPLICATION_CREDENTIALS={vertex}\n") == empty
    assert mounts("DECEPTICON_AUTH_GEMINI=true\nDECEPTICON_AUTH_GEMINI=false\n") == empty
    assert mounts("DECEPTICON_AUTH_GEMINI=true\n export DECEPTICON_AUTH_GEMINI = false\n") == empty
    for index, name in enumerate(providers):
        expected = empty.copy()
        expected[index] = str(tokens[name])
        assert mounts(f'DECEPTICON_AUTH_{name.upper()}="true"\n') == expected
    assert mounts(f"GOOGLE_APPLICATION_CREDENTIALS={vertex}\nVERTEXAI_PROJECT=fixture\n") == [
        *empty[:4],
        str(vertex),
    ]
    tokens["gemini"].unlink()
    tokens["gemini"].mkdir()
    assert mounts("DECEPTICON_AUTH_GEMINI=true\n") == empty
