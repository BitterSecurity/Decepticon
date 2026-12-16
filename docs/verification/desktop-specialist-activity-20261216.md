# Desktop specialist activity verification, 2026-12-16

This change subscribes the claimed work runner to Quantum custom events. It saves only validated `subagent_start` and `subagent_end` identity and phase fields. The native desktop projects each saved event beside the matching bundled glass avatar. Event timestamps come from the run event store. The `?activity-preview` browser fixture is synthetic and is unavailable in production.

## Local checks

- `cargo fmt --manifest-path runtime/quantum-agent/Cargo.toml --all` passed.
- `npm ci --workspace @decepticon/desktop --include-workspace-root=false --ignore-scripts --no-audit --no-fund` passed; 34 packages installed from the lockfile.
- `npm run typecheck --workspace @decepticon/desktop` passed.
- `bash scripts/dev-rust.sh --focused check -p decepticon-quantum-runtime` exited 75 before compilation. The coordinator measured Windows C: 0.7 GiB free against its 5 GiB floor and WSL 747.0 GiB free against its 20 GiB floor.
- Independent code review found no serious projection issue and identified a missing public re-export. A separate no-comments review found an unnecessary `Result` wrapper and a free-string specialist phase. The projection now returns `Option`, a serde enum accepts only `started` or `ended`, and the enum is re-exported for Rust consumers.
- Windows Ego Lite rendered the 1536 × 706 `?activity-preview` route. The Recon glass avatar appeared beside both start and end cards; the banner said the activity was synthetic. Screenshot: `C:\Users\catow\Pictures\Screenshots\decepticon-specialist-activity-pair-20261216.png`.

## Limits

The Rust projection tests have not run. The native Tauri and live OpenShell specialist flows have not run. The development preview proves layout only; it does not exercise a Quantum model, sandbox, or persisted event. A later native run must prove that parallel sessions keep separate IDs, start and end survive restart, and prompts or tool content never appear in the persisted run event stream.
