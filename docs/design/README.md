# Design records and current v3.0.0 behavior

The public v3.0.0 OSS release runs Rust Quantum Agent through the Go launcher,
Ink TUI, OpenShell gateway, and versioned Compose images. Start with the
[release notes](https://github.com/BitterSecurity/Decepticon/releases/tag/v3.0.0),
[getting started](../getting-started.md), [CLI reference](../cli-reference.md),
and [runtime architecture](../architecture.md) for installed behavior.

| Design document | Use it for |
| --- | --- |
| [Extension contract](extension-contract.md) | Current ownership rules for capabilities, skills, workflows, and trusted clients |
| [Workflow authoring](workflow-authoring.md) | Current workflow source and version pinning |
| [Rust and Quantum migration design](../architecture/rust-quantum-migration-design.md) | Remaining v2 data migration and full parity work, beyond the shipped new-install cutover |
| [Repository boundaries](v3-repository-boundaries.md) | Proposed future Rust package layout, not the v3.0.0 directory layout |

Dated files in this directory record the design state when written. They may
mention Python LangGraph, an HTTP sandbox, or the former web dashboard. Those
references are historical and are not instructions for a v3.0.0 install.
Preserve them for decision history; use the current guides above for commands,
service names, and release support boundaries.
