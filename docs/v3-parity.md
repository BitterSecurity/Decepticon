# v3.0.0 parity scoreboard

Status date: 2026-12-22. Source of record: [#1254](https://github.com/BitterSecurity/Decepticon/issues/1254). This page does not close the gate and does not authorize a v3.0.0 tag.

The default Compose service is still Python LangGraph. Merged Rust preview work is not parity.

| Gate | Status |
| --- | --- |
| Every production role, prompt, middleware slot, policy, and tool contract registered on the Rust graph, with observable behavior compared to Python | Open |
| Model selection, fallback, budgets, streaming, interrupts, and checkpoint resume through the existing CLI | Open |
| OpenShell admission, RoE enforcement, and sandbox behavior on a live local Compose stack | Open |
| Migration for existing Python checkpoints, including rollback. A transcript fork is not resume | Open. The 2026-12-08 measurement copied a disposable two-message fixture and generated a new checkpoint ID |
| Default Compose switched to Rust in the same wave that removes the old orchestrator, with rollback | Open |
| Reproducible measurements, supported-platform results, and signed release artifacts | Open |

Do not tag v3.0.0, and do not tell users the runtime cutover has shipped, until every row is met on the release SHA.
