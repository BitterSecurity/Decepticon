# Cross-judgment: chat-first engagement architecture

## Scores (0–5)

| Criterion | Candidate A | Candidate B | Evidence |
| --- | ---: | ---: | --- |
| One visible chat and work continuity | 4 | 4 | A has one proposed Quantum thread; B explicitly projects two pinned threads into one durable timeline. Both can satisfy the UI. |
| Operator RoE custody and preapproval boundary | 4 | 5 | Both separate proposal and operator approval. B's distinct intake graph makes lack of execution tools structural. |
| Exactly one OpenShell sandbox per engagement | 4 | 4 | Both identify the second `PublicWebSandbox` and require retiring it from this flow. Neither proves the replacement policy or optional tool image yet. |
| Current Quantum/Go/CLI/TUI compatibility | 2 | 4 | Current contract keeps Plan and Red in separate threads and pins workflows by purpose. A's single-thread router needs a Quantum compatibility prototype and a contract change. B uses current static graph registration. |
| Durability and recovery | 4 | 4 | Both require local SQLite metadata and checkpoints with crash reconciliation; B's timeline needs a causal sequence implementation. |
| Incremental, measurable delivery | 4 | 4 | Both have staged tests; B puts persistence before model and UI. |
| **Total** | **22/30** | **25/30** | Choose B as the base. |

## Source checks and corrections

- `docs/design/engagement-session-contract.md` says Plan, Red and Blue retain separate threads. `docs/design/extension-contract.md` pins execution and planning workflows separately, rejects cross-purpose pins, and says select another execution workflow in a new thread. `runtime/quantum-agent/src/bin/server.rs` registers `soundwave` and `decepticon` as distinct graphs. Candidate A's single Quantum thread is a valid research option, but cannot be the initial implementation decision without a demonstrated graph/checkpoint and pin migration.
- Candidate B calls the marker `plan/.started` correctly in its transition step. The source `clients/launcher/internal/engagement/lifecycle.go` joins `workspacePath/plan/.started`; both designs correctly identify `clients/launcher/cmd/start.go:505` as writing it before a target run. Candidate A's generic `.started` wording should be made explicit in the final design.
- Both designs imply one common machine RoE validator, but the existing Go creator writes a minimal `engagement_name` plus `machine_enforcement` document (`clients/launcher/internal/engagement/direct_scope.go`), whereas Rust `operator_api.rs` parses required full-document fields including `start_date`, `end_date`, `engagement_type`, `testing_window` and `authorization_reference`. A contract migration must distinguish the legacy minimal form, the new review form, and the effective machine policy. Do not claim the current `/roe/validate` accepts Go output.
- `runtime/quantum-agent/src/sandbox/public_web.rs` uses a `dcptw-*` sandbox. A one-sandbox rule is a deliberate change from the current separate public-web boundary, documented in `docs/design/2026-11-03-roe-openshell-boundary.md` and ADR-0020. Reusing the engagement sandbox for search/fetch needs a real policy and network isolation test; disable this capability until that test passes.
- Candidate B's `Phase` enum includes `Ready`, which depends on a live sandbox observation and should be a derived status. Candidate A's separation of durable authorization state, sandbox observation, and run state is stronger and should be grafted.
- Candidate B uses `operator_capability` as an API parameter without saying how the caller receives it. The final design should define a native/TUI action channel and an unforgeable, scope-bound approval receipt, and ensure model tools and renderer page tokens cannot invoke approval. A's receipt fields and create-only file semantics are useful.
- Candidate A proposes one Rust process per work without measurement. B allows a multi-work service or per-work children; pick an initial supervisor model only after verifying concurrent work, resource budget, and single-writer behavior. Neither should permit independent writers for the same workspace.
- Candidate B's execution handoff must preserve the source transcript IDs, candidate digest and exact approved RoE digest. A prose summary alone is untrusted context. The execution thread should not inherit planning authority, workflow pins or tool grants from model text.

## Recommended synthesis

Use candidate B's two pinned Quantum threads and one durable engagement timeline, with a dedicated Decepticon intake graph lacking target-facing tools. Graft candidate A's immutable work ID/title split, separate authorization/sandbox/run state, exact approval receipt, create-only atomic RoE publication, per-work writer lock, and explicit restart rule that does not replay side-effecting actions. Keep Soundwave as optional planning expertise inside the work after approval where its current purpose fits; do not make a separate desktop Plan mode a prerequisite.

Order the first implementation unit as a source-tested Rust contract: canonical workspace identity; legacy/new RoE formats and validator reconciliation; typed proposal and approval states; event ordering and thread link; direct API rejection before approval. Then deliver persistence, intake graph, client adapters, one-sandbox execution, and native product verification. Do not call current draft desktop/server PRs complete or merge-ready on the strength of this design review.
