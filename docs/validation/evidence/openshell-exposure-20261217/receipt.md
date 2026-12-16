# OpenShell exposure and installation secrets, 2026-12-17

Task branch: `fix/openshell-exposure-current`. It was created from fetched
`origin/main` at `1de0738a` and rebased onto `d2fc4c70` after the
changelog formatter repair, then onto `a02736e1` for Podman runtime support.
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
- Existing BHCE admin proof now reads the pinned v9.2.2 `users` and
  `auth_secrets` digest for the configured principal and checks the configured
  secret with bounded Argon2id parameters. An absent, mismatched, malformed,
  or unaffordable digest blocks activation. A partial user row also blocks
  fresh-secret generation. This follows the pinned BloodHound
  `bootstrap/server.go` `CreateDefaultAdmin` and `model/auth.go` data shape;
  `.env` alone is not proof of rotation. A user-rotated password requires
  explicit `.env` reconciliation before this path can restart.
- The selected container runtime now runs the BHCE DB probe. The Compose
  one-time recreate setting is removed. Before `ad` startup, the selected
  runtime inspects any retained BHCE container for a recreate flag regardless
  of case and rejects it. Environment values stay in process memory and are
  never logged. Linux Argon2 verification uses the smaller of host available
  memory and the process's cgroup v1/v2 remaining memory, including ancestor
  limits. Unreadable or inconsistent controller state blocks activation.

## Local verification

- Dependency review on `638561fc` rejected newly added
  `golang.org/x/crypto v0.46.0` under GHSA-89gr-r52h-f8rx and related
  advisories. The minimum patched `v0.52.0` requires Go 1.25.0 and updates
  `x/sys` to `v0.45.0` and `x/term` to `v0.43.0`; this host runs Go 1.25.8.
  `go mod verify`, focused tests, and `go test ./... -count=1` passed after
  the update. Windows amd64 `go test -c` cross-compilation passed for
  `./internal/infracontrol` and `./cmd`; the binaries were not run.
- A 2026-12-17 OSV version query for `golang.org/x/crypto v0.52.0` returned
  GO-2026-5932 (`openpgp`) and GO-2026-6303, GO-2026-6354, GO-2026-6355
  (`ssh`). `go list -deps ./...` includes only `x/crypto/argon2` and
  `x/crypto/blake2b`, so those reported package paths are not in the launcher
  build. The first stable version that clears that OSV module query is
  v0.59.0, which requires Go 1.26; v0.52.0 is the smallest Go 1.25-compatible
  fix for the Dependency review findings. This import check does not prove
  all future use of the module safe. `go mod tidy -diff` and `go vet ./...`
  passed on the updated launcher.
- Hosted Ubuntu Launcher at `638561fc` failed the matching admin test with
  `cannot measure cgroup memory ... incomplete cgroup memory data`. The
  process cgroup path was being appended to the mount point without accounting
  for the cgroup mount root. A failing fixture was committed first. The fix
  maps the process path through `/proc/self/mountinfo`, then checks the visible
  process node and ancestors. A namespace membership `/` with a non-root
  mount root is ambiguous and fails closed. Focused tests, full
  `go test ./... -count=1`,
  Windows amd64 `go test -c` for `internal/infracontrol`, and diff check passed
  locally. The Windows test binary was removed without execution. A mount or
  membership that cannot be mapped still fails closed. Hosted rerun is pending.
- At `336957c0`, hosted Dependency review and Semgrep passed. Hosted Ubuntu
  Launcher still failed the matching-admin test with `incomplete cgroup memory
  data`; hosted Windows Launcher failed the POSIX cgroup fixture because
  `filepath.Clean` treated virtual `/` paths as Windows paths. The new fixture
  first reproduced an ancestor with both memory files absent and a bounded
  child. The fix skips only an ancestor missing both files, requires at least
  one valid file pair, and rejects a single missing file. Cgroup membership
  and mount-root paths now use POSIX `path` operations; local disk paths still
  use `filepath`. Focused and full Go tests passed locally. Windows amd64
  affected test-package cross-compilation passed; its binary was removed
  without execution.
- Hosted source head `18a70042` passed Dependency review, Semgrep, Compose YAML,
  and Launcher tests on Ubuntu, macOS, and Windows. The prior Ubuntu and
  Windows cgroup failures did not recur. The Rust Quantum and other completed
  image jobs also passed. Docker sandbox was still running when this receipt
  was written. Hosted checks do not exercise the pinned BHCE account recovery
  or live OpenShell sandbox admission.
- `go test ./...` in `clients/launcher`: exit 0 across all packages.
- Current-head focused `go test ./internal/infracontrol -count=1`: pass.
  Failing regression commit `83d97f23` measured `probed=false error=<nil>`
  for nonlegacy `.env` over an installed DB; the fixed path probes persisted
  admin data and rejects a mismatched secret. Full launcher suite passed after
  the partial-user probe adjustment.
- A cached disposable Postgres 17 Alpine instance validated the pinned
  `users`/`auth_secrets` join and `psql` principal binding: configured admin
  returned one digest row; an injection-like principal returned zero rows.
  The container was removed. This checks SQL syntax, not the BHCE image.
- Cgroup fixture tests cover a nested 512 MiB remainder under an unlimited
  root, v1 limits and traversal rejection. On this host, `/proc/self/cgroup`
  points to a nested user scope limited to 8 GiB while the cgroup root reports
  `max`; reading only the root would have missed that bound. The focused and
  full launcher Go suites passed after the nested-path correction.
- Current-head Compose static/render tests: 9 passed, including absence of a
  persistent admin recreation flag. `uv` reported an existing project settings
  warning but test execution completed successfully.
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
