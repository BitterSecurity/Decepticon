# Proposed v3 repository boundaries

Status: proposed, 2026-12-29. This describes a target layout, not the current
source tree or a completed runtime cutover. The v3 parity and upgrade gates in
[`v3-parity.md`](../v3-parity.md), #2034 and #2044 still decide release readiness.

## Current placement

| Path | Current owner |
| --- | --- |
| `packages/decepticon` | Published Python LangGraph product, skills and workflow documents, and legacy tool code |
| `packages/decepticon-core`, `packages/decepticon-sdk` | Python contracts and plugin author SDK |
| `runtime/quantum-agent` | One large Decepticon Rust crate: graphs, Work state, adapters, API handlers and multiple binaries; consumes pinned external QuantumAgent crates |
| `runtime/python-checkpoint-migrate` | Independent stopped v2.2.2 to Quantum converter and receipt verifier |
| `runtime/sandbox-web`, `runtime/sandbox-scanner` | Sandbox-side Rust tools |
| `clients/launcher`, `clients/cli`, `clients/desktop` | Go host launcher, TypeScript TUI and desktop client |
| `containers`, `docker-compose*.yml` | Image builds and service topology |

The source Compose already selects the Rust server for its historical
`langgraph` service. Published v2.2.2 still selects Python LangGraph. Neither
fact turns the Decepticon runtime into a fork of QuantumAgent: its Cargo files
pin QuantumAgent as an external framework dependency. The remaining structure
problem is that Decepticon-specific Rust responsibilities share one crate and
their ownership is difficult to enforce.

## Target layout

```text
runtime/
  agent/                         # one Decepticon Rust workspace
    crates/
      domain/                    # Work, scope, evidence, workflow and pin contracts
      engine/                    # roles, graph construction, execution and resume
      integrations/              # PostgreSQL, OpenShell, models, KG, telemetry
      api/                       # Axum HTTP protocol, authentication and handlers
    bins/
      server/                    # composition root and HTTP listener
      resumer/                   # scheduled resume worker
      mcp/                       # MCP adapter
  migration/
    python-checkpoint/           # stopped source converter; separate lockfile
  sandbox/
    web/                         # restricted public-web binary
    scanner/                     # scanner binary
clients/
  launcher/                      # host command, installer state and Docker control
  tui/                           # interactive client
  desktop/                       # desktop client
  shared/                        # versioned client protocol types where needed
packages/
  decepticon*/                   # Python compatibility and plugin SDK
containers/                      # image definitions, not product logic
```

This is a path ownership plan. Do not create a crate for every tool. Start with
modules inside each owner and split a crate only when a stable public contract,
an independent test boundary or a build boundary justifies it. Keep the
external QuantumAgent crates in Cargo dependencies; do not copy their source
into this tree.

## Dependency rules

1. `domain` contains serializable data, validation and pure state transitions.
   It does not import Docker, HTTP, SQL, a model client or QuantumAgent.
2. `engine` owns Decepticon role and workflow behavior. It consumes `domain`
   and pinned QuantumAgent graph, checkpoint and harness APIs. It requests
   external effects through explicit interfaces; untrusted model content
   cannot choose a workflow pin or scope.
3. `integrations` implements those interfaces. OpenShell admission and
   sandbox operations retain their RoE and Work ownership checks. Database
   credentials do not stand in for the installation signing key.
4. `api` exposes the versioned HTTP contract with Axum and delegates to the
   engine. `server` wires the API, engine and adapters, rather than becoming a
   second place for graph behavior.
5. Clients call the server contract. The host launcher owns installation,
   Docker lifecycle and noninteractive commands. `decepticon` without a
   subcommand starts the TUI; `decepticon status`, `migrate`, `doctor` and
   other subcommands return scriptable results. The TUI is a client and should
   not require a Docker socket for service control.

The current `packages/decepticon/decepticon/skills` and workflow catalog remain
the single authoring source until a separate packaging change proves the Rust
server, Python SDK and installed image all load the same assets. Do not keep
two editable copies under `packages/` and `runtime/`.

## Images and installation

| Artifact | Responsibility |
| --- | --- |
| Agent server image | Rust API and execution process, resumer, MCP adapter and stopped migration helper entrypoints |
| Sandbox image | Isolated tools, file daemon, scanner and restricted public-web binary |
| Client delivery | The installed host `decepticon` command; the current TUI image may remain an internal Docker-only delivery detail while the client socket dependency is removed |
| Optional infrastructure images | PostgreSQL, LiteLLM, browser infrastructure, REA, C2 and other activated services with their own lifecycle |

The installer should require only Docker on the host, install one
`decepticon` command, pull the pinned release images, and show the same TUI and
noninteractive CLI behavior regardless of how the client bundle is delivered.
An image tag is not an installation proof: qualify the exact image digest,
launcher binary, Compose file, migration and rollback together.

## Migration order and release evidence

1. Record the current module-to-owner map and lock the API, Work state,
   workflow and extension contracts. Put new Rust code in its owner instead
   of adding another cross-cutting module to the current root crate.
2. Extract pure and unpinned code first. Keep compatibility facades at current
   call sites and run old/new behavior comparisons, including model effects,
   scope denial, event order and persistent readback.
3. For any file included in the Work graph inventory, calculate the new pin
   and test an authentic prior-production paused checkpoint before accepting
   continuation. If equivalent resume cannot be proved, preserve exact-pin
   refusal and qualify a previous-binary export or rollback path. Do not add
   an alias based only on storage readback.
4. Rebuild the server and sandbox images, run their entrypoints in the
   installed topology, and prove a fresh Docker-only install plus a stopped
   v2.2.2 upgrade. Verify source hashes, assistant history, checkpoint
   ancestry, TUI/CLI readback, and full backup/restore on the exact candidate.
5. Cut the RC only after the parity scoreboard and release checks pass on
   that candidate. A directory rename or a green unit suite alone cannot
   qualify the release.

This plan keeps the current `runtime/quantum-agent` path as a compatibility
facade during extraction. The final path move is part of the measured Work pin
transition, not an unreviewed mechanical cleanup.
