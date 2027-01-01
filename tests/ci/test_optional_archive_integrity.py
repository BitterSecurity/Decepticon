"""Exercise the Dockerfile guard without downloading or installing packages."""

import hashlib
import os
import re
import shutil
import subprocess
from pathlib import Path

import pytest

DOCKERFILE = Path(__file__).resolve().parents[2] / "containers/sandbox.Dockerfile"
BLOCK = (
    DOCKERFILE.read_text()
    .split("ARG INSTALL_REVERSING=false", 1)[1]
    .split("ENV GHIDRA_INSTALL_DIR", 1)[0]
)


def test_archive_pin_matches_release() -> None:
    # NationalSecurityAgency/ghidra release Ghidra_12.1_build, asset dated 20260513.
    assert "ARG GHIDRA_VERSION=12.1\n" in BLOCK
    assert "ARG GHIDRA_BUILD_DATE=20260513\n" in BLOCK
    assert (
        "ARG GHIDRA_SHA256=aa5cbcbbf48f41ca185fce900e19592f1ade4cd5994eb6e0ede468dac8a6f302\n"
        in BLOCK
    )


@pytest.mark.skipif(not shutil.which("sha256sum") or not shutil.which("sh"), reason="POSIX tools")
@pytest.mark.parametrize(
    ("enabled", "pin", "expected"),
    [
        ("false", "", "skipped"),
        ("true", "", "rejected"),
        ("true", "a" * 63, "rejected"),
        ("true", "g" * 64, "rejected"),
        ("true", "a" * 64 + "\n", "rejected"),
        ("true", "0" * 64, "mismatch"),
        ("true", hashlib.sha256(b"fixture").hexdigest(), "verified"),
    ],
)
def test_archive_gate(tmp_path: Path, enabled: str, pin: str, expected: str) -> None:
    body = BLOCK[BLOCK.index('if [ "$INSTALL_REVERSING"') :].replace("/tmp/ghidra.zip", "archive")
    # Restrict executable lookup to the real checksum utility and shell builtins.
    checksum = shutil.which("sha256sum")
    shell = shutil.which("sh")
    assert checksum and shell
    (tmp_path / "sha256sum").symlink_to(checksum)
    script = """
    curl() { printf fixture > archive; }
    unzip() { printf extracted > extraction; }
    mv() { :; }
    rm() { :; }
    """
    script += re.sub(r"apt-get (?:update|install)", ":", body)
    result = subprocess.run(
        [shell, "-c", script],
        cwd=tmp_path,
        env={
            **os.environ,
            "PATH": str(tmp_path),
            "INSTALL_REVERSING": enabled,
            "GHIDRA_SHA256": pin,
        },
        capture_output=True,
        check=False,
    )
    assert (result.returncode == 0) == (expected in {"verified", "skipped"})
    assert (tmp_path / "archive").exists() == (expected in {"verified", "mismatch"})
    assert (tmp_path / "extraction").exists() == (expected == "verified")
