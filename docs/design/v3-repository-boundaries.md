# Proposed v3 repository boundaries

Status: proposed, 2026-12-29. This describes a target layout, not the current
source tree or a completed runtime cutover. The v3 parity and upgrade gates in
[`v3-parity.md`](../v3-parity.md), #2034 and #2044 still decide release readiness.

## Naming and ownership

Use the domain for the package and the responsibility for each module.
For example, `crates/skillogy/src/snapshot/` groups original preservation.
Its `git` and `postgres` modules own their respective I/O, while `manifest`
validates the inventory without opening files or connecting to a database.
Keep storage details out of the CLI. Keep the public command and previously
applied migration names stable when changing a source path.

## Current placement

| Path | Current owner |
| --- | --- |
| `packages/decepticon` | Published Python LangGraph product, skills and workflow documents, and legacy tool code |
| `packages/decepticon-core`, `packages/decepticon-sdk` | Python contracts and plugin author SDK |
| `crates/agent` | One large, independently locked Decepticon Rust crate: graphs, Work state, adapters, API handlers and multiple binaries; consumes pinned external QuantumAgent crates. The source moved from `runtime/quantum-agent` in an interim stage; workspace consolidation and internal extraction remain separate. |
| `crates/backup` | Offline workspace and PostgreSQL backup binaries using the root lockfile |
| `crates/skillogy` | Offline snapshots of committed SKILL.md originals in PostgreSQL |
| `migrations/python-checkpoint` | Independent stopped v2.2.2 to Quantum converter and receipt verifier |
| `sandbox/tools/web`, `sandbox/tools/scanner` | Sandbox-side Rust tools |
| `clients/launcher`, `clients/tui` | Go host launcher and TypeScript TUI. The desktop app is maintained privately. |
| `containers`, `docker-compose*.yml` | Image builds and service topology |

Within `crates/agent`, `src/models/` groups the role catalog, authenticated
route inventory, route validation and provenance source. `src/lib.rs` still
exports their previous Rust module paths. The output-token policy and Quantum
model-call middleware remain separate until their ownership is qualified.
This source grouping adds no public package or model catalog copy.

The source Compose already selects the Rust server for its historical
`langgraph` service. Published v2.2.2 still selects Python LangGraph. Neither
fact turns the Decepticon runtime into a fork of QuantumAgent: its Cargo files
pin QuantumAgent as an external framework dependency. The remaining structure
problem is that Decepticon-specific Rust responsibilities share one crate and
their ownership is difficult to enforce.

## Proposed target layout

```text
Cargo.toml                       # virtual Cargo workspace for product Rust crates
Cargo.lock
crates/
  backup/                        # offline backup and restore binaries
  skillogy/                      # skill knowledge and source preservation
    src/snapshot/                # preserve and compare committed SKILL.md files
  agent/                         # Decepticon agent package; depends on QuantumAgent
    Cargo.toml
    src/
      lib.rs
      work/                      # state, evidence, workflow and pin contracts
      execution/                 # graph composition, roles, dispatch and resume
      policy/                    # scope and authorization
      tool_output/               # tool-result quarantine and injection detection
      storage/                   # storage-facing interfaces and implementations
      api/                       # Axum routes and protocol
      adapters/                  # external framework and service bindings
      bin/                       # thin server, resumer and MCP entrypoints
    tests/
migrations/
  document-archive/              # numbered SQL migrations
  python-checkpoint/             # offline converter with an independent lockfile
sandbox/
  tools/
    web/                         # restricted public-web program
    scanner/                     # scanner program
clients/
  launcher/                      # host command, installer state and Docker control
  tui/                           # interactive client
packages/
  decepticon*/                   # existing Python product, sandbox and SDK
containers/                      # image definitions, not product logic
```

Cargo requires a manifest for each package and supports a virtual workspace
with members at arbitrary relative paths. Its reference calls a flat `crates/*`
layout common, but does not require a `runtime/` directory or dictate where
sandbox programs live. The layout above is our repository decision, not a
Cargo standard: `crates/` groups product Rust code, `sandbox/` groups new Rust
tools installed into the sandbox image, and `migrations/` owns **all historical
data converters**. Existing Python source, including
`packages/decepticon/decepticon_sandbox`, stays under `packages/` for import and
distribution compatibility. See the
[Cargo workspace](https://doc.rust-lang.org/cargo/reference/workspaces.html)
and [package layout](https://doc.rust-lang.org/cargo/guide/project-layout.html)
references (checked 2026-12-29). The separate migration lock preserves its
current dependency and Work-pin isolation. The Rust tools may keep their
current independent manifests and locks until a measured build change
qualifies consolidation. Moving them into a common directory does not imply
separate release images: both ship in the single sandbox image.

The `sandbox/` directory is a source ownership boundary for Rust programs
executed inside the restricted sandbox, not a Cargo or Docker requirement.
The agent server calls these programs through admitted OpenShell operations;
it must not link their fetch or source-scanning implementation as in-process
server tools. Grouping them makes the different build context, permissions and
image tests visible to contributors. The existing Python sandbox package stays
at `packages/decepticon/decepticon_sandbox` to preserve its import and release
contract. A folder move alone does not improve isolation; the image, sandbox
instance and OpenShell policy establish the execution boundary.

Do not create a crate for every module or tool. Start with modules inside
`agent`; split a crate only when a stable public contract, independent test or
build boundary justifies it. Keep QuantumAgent as a pinned external dependency,
not vendored code. If an independently reusable API contract later emerges,
`crates/api` is a possible peer package. `crates/runtime` is technically valid,
but "runtime" describes both processes and environments here and obscures the
actual agent responsibility. `crates/agent` is the clearer initial package.

## Dependency rules

`tool_output` is separate from pure `policy`: it uses Quantum Harness
middleware to classify and quarantine tool results and may write a local audit
record. It does not grant scope, approval or tool authority.

1. `work` and `policy` own state contracts and authorization rules. Pure code
   there must not depend on HTTP, Docker, SQL or a model client. Existing
   QuantumAgent types are translated at a boundary where feasible; do not
   break a pinned Work graph merely to purify a module.
2. `execution` owns Decepticon role and workflow behavior. It uses pinned
   QuantumAgent graph, checkpoint and harness APIs through `adapters` where a
   Decepticon boundary adds value. Untrusted model content cannot choose a
   workflow pin or scope.
3. `storage` and `adapters` own persistence and external effects. OpenShell
   admission and sandbox operations retain their RoE and Work ownership
   checks. Database credentials do not stand in for the installation signing
   key. Do not make an interface for every single use call.
4. `api` exposes the versioned HTTP contract with Axum and delegates to
   execution. The server binary wires the API and dependencies rather than
   becoming a second place for graph behavior.
5. Clients call the server contract. The host launcher owns installation,
   Docker lifecycle and noninteractive commands. `decepticon` without a
   subcommand starts the TUI from `clients/tui`; `decepticon status`, `migrate`,
   `doctor` and other subcommands return scriptable results. The TUI is a
   client and should not require a Docker socket for service control. The
   `clients/cli` to `clients/tui` path change is qualified separately from
   the Work graph transition.

## Contributor extension boundary

The Python SDK's entry-point plugins do not automatically work in the Rust
server. Today the Rust bundle selector is fixed; this layout alone does not
claim a third-party agent loader. Define a versioned extension manifest with
namespaced ID, compatibility range, declared capabilities, configuration
schema and immutable source pin. The trusted server registers agents and
workflows; model text and sandbox output never gain registration authority.

Start with documented build-time registration of custom Rust agent packages
against an explicit API, plus declarative skills and workflows loaded from
approved roots. If independently deployed third-party agents become a
requirement, specify a separate process protocol, lifecycle and permission
contract before adding runtime discovery. Test conflict refusal, denied scope,
pin-preserving resume and a real contributor example. Avoid native Rust
dynamic-library loading as an assumed stable plugin interface. Preserve the
[extension contract](extension-contract.md) while replacing Python-specific
mechanisms with qualified Rust equivalents.

Keep core names based on responsibilities (`work`, `policy`, `execution`,
`storage`, `api`), and use implementation names (`quantum_agent`, `postgres`,
`openshell`) in adapters. Follow Rust's
[API naming guidelines](https://rust-lang.github.io/api-guidelines/naming.html)
for identifiers. Version or framework names belong in compatibility adapters
and individual converters, not in general module and variable names.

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

The offline converter now lives in `migrations/python-checkpoint`. Its
package name, lockfile, installed binary and receipt format stay unchanged.
See [Rust development builds](../development/rust-builds.md) for the manifest
path relative to the build wrapper. The product runtime remains under
`crates/agent`. Further moves require separate compatibility checks.
