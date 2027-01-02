#!/usr/bin/env bash
# ─────────────────────────────────────────────────────────────────────
# Decepticon — One-line installer
#
# Preferred: download, read, then run the reviewed file.
#   curl -fsSL https://decepticon.red/install -o /tmp/decepticon-install.sh
#   # read /tmp/decepticon-install.sh
#   bash /tmp/decepticon-install.sh
#
# Shortcut, only after you trust the endpoint:
#   curl -fsSL https://decepticon.red/install | bash
#
# Environment variables:
#   CHANNEL              — Update channel (default: latest):
#                            stable — reviewed version on protected main
#                            latest — newest final release, immediately
#   VERSION              — Install a specific version (overrides CHANNEL)
#   DECEPTICON_HOME      — Install directory (default: ~/.decepticon)
#   SKIP_PULL            — Skip Docker image pull (default: false)
# ─────────────────────────────────────────────────────────────────────

set -euo pipefail

# ── Constants ─────────────────────────────────────────────────────
REPO="BitterSecurity/Decepticon"
BRANCH="${BRANCH:-main}"

# Update channels (both are final-only):
#   stable           — reviewed version on protected main
#   latest (default) — newest FINAL release, immediately
CHANNEL="$(printf '%s' "${CHANNEL:-latest}" | tr '[:upper:]' '[:lower:]' | tr -d '[:space:]')"
case "$CHANNEL" in
    stable) ;;
    *) CHANNEL="latest" ;;
esac
RAW_BASE="https://raw.githubusercontent.com/$REPO/$BRANCH"
# release asset base — same host every install, used for binary +
# checksum manifests. raw.githubusercontent.com hosts the source-tree
# copy of compose/litellm; their integrity is verified against
# config-checksums.txt fetched from RELEASE_BASE.
RELEASE_BASE="https://github.com/$REPO/releases/download"
# Pinned upstream verifier, used only when cosign is absent from the host.
# The container receives public release assets, never the Docker socket.
COSIGN_IMAGE="ghcr.io/sigstore/cosign/cosign@sha256:14c59b6bf8c81a92558aef3628978860e0ca4997797cff8d1bb363d61266134d"

# ── Colors ────────────────────────────────────────────────────────
RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
DIM='\033[0;2m'
BOLD='\033[1m'
NC='\033[0m'

# ── Helpers ───────────────────────────────────────────────────────
info()    { echo -e "${DIM}$*${NC}"; }
success() { echo -e "${GREEN}$*${NC}"; }
warn()    { echo -e "${YELLOW}$*${NC}"; }
error()   { echo -e "${RED}$*${NC}" >&2; }

# ── Pre-flight checks ────────────────────────────────────────────
preflight() {
    # curl
    if ! command -v curl >/dev/null 2>&1; then
        error "Error: curl is required but not installed."
        exit 1
    fi

    # Container runtime — Docker (preferred) OR Podman 4.4+ (compose v2
    # compatible). Honor explicit DECEPTICON_CONTAINER_RUNTIME override
    # if the user is on a non-default setup (e.g. nerdctl, Rancher Desktop).
    local rt="${DECEPTICON_CONTAINER_RUNTIME:-}"
    if [[ -z "$rt" ]]; then
        if command -v docker >/dev/null 2>&1 && docker info >/dev/null 2>&1; then
            rt="docker"
        elif command -v podman >/dev/null 2>&1 && podman info >/dev/null 2>&1; then
            rt="podman"
        else
            error "Error: no container runtime found."
            echo -e "${DIM}Install one of:${NC}"
            echo -e "${DIM}  Docker:  ${NC}https://docs.docker.com/get-docker/"
            echo -e "${DIM}  Podman:  ${NC}https://podman.io/docs/installation"
            echo -e "${DIM}  …or set DECEPTICON_CONTAINER_RUNTIME=nerdctl${NC}"
            exit 1
        fi
    elif ! command -v "$rt" >/dev/null 2>&1 || ! "$rt" info >/dev/null 2>&1; then
        error "Error: DECEPTICON_CONTAINER_RUNTIME=$rt requested but unusable."
        exit 1
    fi
    info "Container runtime: $rt"

    # Compose v2 — required for the multi-file `docker compose up --wait`
    # pattern. Docker Desktop ships it; Podman 4.4+ ships `podman compose`
    # built-in (fallback: the podman-compose Python wrapper).
    if [[ "$rt" == "docker" ]]; then
        if ! docker compose version >/dev/null 2>&1; then
            error "Error: Docker Compose v2 is required."
            echo -e "${DIM}Docker Compose is included with Docker Desktop.${NC}"
            echo -e "${DIM}For Linux: ${NC}https://docs.docker.com/compose/install/linux/"
            exit 1
        fi
    elif [[ "$rt" == "podman" ]]; then
        if ! podman compose --help >/dev/null 2>&1 \
            && ! command -v podman-compose >/dev/null 2>&1; then
            error "Error: 'podman compose' (Podman 4.4+) or 'podman-compose' is required."
            echo -e "${DIM}Install: ${NC}https://github.com/containers/podman-compose"
            exit 1
        fi
    fi

    # sha256 tool — required for download integrity verification. Linux
    # ships sha256sum; macOS ships shasum (-a 256). Either is acceptable.
    if ! command -v sha256sum >/dev/null 2>&1 \
        && ! command -v shasum     >/dev/null 2>&1; then
        error "Error: neither sha256sum nor shasum found."
        echo -e "${DIM}Install coreutils (Linux) or ensure /usr/bin/shasum (macOS) is on PATH.${NC}"
        exit 1
    fi
}

# Compute the sha256 of a file using whichever tool is available.
sha256_of() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{print $1}'
    else
        shasum -a 256 "$1" | awk '{print $1}'
    fi
}

# True when the caller explicitly opted out of integrity checks.
skip_verify() {
    [[ "${DECEPTICON_SKIP_VERIFY:-}" == "1" ]]
}

# Printed every time verification is skipped. Never silent.
announce_skip() {
    warn "DECEPTICON_SKIP_VERIFY=1 is set."
    warn "Checksum and signature checks are off for this install."
    warn "A compromised release or download can then execute as your user."
    warn "Unset it unless you reviewed this script and the files it downloads."
}

# $1 >= $2 for dotted numeric versions. Pre-release suffixes are ignored.
version_at_least() {
    local IFS=.
    local -a actual minimum
    read -r -a actual <<< "${1%%-*}"
    read -r -a minimum <<< "${2%%-*}"
    local i av bv
    for i in 0 1 2; do
        av="${actual[$i]:-0}"
        bv="${minimum[$i]:-0}"
        av="${av//[^0-9]/}"
        bv="${bv//[^0-9]/}"
        av="${av:-0}"
        bv="${bv:-0}"
        if ((10#$av > 10#$bv)); then
            return 0
        fi
        if ((10#$av < 10#$bv)); then
            return 1
        fi
    done
    return 0
}

UNSIGNED_WARNED=0
warn_unsigned_once() {
    local name="$1"
    if [[ "$UNSIGNED_WARNED" == "1" ]]; then
        return
    fi
    UNSIGNED_WARNED=1
    warn "v${DECEPTICON_VERSION} has no Sigstore bundle for ${name}."
    warn "SHA-256 still runs. It detects corruption, not a release signed by the same account that published the checksum."
}

# Verify a release asset's Sigstore bundle when one is published.
# Releases at or after 2.3.0 must publish one. Older releases warn once.
verify_bundle_in_container() (
    local bundle="$1" dest="$2" identity="$3"
    local issuer="${4:-https://token.actions.githubusercontent.com}"
    # Keep stage visible to the EXIT trap in macOS Bash 3.2.
    stage=$(mktemp -d)
    trap 'rm -rf "$stage"' EXIT
    cp "$bundle" "$stage/bundle"
    cp "$dest" "$stage/blob"
    chmod 755 "$stage"
    chmod 644 "$stage/bundle" "$stage/blob"
    docker run --rm --read-only --cap-drop=ALL \
        --security-opt no-new-privileges --tmpfs /tmp:rw,mode=1777 \
        --mount "type=bind,source=$stage,target=/verify,readonly" \
        -e HOME=/tmp "$COSIGN_IMAGE" verify-blob \
        --bundle /verify/bundle --certificate-identity "$identity" \
        --certificate-oidc-issuer "$issuer" \
        /verify/blob
)

verify_asset_signature() {
    local name="$1" dest="$2"
    local bundle bundle_url
    bundle="$(mktemp)"
    bundle_url="$RELEASE_BASE/v${DECEPTICON_VERSION}/${name}.bundle"
    if curl -fsSL "$bundle_url" -o "$bundle"; then
        local identity="https://github.com/BitterSecurity/Decepticon/.github/workflows/release.yml@refs/tags/v${DECEPTICON_VERSION}"
        local verified=0
        local used_container=0
        if command -v cosign >/dev/null 2>&1; then
            cosign verify-blob --bundle "$bundle" \
                --certificate-identity "$identity" \
                --certificate-oidc-issuer 'https://token.actions.githubusercontent.com' \
                "$dest" && verified=1
        else
            used_container=1
            info "Verifying ${name} with a digest-pinned cosign container."
            verify_bundle_in_container "$bundle" "$dest" "$identity" && verified=1
        fi
        if [[ "$verified" != "1" ]]; then
            rm -f "$bundle"
            if [[ "$used_container" == "1" ]] && skip_verify; then
                announce_skip
                return 0
            fi
            error "Sigstore verification failed for ${name}. Refusing to continue."
            exit 1
        fi
        rm -f "$bundle"
        info "Verified Sigstore bundle for ${name}."
        return 0
    fi
    rm -f "$bundle"
    if version_at_least "$DECEPTICON_VERSION" "2.3.0"; then
        error "v${DECEPTICON_VERSION} must publish ${name}.bundle. Refusing an unsigned release."
        error "Set DECEPTICON_SKIP_VERIFY=1 only after you have reviewed the files yourself."
        if skip_verify; then
            announce_skip
            return 0
        fi
        exit 1
    fi
    warn_unsigned_once "$name"
}

# Verify a single file against an "<expected_hash>  <ignored_filename>"
# manifest line. Aborts the installer on mismatch.
assert_sha256() {
    local file="$1" expected="$2" label="$3"
    if [[ -z "$expected" ]]; then
        error "Integrity check failed: no checksum recorded for $label."
        error "The release at v${DECEPTICON_VERSION} predates checksum verification."
        error "Either install a newer release (>=1.0.27) or set"
        error "  DECEPTICON_SKIP_VERIFY=1   to explicitly opt out (NOT recommended)."
        if skip_verify; then
            announce_skip
            return
        fi
        exit 1
    fi
    local actual
    actual=$(sha256_of "$file")
    if [[ "$actual" != "$expected" ]]; then
        error "Checksum mismatch for $label — possible tampering or partial download."
        error "  expected: $expected"
        error "  got:      $actual"
        exit 1
    fi
}

# ── Version resolution ───────────────────────────────────────────
# The reviewed decision is the only authority for stable, including a hold.
# A missing or malformed decision must never fall through to latest.
resolve_stable_version() {
    command -v python3 >/dev/null 2>&1 || {
        error "Python 3 is required to resolve the stable channel."
        return 1
    }
    local decision selection status version release
    decision=$(curl -fsSL "https://raw.githubusercontent.com/$REPO/main/.github/stable-approval.json") || return 1
    selection=$(python3 -c '
import json, re, sys
try:
    d = json.load(sys.stdin)
    version = d["version"]
    if d["status"] not in ("hold", "approved") or not isinstance(version, str):
        raise ValueError("invalid stable decision")
    if not re.fullmatch(r"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)", version):
        raise ValueError("invalid stable version")
    if d["status"] == "approved" and not re.fullmatch(
        r"https://github\.com/BitterSecurity/Decepticon/(pull|issues|actions/runs)/[1-9][0-9]*",
        d.get("evidence") or "",
    ):
        raise ValueError("invalid stable qualification evidence")
    print(d["status"], version)
except (ValueError, KeyError, TypeError) as exc:
    sys.exit("Invalid stable decision: " + str(exc))
' <<< "$decision") || return 1
    read -r status version <<< "$selection"
    release=$(curl -fsSL "https://api.github.com/repos/$REPO/releases/tags/v$version") || return 1
    python3 -c '
import datetime, json, sys
try:
    release = json.load(sys.stdin)
    status, version = sys.argv[1:]
    if release.get("tag_name") != "v" + version or release.get("draft") or release.get("prerelease"):
        raise ValueError("stable decision does not name a final release")
    if status == "approved":
        published = datetime.datetime.fromisoformat(release["published_at"].replace("Z", "+00:00"))
        if datetime.datetime.now(datetime.timezone.utc) - published < datetime.timedelta(days=7):
            raise ValueError("approved stable release has not completed the seven-day soak")
    print(version)
except (ValueError, KeyError, TypeError) as exc:
    sys.exit("Invalid stable release: " + str(exc))
' "$status" "$version" <<< "$release"
}

resolve_version() {
    if [[ -n "${VERSION:-}" ]]; then
        DECEPTICON_VERSION="${VERSION#v}"
        RAW_BASE="https://raw.githubusercontent.com/$REPO/v$DECEPTICON_VERSION"
        return
    fi

    local resolved=""
    if [[ "$CHANNEL" == "stable" ]]; then
        info "Fetching reviewed stable version..."
        resolved=$(resolve_stable_version) || return 1
    else
        info "Fetching latest version (newest final)..."
        resolved=$(curl -fsSL "https://api.github.com/repos/$REPO/releases/latest" \
            | sed -n 's/.*"tag_name": *"v\([^"]*\)".*/\1/p')
    fi

    if [[ -z "$resolved" ]]; then
        error "Could not resolve a release for $CHANNEL."
        return 1
    fi
    DECEPTICON_VERSION="$resolved"
    # Pin config downloads to the release tag (not the moving main branch)
    RAW_BASE="https://raw.githubusercontent.com/$REPO/v$DECEPTICON_VERSION"
}

# v3.0.0 has no qualified in-place migration from a v2 home. Check before
# writing configuration, the launcher or the version marker.
guard_existing_home() {
    local install_dir="$1" marker="$1/.version" existing=""
    version_at_least "$DECEPTICON_VERSION" "3.0.0" || return 0
    if [[ -f "$marker" ]]; then
        IFS= read -r existing < "$marker" || true
        if version_at_least "${existing#v}" "3.0.0"; then
            return 0
        fi
    elif [[ ! -e "$install_dir/.env" && ! -e "$install_dir/docker-compose.yml" ]]; then
        return 0
    fi
    error "v${DECEPTICON_VERSION} cannot be installed over an existing v2 or unknown Decepticon home."
    error "Keep $install_dir and its Compose volumes; choose a separate DECEPTICON_HOME and DECEPTICON_STACK_NAME."
    error "See https://github.com/$REPO/blob/v3.0.0/docs/migration/v2-to-v3.md"
    return 1
}

# ── Download files ────────────────────────────────────────────────
download_files() {
    local install_dir="$1"

    info "Downloading configuration files..."

    # docker-compose.yml (always overwrite — this is infrastructure, not user config)
    curl -fsSL "$RAW_BASE/docker-compose.yml" -o "$install_dir/docker-compose.yml"

    # .env.example — reference template only. Do NOT auto-create .env: the
    # onboard wizard checks for the file's presence to decide whether to run,
    # so a pre-seeded template would silently skip first-time configuration.
    curl -fsSL "$RAW_BASE/.env.example" -o "$install_dir/.env.example"

    # Existing .env (upgrade path) — preserve user's keys, just ensure
    # DECEPTICON_HOME points at the current install dir.
    if [[ -f "$install_dir/.env" ]]; then
        if ! grep -q "^DECEPTICON_HOME=" "$install_dir/.env" 2>/dev/null; then
            echo "DECEPTICON_HOME=$install_dir" >> "$install_dir/.env"
        fi
        # Record the update channel so future `decepticon update` runs and
        # the launch-time self-update track the same stream. An existing
        # value is preserved (the user's prior choice wins).
        if ! grep -q "^DECEPTICON_CHANNEL=" "$install_dir/.env" 2>/dev/null; then
            echo "DECEPTICON_CHANNEL=$CHANNEL" >> "$install_dir/.env"
        fi
        info ".env already exists, preserving your configuration."
    else
        info "No .env yet — run 'decepticon onboard' to create one."
    fi

    # LiteLLM config
    mkdir -p "$install_dir/config"
    curl -fsSL "$RAW_BASE/config/litellm.yaml" -o "$install_dir/config/litellm.yaml"

    # Workspace directory (bind-mounted into containers)
    mkdir -p "$install_dir/workspace"

    # Verify the three files we just wrote against the release-pinned
    # config-checksums.txt manifest before announcing success. raw.* is
    # served from GitHub's CDN; GitHub Releases assets carry the manifest
    # for the same tag. Cross-checking closes the "tampered raw download"
    # vector that previously let an attacker swap docker-compose.yml.
    verify_config_manifest "$install_dir"

}

# Keep the previous marker intact if staging or replacement fails. This is
# committed only after the launcher download and verification succeed.
write_version_marker() (
    local install_dir="$1"
    [[ ! -d "$install_dir/.version" ]] || exit 1
    # This function is a subshell. Keep stage in that subshell's global scope:
    # macOS Bash 3.2 runs EXIT after local variables have gone out of scope.
    stage=$(mktemp "$install_dir/.version.tmp.XXXXXX")
    trap 'rm -f "$stage"' EXIT
    printf '%s\n' "$DECEPTICON_VERSION" > "$stage" || exit 1
    chmod 644 "$stage" || exit 1
    mv -f "$stage" "$install_dir/.version" || exit 1
)

# Download config-checksums.txt for the resolved release tag, then verify
# every config file we wrote in download_files. The manifest is in
# sha256sum format ("<hex>  <relative-path>"), produced by the launcher
# release job (.github/workflows/release.yml).
verify_config_manifest() {
    local install_dir="$1"
    if [[ "$DECEPTICON_VERSION" == "latest" || "$DECEPTICON_VERSION" == "stable" ]]; then
        # resolve_version's fallback path. No release tag → no manifest.
        # We already abort the launcher download in that branch, so this
        # path is only hit when someone runs the installer with branch-
        # tracking on a fresh repo; verification stays opt-out.
        warn "No release tag resolved — skipping config manifest verification."
        return
    fi
    local manifest_url="$RELEASE_BASE/v${DECEPTICON_VERSION}/config-checksums.txt"
    local manifest="$install_dir/.config-checksums.txt"
    if ! curl -fsSL "$manifest_url" -o "$manifest" 2>/dev/null; then
        error "Failed to download config-checksums.txt from release v${DECEPTICON_VERSION}."
        error "  url: $manifest_url"
        error "Release predates checksum verification (<1.0.27) — refusing to install."
        error "Either install a newer release, or opt out with DECEPTICON_SKIP_VERIFY=1."
        if skip_verify; then
            announce_skip
        else
            exit 1
        fi
        return
    fi
    verify_asset_signature "config-checksums.txt" "$manifest"
    info "Verifying configuration files against release manifest..."
    while IFS=' ' read -r expected path; do
        [[ -z "$expected" || -z "$path" ]] && continue
        # path is whatever the release job recorded (e.g. "docker-compose.yml",
        # "config/litellm.yaml", ".env.example"). Resolve relative to install_dir.
        local target="$install_dir/$path"
        if [[ ! -f "$target" ]]; then
            # .env.example may be absent if download_files skipped it; for now
            # we always write it. Surface missing files as a hard error so a
            # silent skip doesn't mask a download failure.
            error "Manifest lists $path but the file is missing under $install_dir."
            exit 1
        fi
        assert_sha256 "$target" "$expected" "$path"
    done < "$manifest"
    rm -f "$manifest"
}

# ── Download launcher binary ─────────────────────────────────────
create_launcher() (
    local bin_dir="$1"

    mkdir -p "$bin_dir"

    # Detect OS and architecture
    local os arch
    os=$(uname -s | tr '[:upper:]' '[:lower:]')
    arch=$(uname -m)
    case "$arch" in
        x86_64)  arch="amd64" ;;
        aarch64) arch="arm64" ;;
        arm64)   arch="arm64" ;;
        *)
            error "Unsupported architecture: $arch"
            exit 1
            ;;
    esac

    local binary_name="decepticon-${os}-${arch}"

    if [[ "$DECEPTICON_VERSION" == "latest" || "$DECEPTICON_VERSION" == "stable" ]]; then
        error "Could not resolve a release version automatically."
        error "Set VERSION explicitly with a tag from:"
        error "  https://github.com/$REPO/releases"
        error "Example: curl -fsSL https://decepticon.red/install | VERSION=1.2.3 bash"
        exit 1
    fi

    local download_url="$RELEASE_BASE/v${DECEPTICON_VERSION}/${binary_name}"
    info "Downloading launcher binary ($binary_name)..."
    # Keep stage visible to the EXIT trap on macOS Bash 3.2. The surrounding
    # subshell prevents this variable from leaking into the installer.
    stage=$(mktemp "$bin_dir/.decepticon.download.XXXXXX")
    trap 'rm -f "$stage"' EXIT
    if ! curl -fsSL "$download_url" -o "$stage" 2>/dev/null; then
        error "No launcher binary for ${os}/${arch} in v${DECEPTICON_VERSION}."
        error "Supported targets: linux/amd64, linux/arm64, darwin/amd64, darwin/arm64."
        error "If you need another target, please open an issue."
        exit 1
    fi

    # Verify the downloaded binary against the GoReleaser checksums.txt
    # asset for the same tag. The OSS launcher executes as the user's
    # session entry point — pinning its integrity is the highest-value
    # check in the installer.
    verify_launcher_binary "$stage" "$binary_name" || exit 1

    chmod 755 "$stage" || exit 1
    mv -f "$stage" "$bin_dir/decepticon" || exit 1
)

install_launcher_and_marker() (
    local bin_dir="$1" install_dir="$2" backup_dir="" old_binary
    old_binary="$bin_dir/decepticon"
    if [[ -e "$old_binary" || -L "$old_binary" ]]; then
        backup_dir=$(mktemp -d "$bin_dir/.decepticon.rollback.XXXXXX")
        if ! cp -Pp "$old_binary" "$backup_dir/decepticon"; then
            rm -rf "$backup_dir"
            exit 1
        fi
    fi
    if ! create_launcher "$bin_dir"; then
        [[ -z "$backup_dir" ]] || rm -rf "$backup_dir"
        exit 1
    fi
    if ! write_version_marker "$install_dir"; then
        if [[ -n "$backup_dir" ]]; then
            mv -f "$backup_dir/decepticon" "$old_binary" || {
                error "Could not restore launcher; previous binary retained at $backup_dir/decepticon"
                exit 1
            }
        else
            rm -f "$old_binary"
        fi
        [[ -z "$backup_dir" ]] || rmdir "$backup_dir"
        exit 1
    fi
    [[ -z "$backup_dir" ]] || rm -rf "$backup_dir"
)

# Download the GoReleaser-produced checksums.txt, extract the line for
# our binary, and compare. Aborts on mismatch.
verify_launcher_binary() {
    local binary_path="$1" binary_name="$2"
    local checksums_url="$RELEASE_BASE/v${DECEPTICON_VERSION}/checksums.txt"
    local tmp
    tmp=$(mktemp)
    if ! curl -fsSL "$checksums_url" -o "$tmp" 2>/dev/null; then
        rm -f "$tmp"
        error "Failed to download checksums.txt from release v${DECEPTICON_VERSION}."
        error "Release predates checksum verification (<1.0.27) — refusing to install."
        error "Either install a newer release, or opt out with DECEPTICON_SKIP_VERIFY=1."
        if skip_verify; then
            announce_skip
            return
        fi
        exit 1
    fi
    verify_asset_signature "checksums.txt" "$tmp"
    local expected
    expected=$(awk -v name="$binary_name" '$2 == name {print $1; exit}' "$tmp")
    rm -f "$tmp"
    assert_sha256 "$binary_path" "$expected" "$binary_name"
}

# ── Detect stale `decepticon` in PATH ─────────────────────────────
# A previous install via `npm link`, manual symlink, or alternate package
# manager can leave a `decepticon` executable elsewhere on PATH. That stale
# entry will shadow our launcher and produce confusing errors (e.g. node
# MODULE_NOT_FOUND). Surface the conflict so the user can clean it up.
detect_stale_launcher() {
    local bin_dir="$1"
    local found=()
    local seen=":"
    local IFS=':'
    for d in $PATH; do
        [[ -z "$d" ]] && continue
        # Dedupe — PATH often lists the same dir twice (.bashrc + .profile etc.)
        case "$seen" in *":$d:"*) continue;; esac
        seen="$seen$d:"
        if [[ -e "$d/decepticon" && "$d" != "$bin_dir" ]]; then
            found+=("$d/decepticon")
        fi
    done

    if [[ ${#found[@]} -gt 0 ]]; then
        echo ""
        warn "Found other 'decepticon' executable(s) on PATH:"
        for f in "${found[@]}"; do
            echo "  $f"
        done
        warn "These may shadow the launcher just installed at $bin_dir/decepticon."
        echo -e "${DIM}Remove them, then run 'hash -r' or restart your shell.${NC}"
    fi
}

# ── PATH setup (bash/zsh/fish) ────────────────────────────────────
setup_path() {
    local bin_dir="$1"
    local path_export="export PATH=\"$bin_dir:\$PATH\""

    # Already in PATH?
    if echo "$PATH" | tr ':' '\n' | grep -qx "$bin_dir"; then
        info "PATH already includes $bin_dir"
        return
    fi

    # GitHub Actions
    if [[ -n "${GITHUB_PATH:-}" ]]; then
        echo "$bin_dir" >> "$GITHUB_PATH"
        return
    fi

    local current_shell
    current_shell=$(basename "${SHELL:-bash}")
    local XDG_CONFIG_HOME="${XDG_CONFIG_HOME:-$HOME/.config}"

    case "$current_shell" in
        fish)
            local fish_config="$XDG_CONFIG_HOME/fish/config.fish"
            if [[ -f "$fish_config" ]]; then
                if ! grep -q "$bin_dir" "$fish_config" 2>/dev/null; then
                    echo -e "\n# decepticon" >> "$fish_config"
                    echo "fish_add_path $bin_dir" >> "$fish_config"
                    info "Added to PATH in $fish_config"
                fi
            fi
            ;;
        zsh)
            local zshrc="${ZDOTDIR:-$HOME}/.zshrc"
            if [[ -f "$zshrc" ]] || [[ -w "$(dirname "$zshrc")" ]]; then
                if ! grep -q "$bin_dir" "$zshrc" 2>/dev/null; then
                    echo -e "\n# decepticon" >> "$zshrc"
                    echo "$path_export" >> "$zshrc"
                    info "Added to PATH in $zshrc"
                fi
            fi
            ;;
        *)
            # bash and others
            local bashrc="$HOME/.bashrc"
            local profile="$HOME/.profile"
            local target="$bashrc"
            [[ ! -f "$target" ]] && target="$profile"

            if [[ -f "$target" ]] || [[ -w "$(dirname "$target")" ]]; then
                if ! grep -q "$bin_dir" "$target" 2>/dev/null; then
                    echo -e "\n# decepticon" >> "$target"
                    echo "$path_export" >> "$target"
                    info "Added to PATH in $target"
                fi
            fi
            ;;
    esac
}

# ── Pull Docker images ────────────────────────────────────────────
pull_images() {
    local install_dir="$1"

    if [[ "${SKIP_PULL:-}" == "true" ]]; then
        info "Skipping Docker image pull (SKIP_PULL=true)."
        return
    fi

    echo ""
    info "Pulling Docker images (this may take a few minutes)..."
    # No --env-file: .env doesn't exist yet (onboard hasn't run). The
    # installation secrets are required ${VAR:?…} interpolations, so
    # supply render-only placeholders for this pull ONLY — they are
    # never persisted and never start a service; `decepticon onboard`
    # generates the real secrets before anything runs. We also inject
    # DECEPTICON_VERSION/HOME explicitly so the image tags resolve.
    (cd "$install_dir" && \
        DECEPTICON_VERSION="$DECEPTICON_VERSION" \
        DECEPTICON_HOME="$install_dir" \
        LITELLM_MASTER_KEY="decepticon-render-only-placeholder" \
        LITELLM_SALT_KEY="decepticon-render-only-placeholder" \
        POSTGRES_PASSWORD="decepticon-render-only-placeholder" \
        QUANTUM_ASSISTANT_JOURNAL_KEY_HEX="decepticon-render-only-placeholder" \
        QUANTUM_CRON_AUTH_KEY_HEX="decepticon-render-only-placeholder" \
        NEO4J_PASSWORD="decepticon-render-only-placeholder" \
        BHCE_POSTGRES_PASSWORD="decepticon-render-only-placeholder" \
        BHCE_NEO4J_PASSWORD="decepticon-render-only-placeholder" \
        BHCE_DEFAULT_ADMIN_PASSWORD="decepticon-render-only-placeholder" \
        BHCE_JWT_SIGNING_KEY="decepticon-render-only-placeholder" \
        docker compose --profile cli pull) || {
        error "Docker image pull failed; Decepticon installation is incomplete."
        error "Rerun the installer to fetch the missing versioned images."
        return 1
    }
}

# ── Main ──────────────────────────────────────────────────────────
main() {
    local install_dir="${DECEPTICON_HOME:-$HOME/.decepticon}"
    local bin_dir="$HOME/.local/bin"


    echo ""
    echo -e "${BOLD}Decepticon${NC} — Installer"
    echo ""

    # Pre-flight
    preflight

    # Version
    resolve_version
    guard_existing_home "$install_dir"

    mkdir -p "$install_dir"

    info "Installing Decepticon $DECEPTICON_VERSION"
    info "Directory: $install_dir"
    echo ""

    # Download
    download_files "$install_dir"
    success "Configuration files downloaded."

    # Launcher
    install_launcher_and_marker "$bin_dir" "$install_dir"
    success "Launcher installed to $bin_dir/decepticon"

    # PATH
    setup_path "$bin_dir"

    # Stale launcher detection (runs after PATH setup so $bin_dir is the
    # source of truth for "where the new launcher lives")
    detect_stale_launcher "$bin_dir"

    # Docker images
    pull_images "$install_dir"

    # Onboarding creates .env later. Keep the install-time channel until the
    # launcher can transfer it into that private file.
    if [[ ! -f "$install_dir/.env" ]]; then
        (umask 077; printf '%s\n' "$CHANNEL" > "$install_dir/.install-channel")
    else
        rm -f -- "$install_dir/.install-channel"
    fi

    # Done
    echo ""
    echo -e "${GREEN}────────────────────────────────────────────${NC}"
    echo -e "${GREEN}  Decepticon installed successfully!${NC}"
    echo -e "${GREEN}────────────────────────────────────────────${NC}"
    echo ""
    echo -e "  ${BOLD}1.${NC} Configure your API keys:"
    echo -e "     ${BOLD}decepticon onboard${NC}"
    echo ""
    echo -e "  ${BOLD}2.${NC} Start Decepticon:"
    echo -e "     ${BOLD}decepticon${NC}"
    echo ""

    # Reload-shell hint — always show it.
    # Two failure modes a user can hit on a fresh shell:
    #   (a) $bin_dir was just added to .bashrc/.zshrc/etc. but the current
    #       shell hasn't sourced it yet → `decepticon` not found.
    #   (b) The shell already has $bin_dir on PATH but a stale `decepticon`
    #       (e.g. removed npm shim) is cached in its hash table → the wrong
    #       binary is invoked or "No such file or directory" is reported.
    # Spelling both fixes out unconditionally is cheaper than diagnosing
    # either failure after the fact.
    echo -e "  ${DIM}Reload your shell to pick up the new launcher:${NC}"
    echo -e "     ${BOLD}exec \$SHELL${NC}     ${DIM}# or open a new terminal${NC}"
    echo -e "  ${DIM}If $bin_dir is already on PATH (e.g. you upgraded), refresh the cache:${NC}"
    echo -e "     ${BOLD}hash -r${NC}"
    echo ""
}

main "$@"
