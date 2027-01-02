# Architecture

This guide describes the published v3.0.0 OSS runtime and current source
contracts. Installation and source changes are separate; compare the deployed
revision with [CHAGELOG.md](../CHAGELOG.md).
For capability, knowledge, workflow and client ownership, use the
[extension contract](design/extension-contract.md).
The [proposed v3 repository boundaries](design/v3-repository-boundaries.md)
describe the planned Rust consumer layout; this page describes current source.

## Runtime topology

The default OSS deployment is defined by [docker-compose.yml](../docker-compose.yml).
The v3.0.0 release Compose starts the Quantum image on the historically named
`langgraph` service. The public installer downloads the matching release
Compose and published images.

| Component | Network membership | Responsibility |
| --- | --- | --- |
| `langgraph` service | `decepticon-net`, `sandbox-net` | Quantum agent API, workflow execution, checkpoints, event streams |
| `openshell-gateway` | `decepticon-net` | Creates engagement sandboxes and enforces their RoE policy |
| Engagement sandbox | Created by the gateway, outside the Compose networks | Kali tools, terminal sessions and workspace file operations |
| LiteLLM, PostgreSQL | `decepticon-net` | Model routing, credentials, spend and application persistence |
| Engagement Neo4j | `decepticon-net` | Attack graph and the Skillogy catalog, separated by graph schema/provenance |
| Skillogy REST service | `decepticon-net` | Graph-backed skill discovery and retrieval |
| Optional CLI container | `decepticon-net` | Operator interface |
| Optional Sliver and REA workloads | `sandbox-net` | C2 and reversing services |
| Optional BloodHound services | `decepticon-net` | AD analysis; BHCE has a separate Neo4j |

The v3 `langgraph` service runs `decepticon-quantum-server` on port 2024.
Source Compose also declares a build in `containers/quantum-agent.Dockerfile`.
Compose sets
`DECEPTICON_OPENSHELL_ENDPOINT` (`openshell-gateway:8080`) and mounts the
gateway client certificate, so graph tools use the admitted OpenShell backend.
A server run without that endpoint uses a development state backend and
attaches no bash tools. The agent service has no Docker socket mount. The
gateway does, to create sandboxes, and the operator CLI container mounts it for
host-owned service control; those are different trust boundaries.

Network membership is not a blanket guarantee about reachability. The
`langgraph` service also joins `sandbox-net`, where the optional C2 and
reversing services run. Engagement sandboxes are on no Compose network, so they
do not reach Neo4j or those services by Compose DNS name. Assess network paths,
application authentication and privileges separately.

## Agent execution and storage

The Quantum server registers graphs in
[runtime/quantum-agent/src/bin/server.rs](../runtime/quantum-agent/src/bin/server.rs).
The Python [graph_registry.py](../packages/decepticon/decepticon/graph_registry.py)
is the earlier v2 catalog and a separate Python package path. Plugin graphs
register on Quantum only when the plugins bundle is selected and OpenShell
admission is present.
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

Each engagement gets its own OpenShell sandbox built from the
`decepticon-sandbox` image. The sandbox does not mount the host workspace.
See [the OpenShell gateway guide](deploy/openshell-gateway.md).

## Knowledge and tools

Runtime knowledge is authored in
`packages/decepticon/decepticon/skills/**/SKILL.md`. Source Quantum mounts
`DecepticonSkillsMiddleware` and reads that tree in process. It does not call
`maybe_install_skillogy`. The Python package assembler still substitutes
Skillogy for `SkillsMiddleware` unless `DECEPTICON_USE_SKILLOGY=0`. Skillogy
exposes `find_skill`, `load_skill` and `traverse` through REST, and the Compose
Skillogy service uses the same engagement Neo4j service, not a second
Skillogy-only database container. The v3 Compose `langgraph` service does not depend on
Skillogy. See [Skillogy](skillogy.md) for catalog synchronization and role path
restrictions.

[Knowledge graph](knowledge-graph.md) documents the actual research tools and
the optional KG middleware. Tool names in a design proposal do not establish
that those tools are registered on a live role.

On v3 Quantum, bash tools attach only after OpenShell admission. The
Python [tools/bash](../packages/decepticon/decepticon/tools/bash/) and
[sandbox_kernel](../packages/decepticon/decepticon_sandbox/kernel/) path is
not the v3 installed execution path. Files and durable evidence survive
independently of model context summarization.

## Optional capabilities

- The orchestrator receives `ops_start`, `ops_status`, `ops_stop` and
  `ops_cleanup_engagement` only when the host opscontrol socket is available.
  An allowlisted workload name does not establish that a corresponding Compose
  service exists. Inspect the current Compose configuration before selecting one.
- Blue graph `autobot` registers in the Quantum image when
  `DECEPTICON_ENABLE_BLUE=1` and a Blue model name is set. The v3 Compose stack does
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
