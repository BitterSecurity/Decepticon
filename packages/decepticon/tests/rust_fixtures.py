"""Reads and writes the tool results that the Rust tests replay."""

from __future__ import annotations

import json
import re
from pathlib import Path
from typing import Any

#: Splits fake tokens in the recorded files, so that secret scanners do not
#: take them for real ones. The Rust tests remove it in ``python_tool::parity::read_fixture``.
_CUT = "<cut>"
_TOKEN_START = re.compile(
    r"(AKIA|ASIA|gh[pousr]_|github_pat_|glpat-|xox[abeoprs]-|SG\.|SK(?=[0-9a-fA-F]{32})|npm_|hf_"
    r"|eyJ|sk_(?:test|live)_|dop_v1_|AW\w_key '|AW\w_SECRET_ACCESS_KEY\": \""
    r"|(?<![A-Za-z])sk-(?:ant-|kimi-|or-|proj-)?|AIza|xai-|gsk_|nvapi-|ci_live_)(?=[\w./+=-]{10})"
)


def read_fixture(path: Path) -> dict[str, Any]:
    return json.loads(path.read_text(encoding="utf-8").replace(_CUT, ""))


def write_fixture(path: Path, recorded: dict[str, Any], *, ensure_ascii: bool = False) -> None:
    text = json.dumps(recorded, indent=1, ensure_ascii=ensure_ascii) + "\n"
    path.write_text(_TOKEN_START.sub(rf"\1{_CUT}", text), encoding="utf-8")
