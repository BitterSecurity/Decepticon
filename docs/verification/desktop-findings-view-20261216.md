# Desktop findings view verification, 2026-12-16

This change adds a Findings view to the selected desktop work. It reads the existing `work_run_observe` event stream, using the same work ID and run generation as the conversation. Finding and evidence cards display only persisted event fields: record ID, event sequence, saved timestamp, title or label, and severity when supplied. They are labelled as events, not independently verified findings. The view offers further pagination while the current page is full and does not call an incomplete page an empty result set.

## Local checks

- `npm ci --workspace @decepticon/desktop --include-workspace-root=false --ignore-scripts --no-audit --no-fund` passed; 34 packages installed from the repository lockfile.
- `npm run typecheck --workspace @decepticon/desktop` passed.
- `git diff --check` passed.

## Limits

`runtime/quantum-agent/src/work_store/observed_run.rs` currently projects tool progress and assistant text. `WorkRunEventData::Finding` and `Evidence` exist in the persisted event contract, but the live runner does not emit them. The cards therefore cannot yet prove end-to-end findings parity. The native Tauri flow and a real result record were not exercised because the shared build coordinator is blocked by Windows C: storage headroom. Browser preview does not create native runs. A later runtime change must project structured finding and evidence records with source and verification state, then test them with a live local run.
