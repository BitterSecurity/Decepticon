# Explicit desktop run intent

## User contract

RoE approval leaves a work idle. A separate operator action starts one execution attempt for that work. A crashed or repeated request must never silently authorize another attempt. An intent is held by the trusted local work service and is not an agent tool or an OpenShell capability.

## Boundaries traced

The native Tauri host talks to a private `work_server` over bounded stdio. `WorkStore` owns the protected SQLite index, the approved RoE receipt, the latest completed intake turn, and the canonical workspace. `admission_window_at` validates the published receipt and current authorized window. `WorkSandboxResolver::ensure_approved` can provision or reuse one work-owned sandbox but has no caller yet. Existing CLI/TUI runs use a legacy workspace-based path and cannot claim a desktop work intent.

## Shapes considered

1. Let RoE approval immediately trigger sandbox setup and execution. This conflates agreeing to scope with starting a potentially target-facing operation, and a recovery retry might start work unexpectedly.
2. Return a transient `WorkAdmissionSnapshot` to Tauri and let it later call the sandbox resolver. A child restart loses the operator action and leaves no durable evidence of which exact receipt was accepted.
3. Persist a separate `WorkRunIntent` in the protected WorkStore, bound to the exact approval and an idempotency key. Only a later trusted runner may consume it after repeating current receipt, window, and live sandbox checks.

Choose shape 3. The protected store remains the only owner of authorization state. Tauri can request an intent only through the private protocol, and cannot fabricate a snapshot or target path.

## Data shape and transitions

`WorkRunIntent { id, work_id, client_request_id, candidate_id, roe_sha256, policy_sha256, context_turn_sequence, created_at, state }` has `Pending`, `Claimed`, `NeedsAttention`, and `Ended` states. `NeedsAttention` blocks further attempts until an explicit operator recovery flow reaches `Ended`; it is nonterminal. The first implementation creates and reads only `Pending` intents. A later runner will atomically claim one intent, bind a live sandbox observation and run generation, and record a terminal outcome. A `Pending` intent must not reach any tool or sandbox transport.

For a work, at most one nonterminal intent may exist. `client_request_id` is a bounded, nonempty opaque key. Repeating that key returns its original intent only if its complete approval binding still matches. A different key while an intent is nonterminal is a conflict. The intent stores no target or policy document, only immutable identifiers and digests.

`request_run_intent(work_id, request_id, displayed_candidate_id, displayed_sha)` checks the current published approval, latest completed intake turn, safe workspace, and active authorized time window. It compares the exact candidate and displayed digest with the operator's view, then inserts or returns the bound intent inside a transaction. It repeats the protected snapshot/window after the transaction before returning, so an intervening drift fails closed. A retry for an already committed intent does not create a second row. A failed or ambiguous response requires reading the intent by request ID; the UI must not generate a new ID for an automatic retry.

`run_intent_at(id, now)` is a non-granting gate for the future runner. It checks the intent is `Pending`, repeats `admission_window_at`, and compares every binding field. Path reconciliation inside `admission_window_at` may record a work conflict; the gate never creates a sandbox or dispatches a tool. The runner must still verify the live OpenShell identity, image, policy, gateway, and time immediately before every target-facing operation. The intent ID is an identifier, not a bearer token.

## Unit and rollout sequence

1. Protected schema v7 and WorkStore intent create/read with migration verification and focused behavior tests. No stdio, Tauri, agent, or sandbox caller in this unit.
2. Private stdio and Tauri command plus a distinct Start action in the work UI. A browser demo cannot issue an intent. Do not present the action until native tests pass.
3. Runner claim and per-operation reader connected to the work-owned sandbox and Quantum graph, with live gateway tests and native end-to-end verification. Only this unit can execute target-facing tools.

No desktop execution is available after unit 1. The pending intent is deliberately inert until the runner proves the full admission chain.

## Verification gate

Test schema migration from v6, exact idempotent retry, changed request binding, second active intent, stale candidate/digest, missing or altered approval, changed chat turn, closed and blackout windows, and workspace path conflicts. Run affected Rust tests through `scripts/dev-rust.sh`. Do not call the unit complete if the shared build slot is unavailable.

## Accepted implementation deviations

None. Update this section only when a reviewed implementation warrants a change.
