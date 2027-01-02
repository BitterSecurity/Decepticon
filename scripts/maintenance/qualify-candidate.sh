#!/usr/bin/env bash
set -euo pipefail
: "${GITHUB_REF_NAME:?}" "${GITHUB_REPOSITORY:?}"
[[ $GITHUB_REF_NAME =~ ^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-rc\.[1-9][0-9]*)?$ ]] || exit 1
python3 scripts/maintenance/graph_pin_gate.py
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
mkdir -p "$work/config"
launcher=decepticon-linux-amd64
gh release download "$GITHUB_REF_NAME" --repo "$GITHUB_REPOSITORY" \
  --pattern config-checksums.txt --pattern release-candidate.txt --pattern "$launcher" --dir "$work"
if [[ -n ${CANDIDATE_SHA256:-} ]]; then
  printf '%s  %s\n' "$CANDIDATE_SHA256" "$work/release-candidate.txt" | sha256sum --check --status
fi
for asset in "$launcher" config-checksums.txt; do
  expected=$(jq -Rrse --arg asset "$asset" '
    [split("\n")[] | select(startswith("github ")) | .[7:] | fromjson
      | select(.[0] == $asset) | .[1]]
    | if length == 1 then .[0] | select(test("^sha256:[0-9a-f]{64}$"))
      else error("missing or duplicate candidate asset") end
  ' "$work/release-candidate.txt")
  printf '%s  %s\n' "${expected#sha256:}" "$work/$asset" | sha256sum --check
done
chmod 700 "$work/$launcher"
version_text=$(env -i PATH="$PATH" HOME="$work" "$work/$launcher" --version)
if [[ $version_text != "Decepticon ${GITHUB_REF_NAME#v}" && $version_text != "Decepticon $GITHUB_REF_NAME" ]]; then
  echo "Downloaded launcher does not report candidate version $GITHUB_REF_NAME" >&2
  exit 1
fi
for file in docker-compose.yml config/litellm.yaml .env.example; do
  curl --fail --silent --show-error --location --max-time 30 \
    "https://raw.githubusercontent.com/$GITHUB_REPOSITORY/$GITHUB_REF_NAME/$file" -o "$work/$file"
  cmp -s "$file" "$work/$file" || { echo "Candidate checkout differs from downloaded $file" >&2; exit 1; }
done
# Render with a clean environment and an empty onboarding file; never start services.
# Required installation secrets use the installers' render-only placeholders for
# this config command alone. Never persist them to .env or use them to start a stack.
touch "$work/.env"
env -i PATH="$PATH" HOME="$HOME" DECEPTICON_VERSION="${GITHUB_REF_NAME#v}" \
  LITELLM_MASTER_KEY=decepticon-render-only-placeholder \
  LITELLM_SALT_KEY=decepticon-render-only-placeholder \
  POSTGRES_PASSWORD=decepticon-render-only-placeholder \
  QUANTUM_ASSISTANT_JOURNAL_KEY_HEX=decepticon-render-only-placeholder \
  QUANTUM_CRON_AUTH_KEY_HEX=decepticon-render-only-placeholder \
  NEO4J_PASSWORD=decepticon-render-only-placeholder \
  BHCE_POSTGRES_PASSWORD=decepticon-render-only-placeholder \
  BHCE_NEO4J_PASSWORD=decepticon-render-only-placeholder \
  BHCE_DEFAULT_ADMIN_PASSWORD=decepticon-render-only-placeholder \
  BHCE_JWT_SIGNING_KEY=decepticon-render-only-placeholder \
  docker compose --project-directory "$work" -f "$work/docker-compose.yml" config --format json > "$work/rendered.json"
registry="ghcr.io/${GITHUB_REPOSITORY,,}"
registry=${registry%/*}
python3 scripts/maintenance/candidate_identity.py "$work" "$work/release-candidate.txt" "$work/rendered.json" "$GITHUB_REF_NAME" "$registry"
digest=$(awk '$1 == "image" && $3 == "decepticon-litellm" {print $2}' "$work/release-candidate.txt")
[[ $digest =~ ^sha256:[0-9a-f]{64}$ ]] || { echo 'Invalid LiteLLM candidate digest' >&2; exit 1; }
python3 scripts/maintenance/qualify_proxy.py "$registry/decepticon-litellm@$digest"
