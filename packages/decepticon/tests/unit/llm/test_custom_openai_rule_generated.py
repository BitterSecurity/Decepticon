"""Generated Go, TypeScript, and Rust helpers stay aligned with the Python rule."""

from __future__ import annotations

import subprocess
import sys
from pathlib import Path

_ROOT = Path(__file__).resolve().parents[5]


def test_generated_custom_openai_rule_is_current() -> None:
    result = subprocess.run(
        [sys.executable, str(_ROOT / "scripts/generate_custom_openai_rule.py"), "--check"],
        check=False,
        capture_output=True,
        text=True,
    )
    assert result.returncode == 0, result.stderr
