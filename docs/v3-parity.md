# v3.0.0 parity scoreboard

Status date: 2027-01-01. Source of record: [#1254](https://github.com/BitterSecurity/Decepticon/issues/1254). This scoreboard tracks full v2-to-v3 parity. The v3.0.0 OSS release scope is new installations; open rows remain follow-up work and must not be presented as supported upgrade behavior. See the [v2-to-v3 installation boundary](migration/v2-to-v3.md).

The published v3.0.0 Compose stack starts the Quantum image. Service
`langgraph` uses `ghcr.io/bittersecurity/decepticon-quantum-agent:3.0.0` and
execs `decepticon-quantum-server`. Service `time-window-resumer` uses the same
versioned Quantum image.

The earlier v2.2.2 release used Python LangGraph. The public installer now
downloads the v3.0.0 release Compose. Existing v2 data remains outside the
qualified new-install path.

Shipping Quantum for new installs does not prove v2 upgrade parity. This page
does not mark a remaining gate Closed without a qualifying measurement.

| Gate | Status |
| --- | --- |
| Every production role, prompt, middleware slot, policy, and tool contract registered on the Rust graph, with observable behavior compared to Python | Open |
| Model selection, fallback, budgets, streaming, interrupts, and checkpoint resume through the existing CLI | Open |
| OpenShell admission, RoE enforcement, and sandbox behavior on a live local Compose stack | Open |
| Migration for existing Python checkpoints, including rollback. A transcript fork is not resume | Open. The 2026-12-08 measurement copied a disposable two-message fixture and generated a new checkpoint ID |
| Default Compose switched to Rust for new installs; rollback and upgrade from existing v2 data verified | Open: new-install switch shipped, rollback and upgrade unverified |
| Reproducible measurements, supported-platform results, and signed release artifacts | Open |

The migration and rollback row includes the [shared workspace publication
contract](architecture/rust-quantum-migration-design.md#shared-workspace-publication-during-migration).
A successful save alone cannot demonstrate that both revisions are readable
after a concurrent write or an interrupted retry.

Do not claim that existing v2 conversations resume in v3, or that every v2
feature has parity, while these rows are open. The published new-install
v3.0.0 release has its source and candidate evidence in the
[release notes](https://github.com/BitterSecurity/Decepticon/releases/tag/v3.0.0);
follow [RELEASE.md](../RELEASE.md) for future release qualifications.
