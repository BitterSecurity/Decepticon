"""The Rust runtime asserts the same bundle-selection fixture, so both loaders agree."""

import json
from pathlib import Path

import pytest

from decepticon_core.plugin_loader import explain_enabled_bundles

FIXTURE = (
    Path(__file__).resolve().parents[3]
    / "runtime/quantum-agent/tests/fixtures/plugin_allowlist_parity.json"
)
CASES = json.loads(FIXTURE.read_text())["cases"]


def _case_id(case: dict) -> str:
    return f"env={case['env']!r}" if "env" in case else f"config={case['config']}"


@pytest.mark.parametrize("case", CASES, ids=_case_id)
def test_fixture_matches_python_loader(
    case: dict, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.chdir(tmp_path)
    monkeypatch.delenv("DECEPTICON_PLUGINS", raising=False)
    if "env" in case:
        monkeypatch.setenv("DECEPTICON_PLUGINS", case["env"])
    else:
        (tmp_path / ".decepticon.toml").write_text(f"[plugins]\nenabled = {case['config']}\n")
    resolution = explain_enabled_bundles()
    enabled = resolution.enabled
    assert {
        "standard": "*" in enabled or "standard" in enabled,
        "plugins": "*" in enabled or "plugins" in enabled,
    } == {"standard": case["standard"], "plugins": case["plugins"]}
    assert resolution.source == case["source"]
    assert resolution.value == case["value"]
    assert sorted(enabled) == case["enabled"]
