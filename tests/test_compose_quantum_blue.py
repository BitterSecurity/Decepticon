from __future__ import annotations

from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
QUANTUM = ROOT / "docker-compose.quantum.yml"
DEFAULT = ROOT / "docker-compose.yml"


def test_quantum_overlay_forwards_blue_vars_without_bs_autobot() -> None:
    overlay = QUANTUM.read_text(encoding="utf-8")
    assert "DECEPTICON_ENABLE_BLUE: ${DECEPTICON_ENABLE_BLUE:-0}" in overlay
    assert "DECEPTICON_BLUE_MODEL: ${DECEPTICON_BLUE_MODEL:-}" in overlay
    assert "AUTOBOT_MODEL: ${AUTOBOT_MODEL:-}" in overlay
    assert "BLUE_SENSOR_URL: http://blue-receiver:8082" in overlay
    assert "BLUE_MONITOR_URL: http://blue-monitor:8085" in overlay
    assert "bs-autobot" not in overlay
    assert "uv pip install" not in overlay


def test_default_compose_blue_branch_is_unchanged() -> None:
    default = DEFAULT.read_text(encoding="utf-8")
    assert 'uv pip install --python /app/.venv/bin/python "bs-autobot==0.1.1"' in default
