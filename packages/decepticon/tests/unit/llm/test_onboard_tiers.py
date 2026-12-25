"""Verify generated role_model_catalog parity and shared onboarding tier cases."""

from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path
from unittest.mock import patch

import pytest

from decepticon.llm import factory
from decepticon_core.types import llm

ROOT = Path(__file__).resolve().parents[5]
GENERATOR = ROOT / "scripts/generate_role_model_catalog.py"
RUST_CATALOG = ROOT / "runtime/quantum-agent/role_model_catalog.json"
LAUNCHER_CATALOG = ROOT / "clients/launcher/internal/config/role_model_catalog.json"
SHARED_CASES = ROOT / "clients/launcher/cmd/testdata/onboard_tiers.json"


def test_generated_role_model_catalogs_are_in_sync() -> None:
    result = subprocess.run(
        [sys.executable, str(GENERATOR), "--check"],
        cwd=ROOT,
        capture_output=True,
        text=True,
        check=False,
    )
    assert result.returncode == 0, result.stderr or result.stdout
    assert LAUNCHER_CATALOG.read_bytes() == RUST_CATALOG.read_bytes()


def test_onboard_credentials_and_tiers(tmp_path: Path) -> None:
    cases = json.loads(SHARED_CASES.read_text(encoding="utf-8"))
    for case in cases:
        prefix = case["prefix"]
        key = prefix + case.get("fill", "q") * (case["length"] - len(prefix))
        env = {
            "HOME": str(tmp_path),
            "MISTRAL_API_KEY": "m" * 32,
            "DECEPTICON_AUTH_PRIORITY": "mistral_api," + case["method"],
            case["field"]: f" {key} ",
        }
        with patch.dict(os.environ, env, clear=True):
            priority, _ = factory._parse_auth_priority()
            methods = factory._detect_available_methods(priority)
            assert methods == (priority if case["low"] else priority[:1])
            creds = factory._resolve_credentials()
            assert creds.methods == methods
            assert bool(llm.resolve_chain(llm.Tier.LOW, creds)) == case["low"]
            for profile in llm.ModelProfile:
                if not case["low"] and profile != llm.ModelProfile.MAX:
                    with pytest.raises(ValueError, match="Empty chains: low"):
                        factory._validate_chain_coverage(creds, profile)
                else:
                    factory._validate_chain_coverage(creds, profile)
