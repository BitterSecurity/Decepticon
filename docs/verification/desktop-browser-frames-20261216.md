# Saved desktop browser captures · local verification

Proposed change on `feat/desktop-browser-frames`, stacked on repeat runs (`549c9227`). A successful Obscura screenshot emits typed metadata and the run writer reads the PNG from the same admitted work sandbox only after a read-only provider instance check. The protected index stores event and bytes in one transaction. The Browser view displays a pinned PNG with a clear saved label and no input controls.

The sandbox daemon has a dedicated `evidence/browser/` read route with no-follow path walking and a 4 MiB bound. General Finding evidence retains its 1 MiB bound. The run keeps at most 16 frames. A rejected frame records an unavailable observation; an invalid run claim still stops the writer.

## Verification

- Python browser contract/provider tests: 23 passed, 1 existing pytest configuration warning.
- Python bounded evidence tests: collection blocked because this worktree's Python environment lacks `fastapi`.
- Desktop TypeScript check: pending; this worktree lacks `tsc`/node modules. C: recovered to about 11 GiB before the Rust checks, so dependency installation can now proceed.
- Cargo formatting: `cargo fmt --manifest-path runtime/quantum-agent/Cargo.toml --check` passed at this source revision.
- Focused Rust compile: `bash scripts/dev-rust.sh --focused check -p decepticon-quantum-runtime` passed after fixing sibling module visibility, the Browser scope import, and the artifact path comparison.
- Focused Rust library tests: `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime --lib --quiet` passed: 536 passed, 15 ignored, 0 failed. The first run exposed outdated v15 migration fixtures, a Browser error-exit regression, and an evidence fixture missing its materialized marker; those were fixed before the passing rerun. The 15 ignored tests include live dependencies and were not exercised.
- Desktop rendered Browser preview: pending.

No live OpenShell + Obscura run has been measured. The preview contains synthetic layout data only.
