#!/usr/bin/env python3
"""Block same-major candidates that cannot resolve the prior final's saved Work runs."""

import base64
import binascii
import json
import os
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
PIN = "runtime/quantum-agent/assets/work_graph_pin.sha256"
TAG = re.compile(r"^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(?:-rc\.[1-9][0-9]*)?$")
HEX = re.compile(r"^[0-9a-f]{64}$")


class GraphPinGateError(RuntimeError):
    """A release candidate does not meet the saved-run compatibility gate."""


def api_json(endpoint: str) -> dict[str, object]:
    response = json.loads(subprocess.check_output(["gh", "api", endpoint], text=True))
    if not isinstance(response, dict):
        raise GraphPinGateError(f"GitHub returned invalid JSON for {endpoint}")
    return response


def valid_pin(raw: str) -> str:
    pin = raw.strip()
    if not HEX.fullmatch(pin):
        raise GraphPinGateError("invalid Work graph pin")
    return pin


def pin_at(repo: str, tag: str) -> str:
    response = api_json(f"repos/{repo}/contents/{PIN}?ref={tag}")
    if response.get("encoding") != "base64" or not isinstance(response.get("content"), str):
        raise GraphPinGateError(f"missing Work graph pin at {tag}")
    encoded = "".join(response["content"].split())
    try:
        content = base64.b64decode(encoded, validate=True).decode("ascii")
    except (binascii.Error, ValueError, UnicodeDecodeError) as error:
        raise GraphPinGateError(f"invalid Work graph pin encoding at {tag}") from error
    return valid_pin(content)


def main() -> None:
    repo = os.environ.get("GITHUB_REPOSITORY", "")
    candidate = os.environ.get("GITHUB_REF_NAME", "")
    if repo != "BitterSecurity/Decepticon" or not (candidate_match := TAG.fullmatch(candidate)):
        raise GraphPinGateError("expected a Decepticon OSS release tag and repository")
    previous = api_json(f"repos/{repo}/releases/latest").get("tag_name")
    if (
        not isinstance(previous, str)
        or not (previous_match := TAG.fullmatch(previous))
        or "-" in previous
    ):
        raise GraphPinGateError("expected a prior final release")

    candidate_pin = pin_at(repo, candidate)
    if candidate_pin != valid_pin((ROOT / PIN).read_text()):
        raise GraphPinGateError("candidate Work graph pin differs from tagged source")
    if candidate_match.group(1) != previous_match.group(1):
        print(f"Work graph compatibility with {previous} requires major-release migration review.")
        return
    previous_pin = pin_at(repo, previous)
    if candidate_pin != previous_pin:
        raise GraphPinGateError(
            f"saved-run graph pin changed since {previous}; same-major release is blocked "
            "until a reviewed compatibility or migration path is implemented and qualified"
        )
    print(f"Saved-run graph pin matches prior final {previous}.")


if __name__ == "__main__":
    try:
        main()
    except (GraphPinGateError, OSError, subprocess.CalledProcessError) as error:
        print(f"Work graph release gate: {error}", file=sys.stderr)
        raise SystemExit(1) from error
