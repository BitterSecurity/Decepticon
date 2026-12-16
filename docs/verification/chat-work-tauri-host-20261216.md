# Native work-host bridge verification

This unit registers native Tauri commands for a private `work_server` child.
The renderer has no work UI connection yet.

## Local checks

- `cargo +1.100 check --locked --manifest-path
  clients/desktop/src-tauri/Cargo.toml` passed through the shared build slot
  in 1m25s on Linux, compiling the Tauri host with the new commands.
- `cargo fmt --check`, locked offline no-deps Cargo metadata and
  `git diff --check` passed.
- The first affected Rust test attempt returned coordinator exit 75. C: had
  5,179,817,984 bytes (4.8 GiB) and WSL had 753.4 GiB free; the coordinator
  requires 5 GiB on C:. Shared, reversible NTFS compression of generated
  artifacts recovered C: before the successful rerun; no shared cache or
  verified binary was deleted.
- The affected `work::tests::` Rust tests passed 2/2 through the shared slot.
  The real-child test is ignored by default, then was explicitly run with
  `DECEPTICON_WORK_SERVER_BIN` set to the actual Linux `work_server` in the
  Git-common Cargo target. It passed 1/1 in 0.28s: an unauthenticated read was
  denied, an authenticated first work was committed and retrieved, and a new
  child recovered it after the first child was dropped.
- The full non-ignored desktop Rust suite passed 6/6 through the shared slot;
  two real-child tests are ignored by default. Final Rust format and
  `git diff --check` passed. C: had 6,740,725,760 bytes free afterward.

The child port is announced after it binds `127.0.0.1:0`. Startup failure
kills and reaps the child, and request errors do not replay a potentially
side-effecting call. The host checks child liveness before each request.
Independent source review found no additional command-input, startup-cleanup
or response-size blocker; it identified the forced-exit orphan below as a
blocking installed-app lifecycle issue.
There is still a narrow process-exit/port-reuse race between that check and
the HTTP connect; the current bearer-token protocol cannot authenticate a
replacement listener before sending a request. A separate same-home singleton
unit is in progress. Neither limitation is claimed solved by this unit. The
separate `work_server` executable is not bundled by the current desktop
preview, whose Tauri bundle configuration is inactive.
`OwnedWorkChild::Drop` only reaps the child on normal Tauri teardown. A forced
host exit can leave a live child holding the same-home singleton lease; there
is no Windows Job Object or Unix parent-death binding in this unit. This is an
open installed-app lifecycle gate, not covered by the real-child Drop test.

This paragraph records the original host unit. The follow-up
[parent lifetime unit](chat-work-parent-lifetime-20261216.md) adds an opt-in
pipe signal for Tauri-owned children and tests its forced-exit behavior.
