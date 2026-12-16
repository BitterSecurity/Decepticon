# LiteLLM subscription credential reconciliation — local evidence

Status: [draft PR #1410](https://github.com/BitterSecurity/Decepticon/pull/1410) for [issue #1404](https://github.com/BitterSecurity/Decepticon/issues/1404), stacked on [PR #1409](https://github.com/BitterSecurity/Decepticon/pull/1409). No OSS release or deployment.

## Cause and boundary

A single-file Docker bind pins the selected host CLI credential inode. A host
CLI atomic replacement does not update the container view, while an in-container
atomic rename over the bind fails with `EBUSY`. Both Claude and Codex handlers
previously ignored persistence failure and returned the refreshed token from
memory. The LangGraph factory checked a second single-file bind, so fallback
selection could remain stale after re-login or logout.

The proposed boundary gives the host CLI ownership of its original file, the
host launcher/daemon ownership of a stack-scoped private source mirror, and
LiteLLM ownership of a separate refresh overlay. The overlay is valid only for
the source digest from which it was derived. LangGraph sees the source state
read-only for method selection. The Rust Quantum runtime continues to route
through the same LiteLLM proxy; it does not gain a second token store.

## Measured locally on 2026-12-16

- Go launcher `go test ./internal/credentialmirror ./cmd ./cmd/infracontrol`:
  passed, including atomic host replacement, deletion, symlink rejection,
  daemon heartbeat requirement and stack namespace separation.
- Cross-compiled the focused credential mirror Go test binary for Windows
  amd64 and ran it natively through WSL interop: 3 tests passed; the symlink
  portion was skipped because this Windows user lacks symlink creation
  privilege. The temporary 6.9 MiB test executable was removed afterward.
- Python OAuth/mirror targeted suite: 115 passed. It includes actual Claude
  and Codex handler refreshes with fake provider responses, overlay after
  restart, host replacement during refresh, concurrent workers, stale
  heartbeat, failed persistence, and malformed-overlay rejection. Ruff passed
  on affected Python files.
- Python model factory suite: 239 passed, including a stale direct file that
  must not override a newer mirror logout or stale heartbeat.
- Independent review found an uncertain-write defect: a completed overlay
  rename followed by directory-sync failure let the next request use a token
  whose persistence had been reported as failed. A durable pending marker now
  blocks that generation after failure and restart until host re-login. The
  review also found that the factory admitted malformed mirror payloads and
  that a running graph could keep a subscription route after host logout.
  Payload shape validation and dispatch-time source checks address both.
  The final combined affected Python suite passed 352 tests after these changes,
  including configured and explicit fallback behavior after host logout.
  Targeted BasedPyright reported 0 errors and 3 existing middleware-slot
  attribute warnings.
- `docker compose config --quiet` passed with a temporary empty `.env` for
  both default and named stack interpolation; the temporary file was removed.
- Using the previously verified `decepticon-litellm:1390-amd64-candidate2`
  image with the changed Python files bind-mounted, UID 1000 read a selected
  source, wrote and fsynced its overlay, and observed an atomic host source
  replacement while the container remained running. The same non-root image
  wrote and fsynced an overlay through a Windows C: path bind. The updated
  startup preflight accepted a selected mirror under UID 1000 (`--help` exit 0).
  These are fake credentials; no provider request was sent.
- Two separate Python worker processes inside the non-root candidate image
  shared a Windows C: overlay bind and attempted the same refresh concurrently.
  The file lock allowed one provider callback; both workers received the one
  committed overlay result.
- A fresh full image build was requested through `with-build-slot` and
  deferred with exit 75: Windows C: 3.8 GiB available, below the 5 GiB
  coordinator minimum; WSL had 751.3 GiB available. No fresh image artifact
  exists yet for this change.

## Remaining gates before review readiness

- Build the fresh LiteLLM and LangGraph images once the shared build slot
  admits the build, then run their actual Compose startup and the subscription
  selection/refresh/re-login flow with fake provider responses.
- Verify the full native Windows launcher and Linux/WSL host daemon against
  their real Compose stacks. Focused Go mirror tests ran natively on Windows;
  the local Windows C: bind check covered container file behavior.
- Reconcile the stacked PR with #1409 after that PR merges, run affected checks
  on the rebased head, and record exact hosted check status. Provider-backed
  account testing needs an authorized test credential and has not run.
