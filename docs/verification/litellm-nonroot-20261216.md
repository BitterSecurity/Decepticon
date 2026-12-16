# LiteLLM non-root verification, 2026-12-16

Status: proposed source in the #1390 task worktree. No PR merge, image
publication, or OSS release is claimed.

## Red reproduction

- The pre-change image reported `image runs as root: root` in
  `tests/ci/verify_litellm_nonroot_image.py`.
- The first non-root candidate moved the Prisma CLI but retained generated
  Python client paths into `/root/.cache`. With disposable PostgreSQL, all 123
  migrations and post-migration sanity checks passed, then API startup exited
  3 with `prisma.engine.errors.NotConnectedError` before readiness.
- Inspecting the generated client's `BINARY_PATHS` showed the inaccessible
  `/root/.cache/prisma-python/.../node_modules` prefix. In a disposable
  container, rewriting that prefix to `/opt/decepticon-prisma/node_modules`
  and setting the matching query engine path let a non-root Prisma client run
  `SELECT 1`, returning `[{'ok': 1}]`.

## Verified replacement

- `bash /home/catow/.local/bin/with-build-slot docker build --platform
  linux/amd64 -f containers/litellm.Dockerfile -t
  decepticon-litellm:1390-amd64-candidate2 .` succeeded. Image ID
  `sha256:28ed204295d76cc0991799522869633c26dbe2ec961219133813ba7e816eb43e`;
  default `USER 10001:10001`.
- `python3 tests/ci/verify_litellm_nonroot_image.py
  decepticon-litellm:1390-amd64-candidate2` passed. It executed the Prisma
  CLI, matching schema engine, and query engine as non-root; read fake
  `0600` Claude and Codex credentials at the mapped host UID; rejected the Codex file under a
  mismatched UID; wrote generated config as `0600` in a private directory;
  accepted `/dev/null` as an absent optional credential; and found the image
  healthcheck.
- A fresh disposable PostgreSQL 17 Alpine database and candidate2 LiteLLM
  container reached `running healthy` after all 123 migrations. The actual
  LiteLLM process had UID 1000 under the Compose override, and an in-container
  `GET /health/readiness` returned HTTP 200. No query-engine connection error
  appeared. The disposable containers and network were removed after the run.
- `docker compose config --no-env-resolution --format json` with
  `DECEPTICON_LITELLM_USER=1000:1000` rendered that user, individual read-only
  Claude/Codex mounts, their explicit paths, and the readiness healthcheck.
- `go test ./cmd ./internal/infracontrol ./internal/compose -count=1` passed
  after the shared UID resolution change. Ruff check/format and
  `git diff --check` passed on affected files.
- The `linux/arm64` image build passed through the shared slot. In-build
  checks executed the arm64 Prisma CLI, matching schema engine, and query
  engine; manifest ID
  `sha256:13c4041e5b1ef940530edca660842ffaa3641e0bc6b20b0de1b2d9318a87bda9`.
- `python3 tests/ci/verify_litellm_nonroot_image.py
  decepticon-litellm:1390-arm64-candidate2` passed under QEMU, including
  credential UID and dynamic config checks.
- A second fresh disposable PostgreSQL 17 Alpine database and arm64 LiteLLM
  container reached `running healthy` under QEMU. All 123 migrations and the
  post-migration diff/database execution sanity check succeeded. The actual
  process had UID 1000 and the image healthcheck logged repeated
  `GET /health/readiness` HTTP 200 responses. QEMU took about six minutes to
  pass Python startup imports before migration began; this is an emulated
  startup measurement, not a native arm64 latency claim. The disposable
  containers and network were removed after the run.

The first retry through the shared build slot returned 75 with Windows C:
4.7 GiB free (5 GiB required) and WSL 753.4 GiB free (20 GiB required).
After measured host recovery, the candidate2 build acquired the slot and
completed. The superseded candidate1 tag was removed.

After these image measurements, the task branch merged origin/main
`2436796b` (Rust Quantum workspace isolation). The merge did not change
`containers/`, `config/`, `docker-compose.yml`, or launcher files. On the
merged head, the same three-package Go test command passed again, and a
rendered Compose config retained UID `1000:1000`, the readiness check, and
two individual credential mounts. The arm64 disposable stack was removed;
the candidate2 images remain as the latest verified local artifacts.

The exact merged-head image verifier was rerun on the amd64 candidate after
adding both credential mounts to its selected-user check. It passed, as did
Ruff check/format and `git diff --check`. The earlier arm64 verifier and
database readiness results used the same image bytes; its verifier did not
mount a second Claude fixture.

### Cross-platform launcher regression

The first PR head `aaf82e7f` failed Launcher tests on Ubuntu, macOS and
Windows runners with `load LiteLLM runtime user: open env file: ... .env: no
such file or directory` (Windows reported a missing path). The shared Compose
environment loader used `os.IsNotExist` on an error wrapped by `config.LoadEnv`;
that helper did not recognize the wrapped missing-file error. The loader now
uses `errors.Is(..., os.ErrNotExist)`, treating an absent `.env` as first-run
state while still rejecting other read errors and invalid UID:GID values. A
test runs the loader with a genuinely absent `.env`. On the corrected local
source, `go test ./internal/infracontrol ./internal/compose -count=1` passed.
On corrected PR head `971c0dd3`, hosted Launcher tests passed on Ubuntu,
macOS and Windows. Python lint/typecheck/test, LiteLLM image build and the
required `CI OK` status also passed. The coverage report was informational
and still running when these results were recorded.

## Limits and next checks

- Subscription credentials were represented by fake files. No real provider
  response or token refresh/restart was measured. Single-file bind mounts
  cannot atomically persist refresh writes (`EBUSY`), and an atomic host CLI
  replacement leaves the running mount pinned to its old inode. #1404 tracks
  both directions; this task does not claim durable subscription auth.
- On this Windows C: mount, a fake file appeared as mode `0777` inside Docker
  and was readable by two non-root UIDs. That does not prove all Windows
  account locations. Rootless Podman credential mapping remains unmeasured.

## Current main integration, 2026-12-17

Merged `origin/main` `a02736e1` after Podman launcher PR #1369. The merge
keeps the launcher Compose environment validation and uses the selected
Docker, Podman or nerdctl executable for Compose and direct engine commands.
The resulting head is `c9cf0b22` before this receipt update. The LiteLLM
Dockerfile and startup scripts are unchanged from verified head `c3d8bc70`.

`cd clients/launcher && go test ./... -count=1` passed all 16 tested
packages. `git diff --check` passed. A current image build through
`with-build-slot` returned exit 75 before starting: Windows C: had 4.2 GiB
free and the coordinator requires 5 GiB. WSL had 754.6 GiB free. This head
has no new live container measurement; the earlier amd64 and arm64 image,
Prisma and disposable PostgreSQL results above apply to unchanged image code.
