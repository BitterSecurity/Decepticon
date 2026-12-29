# Architecture

This guide describes source at remote main `0fc3de26`. Installation and releases
are separate; compare the deployed revision with [CHAGELOG.md](../CHAGELOG.md).
For capability, knowledge, workflow and client ownership, use the
[extension contract](design/extension-contract.md).
The [proposed v3 repository boundaries](design/v3-repository-boundaries.md)
describe the planned Rust consumer layout; this page describes current source.

## Runtime topology

The default OSS deployment is defined by [docker-compose.yml](../docker-compose.yml).
Live source Compose starts the Quantum image on the historical `langgraph`
service. Published `v2.2.2` still uses Python LangGraph. The public installer
downloads that release Compose.

| Component | Network membership | Responsibility |
| --- | --- | --- |
| `langgraph` service | `decepticon-net`, `sandbox-net` | Quantum agent API, workflow execution, checkpoints, event streams |
| Kali sandbox | `sandbox-net` | HTTP daemon, terminal sessions, tools and workspace file operations |
| LiteLLM, PostgreSQL | `decepticon-net` | Model routing, credentials, spend and application persistence |
| Engagement Neo4j | Both networks | Attack graph and the Skillogy catalog, separated by graph schema/provenance |
| Skillogy REST service | `decepticon-net` | Graph-backed skill discovery and retrieval |
| Optional CLI container | `decepticon-net` | Operator interface |
| Optional Sliver and REA workloads | `sandbox-net` | C2 and reversing services |
| Optional BloodHound services | `decepticon-net` | AD analysis; BHCE has a separate Neo4j |

Source Compose builds `containers/quantum-agent.Dockerfile` and execs
`decepticon-quantum-server` on port 2024. The Quantum process reads
`DECEPTICON_OPENSHELL_ENDPOINT`. It does not read `SANDBOX_URL`. When that
endpoint is set, graph tools use the admitted OpenShell backend. When it is
empty, the server uses a development state backend and attaches no bash tools.
`decepticon start` prepares the OpenShell gateway and sets the endpoint to
`openshell-gateway:8080`. Compose still sets `SANDBOX_URL=http://sandbox:9999`
on the `langgraph` service. The agent service has no Docker socket
mount. The operator CLI container does mount the host Docker socket for
host-owned service control; that is a different trust boundary.

Network membership is not a blanket guarantee that every management endpoint is
unreachable from the sandbox: the `langgraph` service and engagement Neo4j also
join `sandbox-net`. Loopback host port publication does not change
container-to-container reachability. Assess network paths, application
authentication and privileges separately. The sandbox has no direct membership
in `decepticon-net`.

## Agent execution and storage

Source Quantum registers graphs in
[runtime/quantum-agent/src/bin/server.rs](../runtime/quantum-agent/src/bin/server.rs).
The Python [graph_registry.py](../packages/decepticon/decepticon/graph_registry.py)
remains the published `v2.2.2` catalog. Plugin graphs register on Quantum only
when the plugins bundle is selected and OpenShell admission is present.
The trusted client selects scope, engagement/workspace binding and execution
workflow. The runtime pins the workflow source/version/hash to the thread.
Plan is optional; approved Red execution can start without its document bundle.
The execution orchestrator owns OPPLAN and dispatches specialists according to
its versioned dependency graph, evidence and selected workflow.

Source Quantum scopes file tools through `EngagementBackend`. When
`DECEPTICON_OPENSHELL_ENDPOINT` is set, that backend uses the admitted OpenShell
sandbox. When the endpoint is empty, Quantum uses a development state backend.
The installed launcher binds the selected host engagement directory at
`/workspace`; a raw development Compose stack can instead mount the workspace
tree. Run state and path mapping must agree with the physical mount. A new
graph thread alone does not rebind it.
See [artifact ownership](agent-file-mapping.md) and
[file conventions](agent-file-conventions.md).

The default Compose sandbox is shared within a stack. Rebinding the workspace
does not isolate process namespaces, `/tmp`, tmux history or shared service state.
[Sandbox isolation](security/sandbox-isolation.md) distinguishes existing limits
from proposed per-engagement containers.

## Knowledge and tools

Runtime knowledge is authored in
`packages/decepticon/decepticon/skills/**/SKILL.md`. Source Quantum mounts
`DecepticonSkillsMiddleware` and reads that tree in process. It does not call
`maybe_install_skillogy`. The Python package assembler still substitutes
Skillogy for `SkillsMiddleware` unless `DECEPTICON_USE_SKILLOGY=0`. Skillogy
exposes `find_skill`, `load_skill` and `traverse` through REST, and the Compose
Skillogy service uses the same engagement Neo4j service, not a second
Skillogy-only database container. Source Compose `langgraph` does not depend on
Skillogy. See [Skillogy](skillogy.md) for catalog synchronization and role path
restrictions.

[Knowledge graph](knowledge-graph.md) documents the actual research tools and
the optional KG middleware. Tool names in a design proposal do not establish
that those tools are registered on a live role.

On source Quantum, bash tools attach only after OpenShell admission. The
Python [tools/bash](../packages/decepticon/decepticon/tools/bash/) and
[sandbox_kernel](../packages/decepticon/decepticon_sandbox/kernel/) path remains
on published `v2.2.2`. Files and durable evidence survive independently of
model context summarization.

## Optional capabilities

- The orchestrator receives `ops_start`, `ops_status`, `ops_stop` and
  `ops_cleanup_engagement` only when the host opscontrol socket is available.
  An allowlisted workload name does not establish that a corresponding Compose
  service exists. Inspect the current Compose configuration before selecting one.
- Blue graph `autobot` registers in the Quantum image when
  `DECEPTICON_ENABLE_BLUE=1` and a Blue model name is set. Source Compose does
  not install `bs-autobot`. `/mode blue` selects `autobot`. The local sensor
  stack stays with AutoBot. See [Blue Cell](features/blue-cell.md).
- `decepticon start` prepares the OpenShell gateway and sets
  `DECEPTICON_OPENSHELL_ENDPOINT`. A raw Compose start with an empty endpoint
  does not admit OpenShell tools. See
  [OpenShell gateway](deploy/openshell-gateway.md).

## Security controls and diagnostics

The enforced machine-readable RoE refuses gated calls when its configuration is
missing; obsolete audit/warn mode values no longer choose a permissive path.
Egress provisioning is a separate best-effort mechanism; inspect applied policy
and failures instead of assuming a parser refusal proves network confinement.
See [RoE enforcement](security/roe-machine-enforcement.md),
[security controls](security/security-controls.md) and the
[threat model](security/decepticon-threat-model.md).

Use `decepticon status --json`, `decepticon doctor --json`, and
`decepticon kg-health` for service, installation and graph diagnostics.
`kg-health` prints JSON with `ok`, `quantum`, and `kg`. Each probe has `ok` and
`detail`. Exit 0 means both probes passed. The command does not measure graph
disk size or index health. See [CLI reference](cli-reference.md).
