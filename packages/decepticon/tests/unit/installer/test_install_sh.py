"""Behavior tests for the Bash installer."""

from __future__ import annotations

import hashlib
import json
import os
import subprocess
from pathlib import Path

import pytest

REPO_ROOT = Path(__file__).parents[5]
INSTALL_SCRIPT = REPO_ROOT / "scripts" / "install.sh"


def test_stable_resolver_reads_release_payload_from_curl(tmp_path: Path) -> None:
    script_without_main = INSTALL_SCRIPT.read_text(encoding="utf-8").rsplit('\nmain "$@"', 1)[0]
    releases = [
        {
            "tag_name": "v1.2.3",
            "published_at": "2020-01-01T00:00:00Z",
            "draft": False,
            "prerelease": False,
        },
        {
            "tag_name": "v9.0.0",
            "published_at": "2999-01-01T00:00:00Z",
            "draft": False,
            "prerelease": False,
        },
        {
            "tag_name": "v8.0.0",
            "published_at": "2020-01-01T00:00:00Z",
            "draft": True,
            "prerelease": False,
        },
        {
            "tag_name": "v7.0.0-rc.1",
            "published_at": "2020-01-01T00:00:00Z",
            "draft": False,
            "prerelease": True,
        },
    ]
    harness = tmp_path / "resolve-stable.sh"
    harness.write_text(
        f"""{script_without_main}
curl() {{
    printf '%s' "$RELEASES_JSON"
}}
resolve_stable_soaked
""",
        encoding="utf-8",
    )
    env = os.environ | {
        "DECEPTICON_STABLE_SOAK_DAYS": "7",
        "RELEASES_JSON": json.dumps(releases),
    }

    completed = subprocess.run(
        ["bash", str(harness)],
        check=True,
        capture_output=True,
        env=env,
        text=True,
    )

    assert completed.stdout.strip() == "1.2.3"


def run_installer_function(
    tmp_path: Path, commands: str, overrides: dict[str, str]
) -> subprocess.CompletedProcess[str]:
    script_without_main = INSTALL_SCRIPT.read_text(encoding="utf-8").rsplit('\nmain "$@"', 1)[0]
    harness = tmp_path / "installer-harness.sh"
    harness.write_text(f"{script_without_main}\n{commands}\n", encoding="utf-8")
    env = os.environ | {"CHANNEL": "stable", "VERSION": "", "BRANCH": "main"} | overrides
    return subprocess.run(
        ["bash", str(harness)], capture_output=True, env=env, text=True, check=False
    )


@pytest.mark.parametrize("channel", ["stable", "latest", "", "  ", "garbage"])
def test_resolver_follows_repository_redirects(tmp_path: Path, channel: str) -> None:
    completed = run_installer_function(
        tmp_path,
        r"""
curl() {
    local follow=false arg url=""
    for arg in "$@"; do
        case "$arg" in
            --location|-*L*) follow=true ;;
            https://*) url="$arg" ;;
        esac
    done
    if [[ "$follow" == false ]]; then
        printf '%s' '{"message":"Moved Permanently","url":"https://api.github.com/repositories/123/releases"}'
    elif [[ "$url" == *releases/latest ]]; then
        printf '%s' '{"tag_name":"v1.2.4"}'
    else
        printf '%s' '[{"tag_name":"v1.2.3","published_at":"2020-01-01T00:00:00Z","draft":false,"prerelease":false}]'
    fi
}
resolve_version
printf '%s\n' "$DECEPTICON_VERSION" "$RAW_BASE"
""",
        {"CHANNEL": channel},
    )

    assert completed.returncode == 0, completed.stderr
    version = "1.2.3" if channel == "stable" else "1.2.4"
    assert completed.stdout.splitlines()[-2:] == [
        version,
        f"https://raw.githubusercontent.com/BitterSecurity/Decepticon/v{version}",
    ]


@pytest.mark.parametrize("version", ["1.2.3", "v1.2.3"])
def test_explicit_version_pins_configs_without_api_lookup(tmp_path: Path, version: str) -> None:
    completed = run_installer_function(
        tmp_path,
        """
curl() { echo "Unexpected API lookup" >&2; exit 99; }
resolve_version
printf '%s\\n' "$DECEPTICON_VERSION" "$RAW_BASE"
""",
        {"VERSION": version},
    )

    assert completed.returncode == 0, completed.stderr
    assert completed.stdout.splitlines() == [
        "1.2.3",
        "https://raw.githubusercontent.com/BitterSecurity/Decepticon/v1.2.3",
    ]


def test_unresolved_version_hint_sets_environment_for_bash(tmp_path: Path) -> None:
    completed = run_installer_function(
        tmp_path,
        """
# Use a supported architecture without consulting the host.
uname() { if [[ "$1" == -m ]]; then echo x86_64; else echo Linux; fi; }
DECEPTICON_VERSION=stable
create_launcher "$TEST_BIN"
""",
        {"TEST_BIN": str(tmp_path / "bin")},
    )

    assert completed.returncode == 1
    assert "curl -fsSL https://decepticon.red/install | VERSION=1.2.3 bash" in completed.stderr


@pytest.mark.parametrize("stable_lookup", ["no_python", "api_error"])
def test_stable_lookup_failure_preserves_latest_fallback(
    tmp_path: Path, stable_lookup: str
) -> None:
    completed = run_installer_function(
        tmp_path,
        r"""
command() {
    if [[ "$LOOKUP" == no_python && "$*" == '-v python3' ]]; then
        return 1
    fi
    builtin command "$@"
}
curl() {
    if [[ "$*" == *releases/latest ]]; then
        printf '%s' '{"tag_name":"v1.2.4"}'
    else
        printf '%s' '{"message":"API rate limit exceeded"}'
    fi
}
resolve_version
printf '%s\n' "$DECEPTICON_VERSION" "$RAW_BASE"
""",
        {"LOOKUP": stable_lookup},
    )

    assert completed.returncode == 0, completed.stderr
    assert completed.stdout.splitlines()[-2:] == [
        "1.2.4",
        "https://raw.githubusercontent.com/BitterSecurity/Decepticon/v1.2.4",
    ]


# ── Signature verification (Sigstore bundle over manifest) ───────────────

MOCK_SIGNATURE_CURL = r"""
curl() {
    local out="" prev="" url=""
    for arg in "$@"; do
        if [[ "$prev" == "-o" ]]; then out="$arg"; prev=""; continue; fi
        case "$arg" in
            -o) prev="-o" ;;
            https://*) url="$arg" ;;
        esac
    done
    case "$url" in
        *.bundle)
            if [[ "${BUNDLE_PRESENT:-1}" == "1" ]]; then
                printf 'fake-bundle' > "$out"
                return 0
            fi
            return 22
            ;;
        *config-checksums.txt)
            cp "$MANIFEST_SRC" "$out"
            return 0
            ;;
        *) return 22 ;;
    esac
}
"""


def _write_fake_cosign(tmp_path: Path) -> Path:
    bin_dir = tmp_path / "fake-bin"
    bin_dir.mkdir(exist_ok=True)
    cosign = bin_dir / "cosign"
    cosign.write_text(
        """#!/usr/bin/env bash
last=""
for arg in "$@"; do last="$arg"; done
if [[ "${COSIGN_FAIL:-0}" == "1" ]]; then exit 1; fi
if [[ -n "${SIGNED_FILE:-}" ]] && ! cmp -s "$SIGNED_FILE" "$last"; then
    echo "artifact does not match signature" >&2
    exit 1
fi
exit 0
""",
        encoding="utf-8",
    )
    cosign.chmod(0o755)
    return bin_dir


def _signature_env(bin_dir: Path | None = None, **overrides: str) -> dict[str, str]:
    env = {
        "DECEPTICON_VERSION": "2.3.0",
        "BUNDLE_PRESENT": "1",
        "PATH": f"{bin_dir}:{os.environ['PATH']}" if bin_dir else os.environ["PATH"],
    }
    env.update(overrides)
    return env


def test_asset_signature_valid_manifest_proceeds(tmp_path: Path) -> None:
    signed = tmp_path / "signed.txt"
    manifest = tmp_path / "manifest.txt"
    content = "abc123  docker-compose.yml\n"
    signed.write_text(content, encoding="utf-8")
    manifest.write_text(content, encoding="utf-8")
    bin_dir = _write_fake_cosign(tmp_path)

    completed = run_installer_function(
        tmp_path,
        MOCK_SIGNATURE_CURL
        + """
verify_asset_signature "config-checksums.txt" "$MANIFEST"
printf 'PROCEEDED\\n'
""",
        _signature_env(bin_dir, MANIFEST=str(manifest), SIGNED_FILE=str(signed)),
    )

    assert completed.returncode == 0, completed.stderr
    assert "Verified Sigstore bundle for config-checksums.txt" in completed.stdout
    assert "PROCEEDED" in completed.stdout


@pytest.mark.parametrize("skip_verify", ["0", "1"])
def test_asset_signature_tampered_manifest_aborts_fail_closed(
    tmp_path: Path, skip_verify: str
) -> None:
    signed = tmp_path / "signed.txt"
    manifest = tmp_path / "manifest.txt"
    signed.write_text("abc123  config/litellm.yaml\n", encoding="utf-8")
    manifest.write_text("abc123  config/litellm.yaml\ntampered\n", encoding="utf-8")
    bin_dir = _write_fake_cosign(tmp_path)
    env = _signature_env(bin_dir, MANIFEST=str(manifest), SIGNED_FILE=str(signed))
    if skip_verify == "1":
        env["DECEPTICON_SKIP_VERIFY"] = "1"

    completed = run_installer_function(
        tmp_path,
        MOCK_SIGNATURE_CURL
        + """
verify_asset_signature "config-checksums.txt" "$MANIFEST"
printf 'PROCEEDED\\n'
""",
        env,
    )

    assert completed.returncode == 1
    assert "Sigstore verification failed for config-checksums.txt" in completed.stderr
    assert "PROCEEDED" not in completed.stdout


def test_asset_signature_absent_legacy_release_warns_once_and_proceeds(
    tmp_path: Path,
) -> None:
    manifest = tmp_path / "manifest.txt"
    manifest.write_text("abc123  docker-compose.yml\n", encoding="utf-8")

    completed = run_installer_function(
        tmp_path,
        MOCK_SIGNATURE_CURL
        + """
verify_asset_signature "config-checksums.txt" "$MANIFEST"
verify_asset_signature "checksums.txt" "$MANIFEST"
printf 'PROCEEDED\\n'
""",
        _signature_env(
            None, DECEPTICON_VERSION="2.2.9", BUNDLE_PRESENT="0", MANIFEST=str(manifest)
        ),
    )

    assert completed.returncode == 0, completed.stderr
    combined = completed.stdout + completed.stderr
    assert combined.count("has no Sigstore bundle") == 1
    assert "PROCEEDED" in completed.stdout


def test_asset_signature_absent_on_230_aborts_unless_skip_verify(tmp_path: Path) -> None:
    manifest = tmp_path / "manifest.txt"
    manifest.write_text("abc123  docker-compose.yml\n", encoding="utf-8")
    commands = (
        MOCK_SIGNATURE_CURL
        + """
verify_asset_signature "config-checksums.txt" "$MANIFEST"
printf 'PROCEEDED\\n'
"""
    )

    failed = run_installer_function(
        tmp_path,
        commands,
        _signature_env(None, BUNDLE_PRESENT="0", MANIFEST=str(manifest)),
    )
    assert failed.returncode == 1
    assert "must publish config-checksums.txt.bundle" in failed.stderr
    assert "PROCEEDED" not in failed.stdout

    skipped = run_installer_function(
        tmp_path,
        commands,
        _signature_env(
            None,
            BUNDLE_PRESENT="0",
            MANIFEST=str(manifest),
            DECEPTICON_SKIP_VERIFY="1",
        ),
    )
    assert skipped.returncode == 0, skipped.stderr
    assert "DECEPTICON_SKIP_VERIFY=1 is set" in skipped.stdout
    assert "PROCEEDED" in skipped.stdout


def test_asset_signature_container_failure_aborts_unless_skip_verify(
    tmp_path: Path,
) -> None:
    manifest = tmp_path / "manifest.txt"
    manifest.write_text("abc123  docker-compose.yml\n", encoding="utf-8")
    commands = (
        MOCK_SIGNATURE_CURL
        + """
docker() { return 17; }
verify_asset_signature "config-checksums.txt" "$MANIFEST"
printf 'PROCEEDED\\n'
"""
    )

    failed = run_installer_function(
        tmp_path,
        commands,
        _signature_env(None, BUNDLE_PRESENT="1", MANIFEST=str(manifest)),
    )
    assert failed.returncode == 1
    assert "Sigstore verification failed" in failed.stderr
    assert "PROCEEDED" not in failed.stdout

    skipped = run_installer_function(
        tmp_path,
        commands,
        _signature_env(
            None,
            BUNDLE_PRESENT="1",
            MANIFEST=str(manifest),
            DECEPTICON_SKIP_VERIFY="1",
        ),
    )
    assert skipped.returncode == 0, skipped.stderr
    assert "DECEPTICON_SKIP_VERIFY=1 is set" in skipped.stdout
    assert "PROCEEDED" in skipped.stdout


def _config_manifest_fixture(tmp_path: Path) -> tuple[Path, str]:
    install_dir = tmp_path / "install"
    (install_dir / "config").mkdir(parents=True)
    files = {
        "docker-compose.yml": "compose: v1\n",
        "config/litellm.yaml": "litellm: v1\n",
        ".env.example": "ENV=1\n",
    }
    lines: list[str] = []
    for rel, content in files.items():
        target = install_dir / rel
        target.write_text(content, encoding="utf-8")
        digest = hashlib.sha256(content.encode("utf-8")).hexdigest()
        lines.append(f"{digest}  {rel}\n")
    return install_dir, "".join(lines)


def test_config_manifest_valid_signature_verifies_hashes(tmp_path: Path) -> None:
    install_dir, manifest_content = _config_manifest_fixture(tmp_path)
    signed = tmp_path / "signed.txt"
    signed.write_text(manifest_content, encoding="utf-8")
    manifest_src = tmp_path / "manifest-src.txt"
    manifest_src.write_text(manifest_content, encoding="utf-8")
    bin_dir = _write_fake_cosign(tmp_path)

    completed = run_installer_function(
        tmp_path,
        MOCK_SIGNATURE_CURL
        + """
verify_config_manifest "$INSTALL_DIR"
printf 'PROCEEDED\\n'
""",
        _signature_env(
            bin_dir,
            INSTALL_DIR=str(install_dir),
            MANIFEST_SRC=str(manifest_src),
            SIGNED_FILE=str(signed),
            BUNDLE_PRESENT="1",
        ),
    )

    assert completed.returncode == 0, completed.stderr
    assert "Verified Sigstore bundle for config-checksums.txt" in completed.stdout
    assert "Verifying configuration files against release manifest" in completed.stdout
    assert "PROCEEDED" in completed.stdout
    assert not (install_dir / ".config-checksums.txt").exists()


def test_config_manifest_tampered_config_file_fails_checksum_after_valid_signature(
    tmp_path: Path,
) -> None:
    install_dir, manifest_content = _config_manifest_fixture(tmp_path)
    signed = tmp_path / "signed.txt"
    signed.write_text(manifest_content, encoding="utf-8")
    manifest_src = tmp_path / "manifest-src.txt"
    manifest_src.write_text(manifest_content, encoding="utf-8")
    (install_dir / "config" / "litellm.yaml").write_text("litellm: tampered\n", encoding="utf-8")
    bin_dir = _write_fake_cosign(tmp_path)

    completed = run_installer_function(
        tmp_path,
        MOCK_SIGNATURE_CURL
        + """
verify_config_manifest "$INSTALL_DIR"
printf 'PROCEEDED\\n'
""",
        _signature_env(
            bin_dir,
            INSTALL_DIR=str(install_dir),
            MANIFEST_SRC=str(manifest_src),
            SIGNED_FILE=str(signed),
            BUNDLE_PRESENT="1",
        ),
    )

    assert completed.returncode == 1
    assert "Sigstore verification failed" not in completed.stderr
    assert "Checksum mismatch for config/litellm.yaml" in completed.stderr
    assert "PROCEEDED" not in completed.stdout


def test_config_manifest_tampered_manifest_fails_signature_not_checksum(
    tmp_path: Path,
) -> None:
    install_dir, manifest_content = _config_manifest_fixture(tmp_path)
    signed = tmp_path / "signed.txt"
    signed.write_text(manifest_content, encoding="utf-8")
    manifest_src = tmp_path / "manifest-src.txt"
    manifest_src.write_text(manifest_content + "tampered\n", encoding="utf-8")
    bin_dir = _write_fake_cosign(tmp_path)

    completed = run_installer_function(
        tmp_path,
        MOCK_SIGNATURE_CURL
        + """
verify_config_manifest "$INSTALL_DIR"
printf 'PROCEEDED\\n'
""",
        _signature_env(
            bin_dir,
            INSTALL_DIR=str(install_dir),
            MANIFEST_SRC=str(manifest_src),
            SIGNED_FILE=str(signed),
            BUNDLE_PRESENT="1",
        ),
    )

    assert completed.returncode == 1
    assert "Sigstore verification failed for config-checksums.txt" in completed.stderr
    assert "Checksum mismatch" not in completed.stderr
    assert "PROCEEDED" not in completed.stdout
