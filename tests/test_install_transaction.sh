#!/usr/bin/env bash
# Synthetic installer failures; no network or installed files are touched.
set -euo pipefail
trap 'printf "installer synthetic test failed at line %s\n" "$LINENO" >&2' ERR
installer="$(cd "$(dirname "$0")/.." && pwd)/scripts/install.sh"
fixture="$(mktemp -d)"
trap 'rm -rf -- "$fixture"' EXIT
functions_file="$fixture/install-functions.sh"
sed '$d' "$installer" > "$functions_file"
mkdir -p "$fixture/bin" "$fixture/home"
printf old-binary > "$fixture/bin/decepticon"
printf '2.2.2\n' > "$fixture/home/.version"

# A v3 install must reject a v2 home before any config, binary or marker write.
INSTALLER_FUNCTIONS="$functions_file" FIXTURE="$fixture" bash -c '
    source "$INSTALLER_FUNCTIONS"
    DECEPTICON_VERSION=3.0.0
    if guard_existing_home "$FIXTURE/home"; then exit 1; fi
    [[ "$(cat "$FIXTURE/home/.version")" == 2.2.2 ]]
    DECEPTICON_VERSION=2.2.3
    guard_existing_home "$FIXTURE/home"
' >/dev/null 2>&1

run_case() {
    local mode="$1"
    if INSTALLER_FUNCTIONS="$functions_file" FIXTURE="$fixture" MODE="$mode" bash -c '
        source "$INSTALLER_FUNCTIONS"
        DECEPTICON_VERSION="3.0.0-rc"
        RELEASE_BASE="https://invalid.example"
        curl() {
            local output
            for output; do :; done
            printf candidate-binary > "$output"
            [[ "$MODE" != download ]]
        }
        verify_launcher_binary() { [[ "$MODE" != checksum ]]; }
        if [[ "$MODE" == marker ]]; then
            mv() {
                local destination
                for destination; do :; done
                if [[ "$destination" == "$FIXTURE/home/.version" ]]; then return 1; fi
                command mv "$@"
            }
        fi
        install_launcher_and_marker "$FIXTURE/bin" "$FIXTURE/home"
    ' >"$fixture/$mode.out" 2>&1; then
        echo "expected $mode failure" >&2
        cat "$fixture/$mode.out" >&2
        exit 1
    fi
    if [[ "$(cat "$fixture/bin/decepticon")" != old-binary ]]; then
        echo "$mode changed the prior binary" >&2
        cat "$fixture/$mode.out" >&2
        return 1
    fi
    if [[ "$(cat "$fixture/home/.version")" != 2.2.2 ]]; then
        echo "$mode changed the prior version" >&2
        cat "$fixture/$mode.out" >&2
        return 1
    fi
    local leftovers
    leftovers="$(find "$fixture/bin" "$fixture/home" \( -name '*.download.*' -o -name '.version.tmp.*' -o -name '.decepticon.rollback.*' \))"
    if [[ -n "$leftovers" ]]; then
        echo "$mode left staged installer files: $leftovers" >&2
        cat "$fixture/$mode.out" >&2
        return 1
    fi
}
run_case download
run_case checksum
run_case marker
printf old-binary > "$fixture/linked-launcher"
ln -sf "$fixture/linked-launcher" "$fixture/bin/decepticon"
run_case marker
[[ -L "$fixture/bin/decepticon" ]]
[[ "$(cat "$fixture/linked-launcher")" == old-binary ]]
INSTALLER_FUNCTIONS="$functions_file" FIXTURE="$fixture" bash -c '
    source "$INSTALLER_FUNCTIONS"
    DECEPTICON_VERSION="3.0.0-rc"
    RELEASE_BASE="https://invalid.example"
    curl() {
        local output
        for output; do :; done
        printf candidate-binary > "$output"
    }
    verify_launcher_binary() { return 0; }
    install_launcher_and_marker "$FIXTURE/bin" "$FIXTURE/home"
' >/dev/null
[[ "$(cat "$fixture/bin/decepticon")" == candidate-binary ]]
[[ "$(cat "$fixture/home/.version")" == 3.0.0-rc ]]

if INSTALLER_FUNCTIONS="$functions_file" FIXTURE="$fixture" bash -c '
    source "$INSTALLER_FUNCTIONS"
    DECEPTICON_VERSION="3.0.0-rc"
    SKIP_PULL=false
    docker() { return 17; }
    pull_images "$FIXTURE/home"
' >"$fixture/pull.out" 2>&1; then
    echo 'expected image pull failure' >&2
    exit 1
fi
grep -q 'installation is incomplete' "$fixture/pull.out"

if INSTALLER_FUNCTIONS="$functions_file" FIXTURE="$fixture" bash -c '
    source "$INSTALLER_FUNCTIONS"
    HOME="$FIXTURE"
    DECEPTICON_HOME="$FIXTURE/home"
    DECEPTICON_VERSION="3.0.0-rc"
    SKIP_PULL=false
    preflight() { :; }
    resolve_version() { :; }
    download_files() { :; }
    install_launcher_and_marker() { :; }
    setup_path() { :; }
    detect_stale_launcher() { :; }
    docker() { return 17; }
    main
' >"$fixture/main-pull.out" 2>&1; then
    echo 'expected installer failure after image pull failure' >&2
    exit 1
fi
! grep -q 'Decepticon installed successfully' "$fixture/main-pull.out"

INSTALLER_FUNCTIONS="$functions_file" FIXTURE="$fixture" bash -c '
    source "$INSTALLER_FUNCTIONS"
    SKIP_PULL=true
    docker() { return 17; }
    pull_images "$FIXTURE/home"
' >"$fixture/skip.out" 2>&1
grep -q 'SKIP_PULL=true' "$fixture/skip.out"

for version in 3.0.0-rc.1 3.0.0; do
    INSTALLER_FUNCTIONS="$functions_file" VERSION_UNDER_TEST="$version" bash -c '
        source "$INSTALLER_FUNCTIONS"
        DECEPTICON_VERSION="$VERSION_UNDER_TEST"
        RELEASE_BASE="https://invalid.example"
        curl() {
            local output
            for output; do :; done
            printf bundle > "$output"
        }
        cosign() {
            [[ "$1" == verify-blob ]]
            local expected="https://github.com/BitterSecurity/Decepticon/.github/workflows/release.yml@refs/tags/v${DECEPTICON_VERSION}"
            local identity=""
            while (($#)); do
                if [[ "$1" == --certificate-identity ]]; then
                    identity="$2"
                    break
                fi
                shift
            done
            [[ "$identity" == "$expected" ]]
        }
        verify_asset_signature checksums.txt /dev/null
    ' >"$fixture/signature-$version.out" 2>&1 || {
        cat "$fixture/signature-$version.out" >&2
        exit 1
    }
done
printf blob > "$fixture/blob"
INSTALLER_FUNCTIONS="$functions_file" FIXTURE="$fixture" bash -c '
    source "$INSTALLER_FUNCTIONS"
    DECEPTICON_VERSION="3.0.0-rc.1"
    RELEASE_BASE="https://invalid.example"
    command() {
        if [[ "$1" == -v && "$2" == cosign ]]; then return 1; fi
        builtin command "$@"
    }
    curl() {
        local output
        for output; do :; done
        printf bundle > "$output"
    }
    docker() {
        [[ "$1" == run ]]
        local arg mount="" identity="" image=""
        for arg in "$@"; do
            [[ "$arg" != type=bind,source=* ]] || mount="$arg"
            [[ "$arg" != ghcr.io/sigstore/cosign/cosign@sha256:* ]] || image="$arg"
        done
        [[ "$image" == "$COSIGN_IMAGE" ]]
        [[ " $* " == *" --read-only "* ]]
        [[ " $* " != *docker.sock* ]]
        local stage="${mount#*source=}"
        stage="${stage%%,target=*}"
        [[ "$(cat "$stage/bundle")" == bundle ]]
        [[ "$(cat "$stage/blob")" == blob ]]
        printf "%s\n" "$stage" > "$FIXTURE/verifier-stage"
        while (($#)); do
            if [[ "$1" == --certificate-identity ]]; then identity="$2"; break; fi
            shift
        done
        [[ "$identity" == "https://github.com/BitterSecurity/Decepticon/.github/workflows/release.yml@refs/tags/v3.0.0-rc.1" ]]
    }
    verify_asset_signature checksums.txt "$FIXTURE/blob"
' >"$fixture/container-verifier.out" 2>&1 || {
    cat "$fixture/container-verifier.out" >&2
    exit 1
}
[[ ! -e "$(cat "$fixture/verifier-stage")" ]]
echo 'PASS: shell installer stages binary and marker and reports image pull failures'
