# Quantum Agent runtime (OSS v3.0.0)

The published v3.0.0 OSS stack runs this Rust server as its agent runtime.
The Compose service retains the name `langgraph` for the CLI, TUI, and MCP
client contract, but its image is `decepticon-quantum-agent:3.0.0` and its
process is `decepticon-quantum-server`. The default API port is 2024. The
`time-window-resumer` service uses the same versioned image. See the
[v3.0.0 release notes](https://github.com/BitterSecurity/Decepticon/releases/tag/v3.0.0)
and [runtime architecture](../../docs/architecture.md).

The Go launcher selects an engagement, binds its host workspace at
`/workspace`, supplies the machine-readable RoE, and starts the Compose
services. Quantum serves the LangGraph-compatible thread and run routes
used by the TUI and `decepticon mcp serve`. Its registered graphs, tools,
workflow pins, and scope rules are implemented in this crate. The OpenShell
gateway admits a separate sandbox for engagement commands. Without
`DECEPTICON_OPENSHELL_ENDPOINT`, a raw development server uses a state
backend and does not attach bash tools; that is not a full installed-stack
test. See the [OpenShell deployment guide](../../docs/deploy/openshell-gateway.md).

## Source entry points

| Path | Role |
| --- | --- |
| `src/bin/server.rs` | HTTP agent server and graph registration |
| `src/bin/time_window_resume.rs` | Scheduled resume worker |
| `src/bin/decepticon-mcp/` | MCP stdio bridge |
| `src/engagement_backend.rs`, `src/filesystem.rs` | Scoped workspace access |
| `src/orchestration/`, `src/opplan/` | Objective dispatch and execution plan |
| `src/agent/`, `src/slots.rs` | Specialist construction and middleware slots |
| `src/blue/` | Optional Blue graph integration; the sensor is external |

The published runtime includes only the graph bundles selected at startup.
The v3 Quantum API lists plugin bundles but does not support live enable or
disable calls. Its `autobot` graph registers only when Blue is enabled and a
Blue model is configured. See [agents](../../docs/agents.md),
[Blue Cell](../../docs/features/blue-cell.md), and
[external MCP clients](../../docs/integrations/external-agents.md).

## Release and upgrade boundary

v3.0.0 was published for **new installations**. Existing v2.2.2 Python
checkpoints and conversations are not a supported in-place upgrade. Keep the
v2 home and volumes, use a separate `DECEPTICON_HOME` and
`DECEPTICON_STACK_NAME`, and follow the
[v2-to-v3 installation boundary](../../docs/migration/v2-to-v3.md).
The optional checkpoint migration remains experimental. The
[parity scoreboard](../../docs/v3-parity.md) tracks remaining upgrade and
feature-parity work. Historical migration design and early source-only
measurements are in [the architecture records](../../docs/architecture/)
and [benchmark records](../../benchmark/); they do not describe the current
published runtime.

## Development checks

Use the repository's [Rust build wrapper](../../docs/development/rust-builds.md)
from a task worktree. It coordinates the shared Cargo target and limits peak
memory. For installed-product checks, use the public installer and published
v3.0.0 images instead of a source build. Verify the launcher version, OCI
image digests, service health, model response, MCP calls, and conversation
resume independently; a successful compile does not establish those results.
