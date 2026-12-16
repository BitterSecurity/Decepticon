# Desktop repeat run and retained history sketch — 2026-12-16

Base `origin/main` 2436796bfdc0ad88ceed9f416881605f9c58c4a5, stacked on `feat/desktop-instrument-surfaces` 62ce1afd7af791a3d7bf229110c70805cc5ddf4d. The upstream source PR is #1449.

## Shapes

**A — explicit run history (chosen).** The work owns an ordered collection of immutable intent/generation snapshots. A query lists runs newest first and an exact intent ID selects events for one run. The current Start gate always consults the newest durable run, regardless of which run the UI is viewing. A completed run is terminal and permits a new request ID; a pending, claimed, or needs-attention run blocks it. The Start coordinator may retire an in-memory claimed entry only after the matching durable intent is ended. The work-owned OpenShell sandbox is reused after policy and identity validation; graph checkpoints remain intent/generation-scoped. UI retains the history and selects an exact run for Findings, defaulting to newest.

**B — latest only (rejected).** Remove the in-memory Start entry and let the existing latest-only observer switch to the new run. This makes another Start possible but hides earlier findings and progress in the desktop, which breaks the work-as-unit UX.

## Contract

- Define one run summary model with intent ID, client request ID, generation, state, and created time. List and exact observation must be scoped to the work ID. A schema v14 order table assigns a persistent sequence through an insert trigger; its cursor survives SQLite `VACUUM`. Page the history so old runs remain reachable.
- Keep the existing latest observation as the default for old clients; add an optional exact intent selector and a paged run-list command through stdio, Tauri, and TypeScript. An unknown or foreign-work intent must not reveal events.
- Keep two UI identities: newest durable run for Start/polling, selected run for display. Start may be offered only if newest is `ended` (or absent), approved RoE is still current, and the prior Start marker is reconciled. A new Start gets a new request ID and pins the then-current instrument revision. Once the request is durably pending, select that run; preserve old run history and findings.
- A `needs_attention` run is deliberately not retried here. It requires an explicit recovery/abandon contract later. No automatic second sandbox, no replay of a claimed generation, no mutation of an old run's evidence.
- Run history is observational and may include pending runs with no generation; event reads for them return an empty list. Use bounded page sizes and stable cursor semantics.

## Verification and open gates

Test two sequential ended runs under one work, stable newest/list order, exact event isolation, foreign-work denial, coordinator retry identity, and rejection while a run is pending/claimed/needs_attention. Typecheck and render desktop work flow with synthetic two-run data. Native OpenShell and Tauri verification must pass before the PR is ready; the shared build slot currently returns 75 due Windows C: headroom.

Parent accepted A for implementation before delegating. Independent review found that a raw `rowid` cursor can change under `VACUUM`, and that a new unknown Start marker must not be mistaken for an older ended run. Parent accepted a v14 order table and client request binding to correct those deviations.
