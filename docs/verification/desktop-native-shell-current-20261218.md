# Native desktop shell integration, 2026-12-18

This branch starts from OSS `main` `115452ae` and carries the desktop Work shell
from draft #1525 plus the protected existing-service attach behavior from draft
#1591. The current main already contains the Work service's Unix socket and
Windows named-pipe transports from #1627. The host now probes those endpoints
before starting a service for the same `DECEPTICON_HOME`.

The shell retains Manul's detached toolbar, expandable rail and single glass
workspace. Its default rail shows engagement names. The background now uses
SaaS's daybreak lake image, byte-for-byte equal to the SaaS source at
`c81eca51a0298c884f41d74b487e9bcc25086dfd880b67dcfe572ae4d40f22fa`.
The [asset attribution](../../clients/desktop/src/assets/backgrounds/ATTRIBUTION.md)
records the photographer and stock-photo license. The composer no longer
repeats a scope or local-work label. No run, approval or instrument control is
implied by these visual changes. Rendered desktop QA on this visual head is
still pending.

The Windows integration test starts one `work_server`, creates a saved
Work through the first native host, then opens a second host for the same home.
It checks that the second host attaches and reads the same Work without owning
the first child. A later workflow step packages the Work service as a Tauri
resource and records the NSIS installer hash. These gates test native code and
package construction; opening the installed UI and a second launch still need
an interactive Windows desktop check.

## Checks so far

- `npm --prefix clients/desktop run typecheck`: passed using the existing
  locked workspace dependencies, without downloading another package tree,
  after the visual changes.
- `cargo +1.100 fmt --manifest-path clients/desktop/src-tauri/Cargo.toml --all
  -- --check`: passed after formatting the native test.
- `cargo +1.100 metadata --manifest-path
  clients/desktop/src-tauri/Cargo.toml --locked --offline --format-version 1
  --no-deps --filter-platform x86_64-pc-windows-msvc`: passed.
- `bash /home/catow/.local/bin/with-build-slot npm --prefix clients/desktop
  run build`: deferred with exit 75 before build. Windows C: had 1.5 GiB free
  against the coordinator's 5 GiB gate; WSL had 758.7 GiB free.

The native package workflow and Work host integration test have not run yet.
No packaged UI result or installer is claimed here. The existing browser-only
shell measurements are in `desktop-work-shell-20261217.md`; they do not prove
the native host. The current renderer saves messages but cannot yet produce an
AI interview reply, approved RoE, sandbox admission, a run or live instrument
views. Later slices must verify those Rust-owned states before showing them as
available in the UI.
