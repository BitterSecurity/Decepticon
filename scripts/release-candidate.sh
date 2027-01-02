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
images=(decepticon-litellm decepticon-quantum-agent decepticon-cli decepticon-skillogy
  decepticon-sandbox decepticon-c2-sliver decepticon-rea decepticon-openshell-gateway)
projects=(decepticon-core decepticon decepticon-sdk)
package_version=${version/-rc./rc}
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT

gh api --paginate "repos/$repo/releases?per_page=100" | jq -es '[.[][]]' > "$work/releases.json"
jq -e --arg tag "$tag" '
  [.[] | select(.tag_name == $tag)] | if length == 1 then .[0] else empty end
' "$work/releases.json" > "$work/draft.json" || fail "Expected exactly one release for $tag."
if [[ $operation != publish ]] && [[ $(jq -r .draft "$work/draft.json") != true ]]; then
  fail "Expected a draft release for $tag."
fi

require_current_final() {
  [[ $version != *-rc.* ]] || return 0
  local newest
  newest=$(jq -r --arg tag "$tag" '
    def rank: ltrimstr("v") | split(".") | map([length, .]);
    ($tag | rank) as $candidate
    | [.[] | select(.draft == false and .prerelease == false)
      | .tag_name | select(test("^v(0|[1-9][0-9]*)\\.(0|[1-9][0-9]*)\\.(0|[1-9][0-9]*)$"))
      | select(rank > $candidate)]
    | max_by(rank) // ""
  ' "$work/releases.json")
  [[ -z $newest ]] || fail "Refusing to publish $tag after newer final $newest."
}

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
    asset_digest "$name" >/dev/null
  done
  # Anchore joins owner and image with a dash and replaces the tag separator
  # and dots with underscores. A different version cannot cover a missing SBOM.
  for name in "${images[@]}"; do
    asset_digest "bittersecurity-${name}_${version//./_}.cyclonedx.json" >/dev/null
  done
  # The image manifest and candidate record are generated from this inventory.
  jq -er '
    [.assets[] | select(.name != "image-digests.txt" and .name != "release-candidate.txt")]
    | if all(.[]; .state == "uploaded" and (.digest // "" | test("^sha256:[0-9a-f]{64}$")))
      then sort_by(.name)[] | "github " + ([.name, .digest] | @json)
      else error("Draft contains an asset without a verified digest") end
  ' "$work/draft.json"
  : > "$work/image-digests.txt"
  for name in "${images[@]}"; do
    ref=$registry/$name:$version
    digest=$(docker buildx imagetools inspect "$ref" --format '{{json .Manifest}}' |
      jq -er '.digest | strings | select(test("^sha256:[0-9a-f]{64}$"))')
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
  local phase=$1 project status unapproved
  for project in "${projects[@]}"; do
    status=$(curl --silent --show-error --max-time 30 --output "$work/pypi.json" --write-out '%{http_code}' \
      "https://pypi.org/pypi/$project/$package_version/json")
    if [[ $phase == before-upload && $status == 404 ]]; then
      continue
    fi
    [[ $status == 200 ]] || fail "Cannot verify PyPI $project $package_version (HTTP $status)."
    jq -r --arg project "$project" '
      .urls | if type == "array" and all(.[]; .yanked == false and
        (.filename | test("^[A-Za-z0-9._-]+$")) and (.digests.sha256 | test("^[0-9a-f]{64}$")))
      then .[] | "pypi \(.digests.sha256) \($project) \(.filename)"
      else error("Invalid PyPI distribution inventory") end
    ' "$work/pypi.json" | LC_ALL=C sort > "$work/pypi-live.txt"
    awk -v project="$project" '$1 == "pypi" && $3 == project' "$work/release-candidate.txt" |
      LC_ALL=C sort > "$work/pypi-approved.txt"
    unapproved=$(LC_ALL=C comm -23 "$work/pypi-live.txt" "$work/pypi-approved.txt")
    [[ -z $unapproved ]] || fail "PyPI contains an unapproved distribution: $unapproved"
    if [[ $phase == after-upload ]]; then
      cmp -s "$work/pypi-live.txt" "$work/pypi-approved.txt" || fail "PyPI is missing an approved distribution for $project."
    fi
  done
}

if [[ $operation == verify || $operation == publish ]]; then
  require_current_final
fi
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
      verify_pypi before-upload
    fi
    ;;
  publish)
    verify_approval
    if ! grep -Fxq "tag $tag" "$work/release-candidate.txt" || ! grep -Fxq "commit $commit" "$work/release-candidate.txt"; then
      fail 'Approved candidate is for a different tag or commit.'
    fi
    grep -E '^(github|image) ' "$work/release-candidate.txt" | cmp -s - "$work/live.txt" ||
      fail 'Live assets or registry digests changed after approval.'
    verify_pypi after-upload
    prerelease=false
    if [[ $version == *-rc.* ]]; then
      prerelease=true
    fi
    # Publish the verified release before changing the moving image aliases.
    # If a later registry write fails, a rerun accepts this same published
    # release and repairs the remaining aliases from the approved digests.
    if [[ $(jq -r .draft "$work/draft.json") == true ]]; then
      gh release edit "$tag" --repo "$repo" --draft=false --prerelease="$prerelease"
    elif [[ $(jq -r .prerelease "$work/draft.json") != "$prerelease" ]]; then
      fail "Published release $tag has the wrong prerelease classification."
    fi
    if [[ $prerelease == false ]]; then
      while IFS=@ read -r ref digest; do
        image=${ref%:*}
        docker buildx imagetools create --prefer-index=false --tag "$image:latest" "$image@$digest"
      done < "$work/image-digests.txt"
    fi
    ;;
  *) fail "Unknown release operation: $operation" ;;
esac
