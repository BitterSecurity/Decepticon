# Work server parent lifetime verification

This unit adds an explicit `--watch-parent-stdin` bootstrap to the Rust work
server and makes the Tauri host retain the pipe write end with the child
handle. It does not package the desktop app or connect an intake model.

## Local checks on 2026-12-16

- Linux focused real-process suite `work_server_parent_pipe`: 3/3 passed,
  with one ignored helper invoked by the forced-pipe-owner test. It checked
  incomplete and wrong frames before store open or port announcement; a
  direct pipe close released the singleton lease; and a separate process
  holding the only write handle was force-killed before same-home restart.
- The same Linux run also passed existing `work_server_singleton` 2/2 and
  `work_service_local` 2/2. The latter still exercises the legacy exact
  32-byte secret plus EOF bootstrap.
- Native Windows `cargo.exe +1.100 test --locked --test
  work_server_parent_pipe -- --nocapture` passed 3/3 with one ignored helper
  invoked by the forced-pipe-owner test. The real test binary was a Windows
  `.exe` in `C:\Users\catow\AppData\Local\decepticon-quantum-target`; the
  test finished in 1.52s after a 1m43s compile through the shared build slot.

- Linux `work_server` binary build passed. The ignored Tauri real-child
  test passed 1/1 using that binary and the existing verified Tauri Cargo
  target. It closed the retained parent pipe, observed a successful child
  exit, and restarted the server on the same home.
- Rust runtime Clippy for `work_server` and the parent-pipe test passed with
  `-D warnings`. Tauri Clippy passed with `-D warnings` after simplifying
  an existing nested conditional in the touched host file.
- The first Tauri test attempt used a fresh local target and was interrupted
  during compilation to avoid filling C:. The successful rerun reused the
  existing verified Tauri target. The native Windows target was reused for
  the server process test. Neither interruption was a product test failure.

## Limits

The parent pipe is a lifecycle signal for Tauri-owned children. The
force-kill test kills a distinct process holding the sole pipe write handle;
it verifies kernel pipe closure on both Linux and native Windows. It does
not run a packaged Tauri executable through forced termination. The local loopback
protocol still has a same-user process port-identity race if the child dies
between host liveness inspection and a request. The native installer still
needs to bundle `work_server`; this source unit does not prove packaged use.
