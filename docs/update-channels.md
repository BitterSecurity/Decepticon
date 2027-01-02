# Update channels

Maintainer versioning, publication gates and incident handling are defined in
[RELEASE.md](../RELEASE.md). This page describes channel resolution behavior.

Decepticon publishes two update channels, modeled on
[Claude Code's release channels](https://code.claude.com/docs/en/setup#configure-release-channel).
**Both channels deliver only _final_ releases** (never pre-releases /
betas). The difference is a **bake/soak delay**, not pre-release inclusion.

| Channel | Tracks | GHCR tag | Default |
|---------|--------|----------|---------|
| **stable** | The newest **final** release that has baked for at least the soak window (default 7 days). | `:stable` | opt-in |
| **latest** | The newest **final** release, immediately. | `:latest` | ✅ default |

So `latest` gets every release the moment it ships, and `stable` adopts it
about a week later — long enough to surface regressions before
conservative users see it.

`latest` is **not** "the main branch." It only moves when a release is
cut — not on every commit. (To track a git branch's config instead of a
release, use the separate `DECEPTICON_BRANCH` override.)

## Selecting a channel

The channel lives in `DECEPTICON_CHANNEL` in `~/.decepticon/.env` (default
`latest`; unrecognized values resolve to `latest`):

```bash
# ~/.decepticon/.env
DECEPTICON_CHANNEL=stable
# optional — override the stable soak window (days):
DECEPTICON_STABLE_SOAK_DAYS=7
```

Three ways to set it:

- **At install** — `curl -fsSL https://decepticon.red/install | CHANNEL=stable bash`
  opts into the delayed channel; omit `CHANNEL` for the latest final release.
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
not yet be offered on `stable` because of its default seven-day soak window.
No choice is shown when the installed version is current or newer, for dev
builds, or when the release check fails. Non-interactive launches show only
a notice for newer releases and never install an update.

| `AUTO_UPDATE` | At startup |
|---------------|------------|
| unset, `prompt`, or legacy `true` / `1` / `yes` / `on` | Asks before installing |
| `auto` | Installs the update and restarts without asking |
| `false` / `0` / `no` / `off` | Does not check |

`--no-update` disables the check for one launch. Explicit `decepticon update`
remains available. `decepticon update --check` only reports what is available
and changes nothing; add `--json` for scripts.

- **Launcher self-update / `decepticon update`** (`internal/updater`):
  - `latest` → GitHub `…/releases/latest` (newest final; the endpoint
    already excludes pre-releases and drafts).
  - `stable` → lists `…/releases` and picks the newest **final** whose
    `published_at` is at least `DECEPTICON_STABLE_SOAK_DAYS` (default 7) in
    the past, by SemVer. If nothing has soaked yet, it falls back to the
    newest final so stable always resolves.
- **Install** (`scripts/install.sh`) resolves the same way (the stable
  date filter needs `python3`; without it, it falls back to the newest
  final).
- **Docker image tags**:
  - `:latest` is moved to a **final** release by `publish-release` after
    candidate verification and publication approval. Pushing a tag does
    not move channels.
  - `:stable` moves only if the newest soaked final has [explicit approval](../RELEASE.md#5-channels-and-upgrade-compatibility)
    on `main`. The daily promotion workflow leaves the tag unchanged on hold
    or version mismatch. This is a GHCR safeguard, not a block on GitHub
    release selection by existing launchers and installers.
  - Pre-releases move neither tag.
- **Compose fallback.** When `DECEPTICON_VERSION` is unset, the images in
  `docker-compose.yml` fall back to `:latest`.
  In normal operation the launcher pins `DECEPTICON_VERSION` to a concrete
  version, so the fallback is only a safety net for direct `docker compose`
  use.

### New major versions

Updates stay within the installed major version. When the channel moves to a new
major, the launcher announces it with a link to its release notes and keeps
offering patches for the installed major if any are published. It never installs
the new major over the existing installation, including with `AUTO_UPDATE=auto`
or `decepticon update`. Follow the release notes to move to it, for example
[v2.2.2 to v3.0.0](migration/v2-to-v3.md).

Launchers up to and including v3.0.0 do not have this protection. v2.2.2 offers
v3.0.0 as an ordinary update; choose Skip there.

### Failed updates

If a step fails, the launcher stays on the installed version and puts the
previous Compose and LiteLLM configuration files back. Docker images that were
already downloaded stay in the local cache.

## Notes

- Pre-releases (`vX.Y.Z-rc.N`) are never auto-selected by either channel.
  Install one explicitly with `VERSION=…` if needed.
- The channel is independent of `AUTO_UPDATE` (whether startup checks for
  updates) and `DECEPTICON_BRANCH` (track a git branch's config
  instead of a release tag).
- Switching from `latest` to `stable` will not downgrade an
  already-installed newer version (updates are forward-only); stable simply
  stops advancing until the soaked stable catches up.
- If a release installation loses its Compose or LiteLLM configuration, startup
  tries to restore only the missing files from the installed launcher's exact
  tag. It requires that release's configuration checksums and does not replace
  surviving files or pull configuration from the update channel. A development
  build still uses the configured source branch.
