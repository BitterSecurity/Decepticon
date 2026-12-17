#!/usr/bin/env bash
set -euo pipefail

fail() {
  printf '%s\n' "$*" >&2
  exit 1
}

tag=${GITHUB_REF_NAME:?}
version=${tag#v}
[[ ${GITHUB_REF_TYPE:?} == tag && $tag =~ ^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-rc\.[1-9][0-9]*)?$ ]] ||
  fail 'Select an OSS release tag (vMAJOR.MINOR.PATCH or vMAJOR.MINOR.PATCH-rc.N).'
repo=${GITHUB_REPOSITORY:?}
commit=${GITHUB_SHA:?}
registry=ghcr.io/${repo,,}
registry=${registry%/*}
run=${CANDIDATE_RUN:-}
approved=${CANDIDATE_SHA256:-}
operation=${1:?}

if [[ $operation == verify-run ]]; then
  [[ $run =~ ^[1-9][0-9]*$ && $approved =~ ^[0-9a-f]{64}$ ]] || fail 'Invalid candidate run ID or SHA-256.'
  gh api "repos/$repo/actions/runs/$run" | jq -e --arg tag "$tag" --arg sha "$commit" '
    .event == "push" and .path == ".github/workflows/release.yml" and
    .head_branch == $tag and .head_sha == $sha and .conclusion == "success"
  ' >/dev/null || fail 'Candidate must be a successful release build of this exact tag and commit.'
  exit 0
fi

assets=(checksums.txt config-checksums.txt agent-skill-checksums.txt
  decepticon-darwin-amd64 decepticon-darwin-arm64 decepticon-linux-amd64 decepticon-linux-arm64
  decepticon-windows-amd64.exe decepticon-windows-arm64.exe)
images=(decepticon-litellm decepticon-langgraph decepticon-cli decepticon-skillogy
  decepticon-sandbox decepticon-c2-sliver decepticon-rea)
projects=(decepticon-core decepticon decepticon-sdk)
package_version=${version/-rc./rc}
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT

gh api --paginate "repos/$repo/releases?per_page=100" | jq -es --arg tag "$tag" '
  [.[][] | select(.tag_name == $tag and .draft == true)] | if length == 1 then .[0] else empty end
' > "$work/draft.json" || fail "Expected exactly one draft release for $tag."

asset_digest() {
  jq -er --arg name "$1" '
    [.assets[] | select(.name == $name and .state == "uploaded") | .digest]
    | if length == 1 then .[0] | strings | select(test("^sha256:[0-9a-f]{64}$")) else empty end
  ' "$work/draft.json" || fail "Missing verified GitHub asset: $1"
}

sha() {
  sha256sum -- "$1" | cut -d ' ' -f 1
}

package_names() {
  local project=$1 stem=${1//-/_}
  printf '%s %s\n' "$project" "$stem-$package_version-py3-none-any.whl" "$project" "$stem-$package_version.tar.gz"
}

record_live_assets() {
  local name digest ref
  for name in "${assets[@]}"; do
    digest=$(asset_digest "$name")
    printf 'github %s %s\n' "$digest" "$name"
  done
  : > "$work/image-digests.txt"
  for name in "${images[@]}"; do
    ref=$registry/$name:$version
    digest=$(docker buildx imagetools inspect "$ref" --format '{{.Manifest.Digest}}')
    [[ $digest =~ ^sha256:[0-9a-f]{64}$ ]] || fail "Missing registry digest: $ref"
    printf '%s@%s\n' "$ref" "$digest" >> "$work/image-digests.txt"
    printf 'image %s %s\n' "$digest" "$name"
  done
}

record_packages() {
  local project file digest
  shopt -s nullglob dotglob
  local files=(dist/*)
  [[ ${#files[@]} == 6 ]] || fail 'Expected exactly three wheels and three sdists.'
  for project in "${projects[@]}"; do
    while read -r _ file; do
      digest=$(sha "dist/$file")
      printf 'pypi %s %s %s\n' "$digest" "$project" "$file"
    done < <(package_names "$project")
  done
}

verify_approval() {
  local recorded downloaded published_images live_images
  recorded=$(asset_digest release-candidate.txt)
  [[ $approved =~ ^[0-9a-f]{64}$ && $recorded == "sha256:$approved" ]] ||
    fail 'The draft candidate does not match the approved SHA-256.'
  gh release download "$tag" --repo "$repo" --pattern release-candidate.txt --dir "$work"
  downloaded=$(sha "$work/release-candidate.txt")
  [[ $downloaded == "$approved" ]] || fail 'Downloaded candidate record does not match approval.'
  published_images=$(asset_digest image-digests.txt)
  live_images=$(sha "$work/image-digests.txt")
  [[ $published_images == "sha256:$live_images" ]] ||
    fail 'The attached image digest manifest does not match the registry.'
}

verify_pypi() {
  local project file digest
  for project in "${projects[@]}"; do
    curl --fail --silent --show-error --max-time 30 "https://pypi.org/pypi/$project/$package_version/json" > "$work/pypi.json"
    while read -r _ file; do
      digest=$(jq -er --arg file "$file" '
        [.urls[] | select(.filename == $file and .yanked == false) | .digests.sha256]
        | if length == 1 then .[0] | strings | select(test("^[0-9a-f]{64}$")) else empty end
      ' "$work/pypi.json") || fail "Missing published PyPI distribution: $file"
      grep -Fxq "pypi $digest $project $file" "$work/release-candidate.txt" ||
        fail "Published distribution does not match the candidate: $file"
    done < <(package_names "$project")
  done
}

record_live_assets > "$work/live.txt"
case $operation in
  stage|verify)
    [[ $run =~ ^[1-9][0-9]*$ ]] || fail 'Invalid candidate run ID.'
    {
      printf 'tag %s\ncommit %s\nrun %s\n' "$tag" "$commit" "$run"
      cat "$work/live.txt"
      record_packages
    } > "$work/current.txt"
    if [[ $operation == stage ]]; then
      mv -- "$work/current.txt" "$work/release-candidate.txt"
      gh release upload "$tag" "$work/image-digests.txt" "$work/release-candidate.txt" --repo "$repo" --clobber
      sha256sum -- "$work/release-candidate.txt"
    else
      verify_approval
      cmp -s "$work/current.txt" "$work/release-candidate.txt" || fail 'Live artifacts differ from the approved candidate.'
    fi
    ;;
  publish)
    verify_approval
    if ! grep -Fxq "tag $tag" "$work/release-candidate.txt" || ! grep -Fxq "commit $commit" "$work/release-candidate.txt"; then
      fail 'Approved candidate is for a different tag or commit.'
    fi
    grep -E '^(github|image) ' "$work/release-candidate.txt" | cmp -s - "$work/live.txt" ||
      fail 'Live assets or registry digests changed after approval.'
    verify_pypi
    prerelease=false
    if [[ $version == *-rc.* ]]; then
      prerelease=true
    else
      while IFS=@ read -r ref digest; do
        image=${ref%:*}
        docker buildx imagetools create --prefer-index=false --tag "$image:latest" "$image@$digest"
      done < "$work/image-digests.txt"
    fi
    gh release edit "$tag" --repo "$repo" --draft=false --prerelease="$prerelease"
    ;;
  *) fail "Unknown release operation: $operation" ;;
esac
