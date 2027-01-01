# v3.0.0 parity scoreboard

Status date: 2027-01-01. Source of record: [#1254](https://github.com/BitterSecurity/Decepticon/issues/1254). This scoreboard tracks full v2-to-v3 parity. The v3.0.0 OSS release scope is new installations; open rows remain follow-up work and must not be presented as supported upgrade behavior. See the [v2-to-v3 installation boundary](migration/v2-to-v3.md).

Live source Compose starts the Quantum image. Service `langgraph` uses `ghcr.io/bittersecurity/decepticon-quantum-agent` and execs `decepticon-quantum-server`. Service `time-window-resumer` uses the same Quantum image.

Published `v2.2.2` still ships Python LangGraph. That release Compose uses `ghcr.io/bittersecurity/decepticon-langgraph` and runs `langgraph dev`. The public installer downloads the latest release Compose.

Source Compose starting Quantum is not A5 completion. Merged Rust preview work is not parity. This page does not mark any gate Closed without a new measurement.

| Gate | Status |
| --- | --- |
| Every production role, prompt, middleware slot, policy, and tool contract registered on the Rust graph, with observable behavior compared to Python | Open |
| Model selection, fallback, budgets, streaming, interrupts, and checkpoint resume through the existing CLI | Open |
| OpenShell admission, RoE enforcement, and sandbox behavior on a live local Compose stack | Open |
| Migration for existing Python checkpoints, including rollback. A transcript fork is not resume | Open. The 2026-12-08 measurement copied a disposable two-message fixture and generated a new checkpoint ID |
| Default Compose switched to Rust in the same wave that removes the old orchestrator, with rollback | Open |
| Reproducible measurements, supported-platform results, and signed release artifacts | Open |

The migration and rollback row includes the [shared workspace publication
contract](architecture/rust-quantum-migration-design.md#shared-workspace-publication-during-migration).
A successful save alone cannot demonstrate that both revisions are readable
after a concurrent write or an interrupted retry.

Do not claim that existing v2 conversations resume in v3, or that every v2 feature has parity, while these rows are open. A new-install v3.0.0 release still requires the source, installed-product and candidate-artifact checks in [RELEASE.md](../RELEASE.md) on its selected SHA.
