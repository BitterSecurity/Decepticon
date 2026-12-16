# Saved desktop browser captures · local verification

Proposed change on `feat/desktop-browser-frames`, stacked on repeat runs (`549c9227`). A successful Obscura screenshot emits typed metadata and the run writer reads the PNG from the same admitted work sandbox only after a read-only provider instance check. The protected index stores event and bytes in one transaction. The Browser view displays a pinned PNG with a clear saved label and no input controls.

The sandbox daemon has a dedicated `evidence/browser/` read route with no-follow path walking and a 4 MiB bound. General Finding evidence retains its 1 MiB bound. The run keeps at most 16 frames. A rejected frame records an unavailable observation; an invalid run claim still stops the writer.

## Verification

- Python browser contract/provider and bounded evidence tests: `uv run --locked --group dev pytest -q packages/decepticon/tests/unit/sandbox_browser/test_contract_and_registry.py packages/decepticon/tests/unit/sandbox_server/test_evidence_read.py` passed: 25 tests. The earlier missing-`fastapi` environment was resolved using the repository's locked `uv` environment. The installed `uv` emits an existing `exclude-dependencies` settings warning.
- Desktop TypeScript check: `npm run typecheck -w @decepticon/desktop` passed after workspace dependency installation.
- Desktop production frontend build: `bash /home/catow/.local/bin/with-build-slot npm run build -w @decepticon/desktop` passed (Vite 8.3.5, 83 modules).
- Desktop Tauri focused check: `bash scripts/dev-rust.sh --focused check --manifest-path ../../clients/desktop/src-tauri/Cargo.toml -p decepticon-oss-desktop` passed after adding the missing RoE approval serialization and correcting three command result type visibilities. The desktop lockfile gained Tokio's signal-hook dependencies during this check.
- Cargo formatting: `cargo fmt --manifest-path runtime/quantum-agent/Cargo.toml --check` passed at this source revision.
- Focused Rust compile: `bash scripts/dev-rust.sh --focused check -p decepticon-quantum-runtime` passed after fixing sibling module visibility, the Browser scope import, and the artifact path comparison.
- Focused Rust library tests: `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime --lib --quiet` passed: 536 passed, 15 ignored, 0 failed. The first run exposed outdated v15 migration fixtures, a Browser error-exit regression, and an evidence fixture missing its materialized marker; those were fixed before the passing rerun. The 15 ignored tests include live dependencies and were not exercised.
- Desktop rendered Browser preview: opened the dev UI in Ego Lite at 1536 × 864, created a synthetic work, selected Browser, and inspected the saved-capture empty/preview state. Screenshot: `C:\Users\catow\Pictures\Screenshots\decepticon-browser-frames-desktop-1536-20261216.png`. The view clearly labels the synthetic capture and offers no browser input control.

No live OpenShell + Obscura run has been measured; neither binary is available on this host. The rendered preview contains synthetic layout data only, and the PNG detail display has been covered by Rust storage/record tests rather than a live provider capture.
