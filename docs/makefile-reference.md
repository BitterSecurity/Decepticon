# Makefile Reference

The Makefile is for **local development and pre-release verification**. Build targets use your local checkout; operations/test targets can act on already-running services. End users install via `curl | bash` and run `decepticon` — they don't use `make`.

Run `make help` for a quick summary. Full reference below.

---

## Pre-release Verification

The primary purpose of this Makefile. Run these before tagging a release.

| Target | Description |
|--------|-------------|
| `make dogfood` | Full OSS UX on local code: builds the Go launcher + every service image (`:dev` tag), wires up an isolated `$DECEPTICON_HOME` under `.dogfood/`, then runs the launcher. The onboard wizard, engagement picker, `compose up`, health checks, and CLI all execute exactly as a `curl \| bash` install. |
| `make smoke` | Compose-only smoke (no launcher, no onboard wizard) — fastest possible release-shape check. Replicates only the launcher's `compose up` step: clean → build images locally → `up -d --no-build --wait` → health checks. Use when you only changed the compose stack. |
| `make launcher` | Build the Go launcher binary at `clients/launcher/bin/decepticon`. Embedded version is `dev`, which skips release update notices and versioned config sync inside the launcher. Invoked automatically by `make dogfood`. |

`make dogfood` runs against an isolated `.dogfood/` directory so the user's real `~/.decepticon` is never touched. That home links `docker-compose.yml`, `config/`, `containers/`, and `.env.example` from the checkout. It writes `docker-compose.override.yml` so later launcher rebuilds use the checkout as the Compose build context. `make clean` removes Compose volumes labeled for the installed and development projects, and deletes `.dogfood/`. Host files under `~/.decepticon` stay in place.

---

## Development

| Target | Description |
|--------|-------------|
| `make dev` | Build all Docker images and start with hot-reload (`docker compose watch`) — source changes sync into containers automatically |
| `make cli-dev` | Open the interactive terminal UI locally with hot-reload (Node) — backend stays in Docker |

Typical contributor workflow:

```bash
# Day-to-day iteration: hot-reload
make dev

# Before opening a PR
make quality

# Before tagging a release
make smoke      # fast check
make dogfood    # full OSS UX
```

---

## Quality Gates

| Target | Description |
|--------|-------------|
| `make quality` | Python lint/tests, CLI typecheck/build/tests, and telemetry checks/build |
| `make lint` | Python lint + type-check (`ruff check` + `ruff format --check` + `basedpyright`) |
| `make lint-fix` | Auto-fix Python lint and formatting |
| `make quality-cli` | CLI typecheck + build + test (`vitest`) |

---

## Testing

| Target | Description |
|--------|-------------|
| `make test [ARGS=...]` | Run Python tests (`pytest`) inside the Docker container |
| `make test-local [ARGS=...]` | Run Python tests locally (requires `uv sync --dev`) |

CLI tests are part of `make quality-cli`. To run them in isolation: `npm run test --workspace=@decepticon/tui`.

---

## Operations

| Target | Description |
|--------|-------------|
| `make status` | Show running service status (`docker compose ps`) |
| `make logs [SVC=service]` | Follow logs (default: `langgraph`). Override: `make logs SVC=litellm` |
| `make health` | Inspect the launcher Compose project (`-p decepticon --profile cli`) and run the Quantum `langgraph` healthcheck plus Neo4j. After `make dogfood`, set `DECEPTICON_HOME` to `.dogfood` if that isolated home holds the running stack. |
| `make clean` | Stop services, remove Compose volumes labeled for the installed and development projects, and delete `.dogfood/`. Host files under `~/.decepticon` stay. Use this when you want the next `make dogfood` to start from a fresh onboard wizard. |

---

## Benchmark

| Target | Description |
|--------|-------------|
| `make benchmark [ARGS="--level 1"]` | Run the benchmark suite locally |

---

## Versioning

There is no `make sync-version` target. Development version fields in Python,
TUI, Rust and Compose must agree with the current release base; see the
post-release source sync in [RELEASE.md](../RELEASE.md). The release workflow
stamps the tag into images at Docker build time via `--build-arg VERSION=<tag>`.
The Go launcher is stamped via GoReleaser ldflags.

Release channel policy (see [update-channels.md](./update-channels.md) for the user-facing view):

- `vX.Y.Z` Git tags are the source of truth for releases.
- GHCR version tags (`X.Y.Z`) are immutable release artifacts and should be used by installed deployments.
- Two moving channel tags (both **final-only**):
  - GHCR `latest` → moved to the newest **final** release **immediately**, by the `publish-release` job (after all version-tagged images exist and the GitHub release is undrafted).
  - GHCR `stable` → moved only to the exact final version named in the protected
    [stable decision](../.github/stable-approval.json), after review and a
    minimum seven-day soak. The scheduled and decision-change
    `promote-stable.yml` workflow leaves the tag unchanged while approval is on
    hold. Stable is opt-in; the `${DECEPTICON_VERSION:-latest}` Compose fallback
    uses the newest final release.
- Pre-releases use SemVer suffixes such as `v1.1.0-rc.1`, stay marked as GitHub pre-releases, and move **neither** channel tag (the channels never auto-select them).
- Bug fixes ship as new patch releases. Do not rebuild or rewrite an existing version tag.

To cut a release:

```bash
make quality && make smoke && make dogfood
git tag v1.0.16 && git push origin v1.0.16
```
