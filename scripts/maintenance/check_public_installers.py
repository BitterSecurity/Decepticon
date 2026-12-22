#!/usr/bin/env python3
"""Read-only check of public installer bytes against separately reviewed pins."""

import hashlib
import json
import os
import re
import sys
import urllib.request

URLS = {
    "shell": "https://decepticon.red/install",
    "powershell": "https://decepticon.red/install.ps1",
}
LATEST = "https://api.github.com/repos/BitterSecurity/Decepticon/releases/latest"


def fetch(url):
    request = urllib.request.Request(
        url,
        headers={
            "User-Agent": "decepticon-installer-integrity",
            "Accept": "application/vnd.github+json",
        },
    )
    if url == LATEST and (token := os.environ.get("GH_TOKEN")):
        request.add_unredirected_header("Authorization", f"Bearer {token}")
    with urllib.request.urlopen(request, timeout=30) as response:
        if response.geturl().split(":", 1)[0] != "https":
            raise ValueError("insecure redirect")
        data = response.read(2_000_001)
    if len(data) > 2_000_000:
        raise ValueError("response too large")
    return data


def check(tag, pins, get=fetch):
    if not re.fullmatch(r"v(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)", tag):
        raise ValueError("reviewed final release tag required")
    if set(pins) != set(URLS) or any(
        not re.fullmatch(r"[0-9a-f]{64}", pin) for pin in pins.values()
    ):
        raise ValueError("two reviewed SHA-256 pins required")
    release = json.loads(get(LATEST))
    if (
        release.get("tag_name") != tag
        or release.get("draft") is not False
        or release.get("prerelease") is not False
    ):
        raise ValueError("latest final release does not match reviewed tag")
    for name, url in URLS.items():
        if hashlib.sha256(get(url)).hexdigest() != pins[name]:
            raise ValueError(f"{name} installer differs from reviewed pin")
        print(f"{name}: bytes match reviewed SHA-256")
    print(f"Latest final GitHub release matches reviewed tag {tag}; scripts were not executed.")


if __name__ == "__main__":
    try:
        check(
            os.environ.get("REVIEWED_RELEASE_TAG", ""),
            {
                "shell": os.environ.get("REVIEWED_INSTALL_SHA256", ""),
                "powershell": os.environ.get("REVIEWED_INSTALL_PS1_SHA256", ""),
            },
        )
    except (OSError, ValueError, KeyError) as exc:
        sys.exit(f"public installer integrity: {exc}")
