#!/usr/bin/env bash
# Runs only on a Docker host with access to GitHub and Sigstore TUF.
set -euo pipefail

repo_root="$(cd "$(dirname "$0")/.." && pwd)"
fixture="$(mktemp -d)"
trap 'rm -rf "$fixture"' EXIT
sed '$d' "$repo_root/scripts/install.sh" > "$fixture/functions.sh"
# shellcheck source=/dev/null
source "$fixture/functions.sh"

base='https://github.com/sigstore/cosign/releases/download/v3.1.7'
curl -fsSL --retry 3 "$base/cosign_checksums.txt" -o "$fixture/blob"
curl -fsSL --retry 3 "$base/cosign_checksums.txt.sigstore.json" -o "$fixture/bundle"
printf '%s\n' 'a993a0ba9c9b2a0dbf20eef97d5a1cd29b969e606c9ba6488ba568025b553a61  blob' '84315d6d9be1da6265460937f8c72dbc53f8dae18295859848015999bb3d0fd3  bundle' | (cd "$fixture" && sha256sum -c -)

verify_bundle_in_container \
    "$fixture/bundle" "$fixture/blob" \
    'keyless@projectsigstore.iam.gserviceaccount.com' \
    'https://accounts.google.com'
echo 'PASS: digest-pinned cosign container verified a signed public blob'
