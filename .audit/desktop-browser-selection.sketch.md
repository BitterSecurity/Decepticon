# Browser work selection implementation sketch — 2026-12-16

Base: latest origin/main 2436796bfdc0ad88ceed9f416881605f9c58c4a5. Stack: origin/feat/desktop-evidence-capture 54e21d1d. Branch: feat/desktop-instrument-surfaces. Design PR #1445 (`docs/design/desktop-work-instruments.md`) is separate and not merged into this source branch.

## Boundary and choices

A: WorkStore v13 has desired work instrument selection with revision, idempotent mutation request IDs, and immutable per-intent snapshot. Start carries the exact revision the operator saw. WorkRunOwner gates browser tool registration from the intent snapshot and checks actual Obscura binary via the same admitted sandbox. Chat setup card and work Details read one status source. This expands to Ghidra/BloodHound without mutating run intent columns repeatedly.

B: Add browser_enabled to works and run intents, with global browser provider from device settings. Simpler initial SQL but weak for retry identity and future instruments; would require separate ad hoc columns and status branches. Reject B.

## Implementation

- Model `InstrumentId` enum with Browser, Ghidra, BloodHound; only Browser selectable until real same-sandbox binaries and Rust work adapters exist. Desired selection defaults off for every work. Status never calls a configured provider `ready` without admitted runtime observation.
- `WorkStore::instrument_selection(work_id)` returns revision + enabled set. Device provider configuration is checked separately. `set_work_instruments(work_id, request_id, expected_revision, enabled)` is idempotent under a unique work/request key. Retry returns same recorded result; a reused key with different payload conflicts. Stale revisions conflict. Editing after an active run changes desired selection without changing its saved snapshot. Repeat Start is outside this branch.
- Extend Start request all the way through desktop API, Tauri and stdio with `displayed_instrument_revision` and exact enabled IDs or digest. `request_run_intent` compares current selection to displayed selection and inserts immutable intent snapshot in the same SQLite transaction as intent; retry checks exact snapshot. This prevents a browser tool grant appearing after the operator's RoE/selection review. Current run does not inherit later selection edits.
- `WorkRunOwner::execute` loads snapshot by claim intent/work/generation, overrides `WorkGraphConfig.browser_provider` to None when unselected, and checks configured Obscura plus actual binary in the one admitted sandbox when selected. Missing binary fails explicitly to needs_attention before model invocation. No host/browser target navigation. Do not register Ghidra/BloodHound tools or claim them ready.
- UI uses chat-first small instrument card and work details panel from one typed work selection API; show unavailable without configured provider and actual run state separately. No new full setup wizard. Browser selection is an explicit click, not inferred from chat prose. Start pins the displayed selection revision.
- Preserve legacy direct fixture/old intent compatibility as browser off. New native Start must always pin. Do not mark false browser ready in browser preview.

## Verification

Focused Rust tests for idempotent update, stale revision, cross-work isolation, Start race/retry, current-run pin, selected missing binary, unselected graph tool absence. Tauri/TS typecheck and rendered desktop chat→selection→Start preview. Native OpenShell and Tauri checks required before PR ready. Build slot 75 and missing dependencies must be recorded, not bypassed.
