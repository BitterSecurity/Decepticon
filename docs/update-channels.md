# Update channels

Maintainer versioning, publication gates and incident handling are defined in
[RELEASE.md](../RELEASE.md). This page describes channel resolution behavior.

Decepticon publishes two update channels, modeled on
[Claude Code's release channels](https://code.claude.com/docs/en/setup#configure-release-channel).
**Both channels deliver only _final_ releases** (never pre-releases /
betas). Stable follows an explicitly reviewed version after its soak window.

| Channel | Tracks | GHCR tag | Default |
|---------|--------|----------|---------|
| **stable** | The exact **final** release selected in the protected [stable decision](../.github/stable-approval.json). | `:stable` | opt-in |
| **latest** | The newest **final** release, immediately. | `:latest` | ✅ default |

`latest` gets every release when it ships. Stable remains on its reviewed
version until maintainers review qualification and the minimum seven-day soak.

`latest` is **not** "the main branch." It only moves when a release is
cut — not on every commit. (To track a git branch's config instead of a
release, use the separate `DECEPTICON_BRANCH` override.)

## Selecting a channel

The channel lives in `DECEPTICON_CHANNEL` in `~/.decepticon/.env` (default
`latest`; unrecognized values resolve to `latest`):

```bash
# ~/.decepticon/.env
DECEPTICON_CHANNEL=stable
```

Three ways to set it:

- **At install** — `curl -fsSL https://decepticon.red/install | CHANNEL=stable bash`
  opts into the reviewed channel; omit `CHANNEL` for the latest final release.
  On Windows set `$env:CHANNEL = 'stable'` before running `install.ps1`.
  The installer records this choice until onboarding writes `.env`.
- **In `.env`** — `DECEPTICON_CHANNEL=stable|latest`. The launch-time
  self-update and `decepticon update` both honor it.
- **Per command** — `decepticon update --channel latest` (one run only).

Pinning an exact version still wins over the channel: `curl -fsSL
https://decepticon.red/install | VERSION=1.2.0 bash` (install) or
`DECEPTICON_VERSION=1.2.0` (compose).

## How it works

On `decepticon` or `decepticon start`, a strictly newer release on the selected
channel offers **1. Update now** and **2. Skip**. **Skip is selected by default**;
press Enter to continue with the installed version. Skipping does not apply
update changes to the launcher, configuration, or Docker images. Update now
uses the verified update flow and restarts the launcher.

The notice includes the selected channel. A release visible on `latest` may
remain unavailable on `stable` after seven days if qualification is on hold.
No choice is shown when the installed version is current or newer, for dev
builds, or when the release check fails. Non-interactive launches show only
a notice for newer releases and never install an update.

Unset `AUTO_UPDATE`, `prompt`, and legacy `true` / `1` / `yes` / `on` values all
require this choice. `AUTO_UPDATE=false` (also `0` / `no` / `off`) disables
the check; `--no-update` disables it for one launch. Explicit
`decepticon update` remains available.

- **Launcher self-update / `decepticon update`** (`internal/updater`):
  - `latest` → GitHub `…/releases/latest` (newest final; the endpoint
    already excludes pre-releases and drafts).
  - `stable` → reads the protected stable decision and fetches that exact
    final GitHub release. A hold keeps the previous reviewed version. An
    unavailable or malformed decision fails closed; it never selects latest.
- **Install** (`scripts/install.sh` and `scripts/install.ps1`) uses the same
  stable decision. The Unix stable path requires Python 3 to parse it.
- **Docker image tags**:
  - `:latest` is moved to a **final** release by `publish-release` after
    candidate verification and publication approval. Pushing a tag does
    not move channels.
  - `:stable` mirrors the exact approved version only after the minimum
    seven-day soak. The daily and approval-change promotion workflow leaves
    tags unchanged on hold or before the soak completes. Launcher and installer
    releases pin that same version, independent of the moving registry alias.
  - Pre-releases move neither tag.
- **Compose fallback.** When `DECEPTICON_VERSION` is unset, the images in
  `docker-compose.yml` fall back to `:latest`.
  In normal operation the launcher pins `DECEPTICON_VERSION` to a concrete
  version, so the fallback is only a safety net for direct `docker compose`
  use.

## Notes

- Pre-releases (`vX.Y.Z-rc.N`) are never auto-selected by either channel.
  Install one explicitly with `VERSION=…` if needed.
- The channel is independent of `AUTO_UPDATE` (whether startup checks for
  updates) and `DECEPTICON_BRANCH` (track a git branch's config
  instead of a release tag).
- Switching from `latest` to `stable` will not downgrade an
  already-installed newer version (updates are forward-only); stable simply
  stops advancing until its reviewed version catches up.
- If a release installation loses its Compose or LiteLLM configuration, startup
  tries to restore only the missing files from the installed launcher's exact
  tag. It requires that release's configuration checksums and does not replace
  surviving files or pull configuration from the update channel. A development
  build still uses the configured source branch.
