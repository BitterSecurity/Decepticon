# OpenShell exposure and installation secrets, 2026-12-17

Task branch: `fix/openshell-exposure-current`. It was created from fetched
`origin/main` at `1de0738a` and rebased onto `d2fc4c70` after the
changelog formatter repair.
The existing PR #1350 supplied the initial change; this branch carries its
corrections. No release or deployment is implied.

## Boundaries checked

- Compose requires installation secrets. Pre-onboarding image pulls and the
  dogfood image build use process-scoped render placeholders. The Windows
  installer restores its original process environment after pull success or
  failure. Missing runtime secrets still fail Compose rendering.
- The gateway publishes its API on host loopback port 8080 and health on
  host loopback port 28081. BHCE keeps its default host port 8081. The
  gateway remains on the Compose bridge network for service-DNS access.
- BHCE's shared Postgres volume does not prove its admin account exists.
  Before `ad` activation, the launcher queries the `bloodhound` database's
  `public.installations` rows. A confirmed uninstalled database permits a
  newly generated admin secret; an existing installation or failed probe
  cannot activate with the published legacy admin secret. The Compose
  sidecar rejects that secret even when Compose is run directly.

## Local verification

- `go test ./...` in `clients/launcher`: exit 0 across all packages.
- `uv run --extra mcp pytest -q tests/test_compose_secrets_fail_closed.py`:
  8 passed after the host-port correction. The Compose test renders both
  profiles and checks their default published ports do not overlap.
- Ruff check and format for the affected Compose test: exit 0.
- Repository-wide Ruff check and format after the formatter repair: exit 0.
- Hosted Windows Launcher passed at the pre-rebase head `c8f6e4ca` after
  replacing the Unix-only fake Docker executable in the probe test.
- `powershell.exe -NoProfile -ExecutionPolicy Bypass -File
  tests/test_install_render_only.ps1`: pass for success and failure cleanup.
- `bash -n` on the BHCE sidecar guard and `git diff --check`: exit 0.
- Disposable Postgres 17 Alpine, already cached locally, ran with a tmpfs
  data directory and a unique Compose project. The real Go probe returned
  `false` with no `bloodhound` database, no `installations` table, and an
  empty table; it returned `true` after one installation row was inserted.
  The probe test passed in 1.61 s. The container, network, and temporary
  test files were removed after verification.

## Remaining gates

- A current-head gateway image build, live OpenShell gateway and sandbox
  admission, and simultaneous OpenShell plus BHCE startup have not run.
  The shared build slot refused the full Docker build with Windows C: below
  its 5 GiB floor (about 4.0 GiB free); WSL had ample headroom. Do not
  treat source or rendered Compose checks as a live runtime pass.
- An existing BHCE installation whose admin still uses the published
  legacy secret needs a measured one-time reset with a new secret. Setting
  `.env` alone does not rotate an existing account. The daemon currently
  starts profiles with `--no-recreate`, so a running BHCE container also
  retains its prior environment when the reset flag changes. A reviewed
  lifecycle that recreates only the `ad` services, followed by a live reset
  measurement, is required. Keep the replacement PR as draft until that
  recovery path and the live gates are verified.
