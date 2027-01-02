"""Shared offline consent cases. Never construct a sender."""

import json
from pathlib import Path
from uuid import UUID

import pytest

from decepticon.telemetry.config import resolve_config

CONTRACT = Path(__file__).resolve().parents[5] / "contracts/privacy/consent.json"
CASES = json.loads(CONTRACT.read_text(encoding="utf-8"))
ENV_KEYS = {
    "choice": "DECEPTICON_TELEMETRY",
    "endpoint": "DECEPTICON_TELEMETRY_ENDPOINT",
    "dnt": "DO_NOT_TRACK",
    "benchmark": "BENCHMARK_MODE",
}


@pytest.mark.parametrize("case", CASES, ids=lambda case: case["name"])
def test_offline_consent(case: dict, tmp_path: Path) -> None:
    assert not case.keys() - ENV_KEYS.keys() - {"name", "saved", "opt_out", "mode", "enabled"}
    env = {key: case[field] for field, key in ENV_KEYS.items() if field in case}
    env["DECEPTICON_HOME"] = str(tmp_path)
    directory = tmp_path / "telemetry"
    if "saved" in case or case.get("opt_out"):
        directory.mkdir()
    if "saved" in case:
        (directory / "mode").write_text(case["saved"], encoding="utf-8")
    if case.get("opt_out"):
        (directory / "opt_out").touch()

    config = resolve_config(env)
    assert config.mode.value == case["mode"]
    assert config.enabled is case["enabled"]
    if not config.enabled:
        assert UUID(config.install_id).int == 0
        assert config.finding_key_secret is None
        assert not (directory / "install_id").exists()
        assert not (directory / "finding_key_secret").exists()
