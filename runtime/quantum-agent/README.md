# Quantum Agent runtime migration

The `artifact` module contains the document registry, revision transitions,
and workspace publication that mirror the Python search coordinator. Rust
fixtures record actual Python create, commit, rename, reporter edit, and
pinned link results. Create, edit, commit, and `publish_artifacts` write
`/workspace/` snapshots, views, and `plan/artifact-registry.json`. Python
checkpoints are not yet resumable in Rust, and receipt writing remains later
work. The Python search coordinator remains the default artifact writer until
the checkpoint migration passes the v3.0.0 release gates.

Artifact metadata uses insertion order for Python-compatible Markdown bytes,
including nested JSON objects. The crate enables `serde_json/preserve_order`
and `arbitrary_precision` to retain Python's wide metadata integers. Since
these features also change JSON value behavior in other runtime modules, full
runtime and JSON projection regression checks are
required before integrating this module into the live search path.

This crate is the first executable boundary for the ongoing Decepticon OSS Rust
port. `agent` constructs a Quantum
Agent Harness graph with a role prompt, backend, explicit tools and subagents.
The `server` binary registers the `decepticon` assistant on the
Quantum Agent API server, which implements the LangGraph SDK HTTP contract.
The first migration gate is a measured cutover from the Python LangGraph agent
to this Rust graph while preserving CLI, TUI, API, sandbox, and checkpoint
behavior. Tools and client applications can keep their current languages.
After that gate, the codebase can remove unused Python agent paths and redesign
its modules around the Rust runtime. A v3.0.0 release requires those gates to
pass; this crate alone does not meet them.
The Rust server registers the coordinator, both planners and 18 standard
specialists. Coordinator `task()` dispatch uses the same specialist builder as
standalone registration. Selected domain tools and custom middleware are
ported, but this graph does not yet replace the Python runtime.
Live source Compose starts this Quantum server. Published `v2.2.2`
still ships Python LangGraph. Source Compose starting Quantum is not
A5 completion.
`bash_tools` now exposes the four Python Bash tool names through the admitted
OpenShell daemon client. A scoped graph test covers command dispatch,
background registration, completion/status and session kill. The helper is
available for specialist graphs. When `DECEPTICON_OPENSHELL_ENDPOINT` is set,
the Rust server connects through the official SDK and registers the per-run
admitted Bash tools and filesystem backend.
`admitted_bash_tools` resolves the approved binding on each call and retains
each binding's background-job mirror across calls. A graph test confirms that
two run workspaces reach separate daemon clients.

The Rust `validate_workspace_finding` tool uses the same admitted binding for
the registered `finding_verifier` role. Its selector also covers the plugin
`verifier` role, which the server does not register yet. The tool executes
a positive PoC and mandatory negative control in the sandbox, accepts only a
terminal completion marker with exit code zero, and returns the Python JSON
result fields. It rejects a missing or incomplete CVSS 3.1 base vector. The
tool closes its tmux session after command execution. A failed session close or
regex evaluation returns `validated=false` with an error in the result. The
tool skips the baseline and closes the session if the positive command has no
verified terminal completion; the result records `neg_ran=False`. Cancellation
schedules session closure when the tool future is dropped. The
other `vulnresearch` plugin graphs are not registered in the Rust server yet.

`web_search` and `web_fetch` use a different OpenShell sandbox with the
public-web policy and the same sandbox image used for engagement tools. The
image contains the Rust web CLI alongside the engagement tools, while the web
sandbox's separate policy permits public egress only for that CLI. The Rust
host compiles the same public IPv4 HTTP(S) policy
as Python, provisions or verifies a sandbox bound to its policy hash and
workspace, and executes only the fixed sandbox-side Rust web CLI through
SDK argv. The web tools do not resolve an engagement RoE binding. The host
checks the effective policy and loaded acknowledgment before and after each
command and rejects a changed sandbox identity. Private and metadata IPs
remain excluded by the public-web policy and the engine's redirect checks.

`SandboxNotificationMiddleware` uses that mirror in specialist roles with the
`sandbox-notification` slot. Before a model call it polls running jobs,
retries failed log reads, adds completed output to the conversation once,
and writes `background_complete` custom stream events. The server supplies
it only with the admitted OpenShell binding; its current coordinator role
does not declare this slot.
The coordinator now registers `ops_start`, `ops_stop`, `ops_status`, and
`ops_cleanup_engagement` only when the launcher-owned OpsControl Unix socket
accepts a connection. The Rust client uses HTTP over that socket and passes
the run's engagement name from trusted execution context; specialists never
receive these tools. An absent implicit socket leaves the development server
without these tools. An explicitly configured socket, or a present default
socket, stops startup if the server cannot connect to it. The
`opscontrol-notification` slot reports running,
stopped, and unknown transitions on the next model turn without exposing
another engagement's registry entries. Live source Compose starts the
Quantum agent. Published `v2.2.2` still ships Python LangGraph. The
compatibility Quantum overlay combined with the launcher's
OpsControl overlay mounts the socket into the Rust service under the host
UID:GID; this was measured on Linux. Full CLI/TUI checks remain required
before cutover.
`EngagementContextMiddleware` now declares the launcher and benchmark context
channels, hydrates the run's engagement, workspace, language, target and
current authorization into checkpoint state, and checks the optional
`DECEPTICON_RUNTIME_ENGAGEMENT` binding before agent, model and tool work.
It appends the same engagement, direct-scope, benchmark, deconfliction and
language blocks as Python. A checkpoint resume test verifies that a current
launcher revocation replaces historical approval. The local deconfliction
reader accepts only a validated `/workspace` path; native browser startup
and report scope context still need the Rust replacements.

`opplan` models the full objective and fact JSON records and validates
dependency, parent, fact and completion graphs. Its ready-leaf order matches
Python-recorded plans. The coordinator mounts its read, commit, load, fact
and objective-update tools, plus the OPPLAN-guarded `task()` dispatcher.
Workflow middleware pins the selected execution contract. Live persistent-plan
and CLI/TUI resume behavior remain v3 gates.
The `search` module ports the Python search session and receipt checkpoint
records, task-event merge rules, plan review, and objective readiness. The
coordinator registers `SearchCheckpointMiddleware` and the checkpoint-owned
`inspect_artifacts`, `create_artifact`, `edit_artifact`, `commit_artifact`, and
`publish_artifacts` tools for an eligible search session. Mutation writes the
protected registry, then materializes snapshots, views, and
`plan/artifact-registry.json` under `/workspace/`. A storage failure keeps the
new document with `materialized` false so `publish_artifacts` can retry. The
middleware rejects a model turn that combines mutations or combines a mutation
with `task()`. An unmaterialized registry blocks later task dispatch. These
records do not make Python checkpoints resumable in Rust.

`ModelOverrideMiddleware` is mounted in the model-override slot. It accepts
the global `model_override` state/context value or a role entry in
`model_overrides`, cloning the configured proxy model for that call. This
keeps `/model` selection scoped to the run while preserving its key-file
source and request settings. `RunControlsMiddleware` is mounted in the
model-fallback slot. It validates and merges checkpoint state with per-run
context, applies explicit effort to the model call, and tries up to eight
session fallback models after a provider failure. Role profiles also supply
ordered defaults when no per-run model is selected. The alternatives retain
the configured local proxy and key-file source. Graph interrupts, RoE,
approval and other non-provider failures propagate without trying another
model. The summarization slot clones the Harness helper for each model call;
an integer `autocompact` setting supplies its token trigger and 10% keep
budget, with a 256-token floor. Python-recorded merge cases and scripted
graph calls cover fallback and compaction behavior. The Rust model-fallback
slot emits a `runtime_status` custom event before each model attempt, including
the effective route, effort, autocompact setting, approximate context tokens
and any known model context window. It emits `model_fallback_engaged` after
the fallback status so the current CLI retains the fallback attempt number.
Runtime status event-log persistence, summary effort settings, compaction
events and local API/CLI switching still need porting or
end-to-end checks. The `event-log` slot now appends model and tool summaries
to the engagement's `events.jsonl` under a file lock. Its optional Python
basic telemetry and live CLI/TUI flow remain unverified.
The `budget` module ports the Python middleware's USD thresholds, spend-scope
tags, bounded cache, warning events and price-preflight rejection. With a
configured cap, the Rust server now mounts it on coordinator, specialist and
planning graphs. It reads `/model/info` and `/spend/tags` from the same LiteLLM
URL and key file as completions. The active model, per-run override and all
possible fallbacks must have nonzero input and output token prices in the
proxy's current inventory. Missing, wildcard-only or zero-priced routes block
capped model calls; the proxy inventory is refreshed after one minute. A spend
query error skips that turn's cap check, matching the Python middleware. No
cap leaves calls unchanged. Source tests were added for the mock proxy, graph,
and real `ChatOpenAi` request body, but they have not run for this branch;
the current image and live CLI/TUI are not yet measured.
`sandbox::roe` compiles the local RoE machine block into the deterministic
OpenShell network and filesystem policy, including deny-overlap checks and
pinned ports and binaries. Network destinations come only from the RoE. It
hashes the canonical policy and binds the workspace, policy and
operator-approved RoE bytes into the sandbox identity. Twenty-six recorded
Python cases match the Rust output and hash. The optional Rust server path
initializes the trusted host resolver.
The gateway health and API registration were verified with v0.1.11; live
RoE provisioning and admitted file/Bash execution still require validation.
The cases in `fixtures/policy_compiler.jsonl` were recorded from OSS
`6b15092d` using `policy_compiler.py` and `MachineEnforcement.from_dict`;
each record carries its RoE input, environment overrides and Python result.
The records omit the `osint_allowance` section that
[ADR-0020](../../docs/adr/0020-public-web-openshell-boundary.md) removed, with
hashes recomputed to match. The `multiple_ip_scopes` case was added with #2456.
The cases with an address or range were recompiled with the Python compiler for
[ADR-0026](../../docs/adr/0026-pass-address-scopes-through-openshell-unread.md).
`sandbox::policy` converts only the compiled policy's known fields into the
official SDK protobuf and rejects a changed policy hash. Its effective-policy
comparison allows only the supervisor's documented proxy baseline paths;
network, process, landlock and all other policy fields must match exactly.
`sandbox::provision` keeps one sandbox per engagement, named after the
engagement and not the policy. `sandbox::reconcile` creates it once, with the
compiled policy, an engagement label and binding annotations, and afterwards
only writes approved network rules to it, as described in the
[sandbox lifecycle](../../docs/deploy/openshell-gateway.md#engagement-sandbox-lifecycle).
`sandbox::provision` then verifies the effective policy before returning it.
`sandbox::admission`
performs authenticated SDK reads and verifies the
effective policy, loaded ACK, full binding and stable sandbox generation
across a before/after read. Its local admission source attaches to a ready
sandbox, rechecks the operator-owned RoE bytes and live gateway observations
on each operation, and renews only the same binding and runtime generation.
The transport awaits those checks before each session request. Local tests use
synthetic gateway observations; a live OpenShell admission run is still
required before server cutover. `sandbox::local` assembles the trusted
local path: read approved RoE, create or verify the confined sandbox, start the
retained daemon, check its exact readiness identity, attach the live admission
source, then expose a transport that checks admission for every call. The
local resolver holds one binding per engagement, applies one approval at a
time, rechecks the live binding on reuse, and closes the old transport before
the sandbox takes a changed RoE. This still uses the existing Python sandbox
image; replacing that daemon and
registering the per-run binding in the default server remain.
The Rust engagement policy now asks OpenShell v0.1.12 to fail startup if
Landlock cannot enforce the filesystem rules and selects workload UID:GID
1000:1000. Both settings are fixed at sandbox start, so a change to either
is refused for an engagement that already has a sandbox. Admission checks the gateway's
effective policy, loaded acknowledgment, and resolved workload identity.
The sandbox image provides a writable `/workspace` for that nonroot process;
the default Python Compose service keeps its existing root-run behavior.
`sandbox::backend` adapts that admitted binding to the Harness
`SandboxTransport` so the same verified OpenShell session can back its remote
filesystem tools. `admitted_engagement_backend` resolves the approved binding
from each run's workspace state and applies Decepticon's virtual workspace
scope; Plan mode requires its separate pre-approval backend. Without an
OpenShell endpoint, the development server retains its state backend behind
the per-run virtual workspace mapping. It stores files under a distinct
checkpoint namespace derived from the validated `workspace_path`. This keeps
`/workspace/a` and `/workspace/a/b` separate while both runs see virtual
`/workspace/plan/...` paths. The development API trusts the caller's claimed
`workspace_path`; it does not authenticate work ownership. The server refuses
to bind a non-loopback address without authentication: set
`DECEPTICON_QUANTUM_API_TOKEN` (or `DECEPTICON_QUANTUM_API_TOKEN_FILE`) and
send it as `x-api-key` (LangGraph SDK convention) or `Authorization: Bearer`.
Internal clients send this installation token only to loopback and the Compose
`langgraph` service. A bridge deliberately pointed at another API origin must
use `DECEPTICON_QUANTUM_REMOTE_API_TOKEN` for that remote server. Authenticated
clients reject HTTP redirects so the credential stays on its selected origin.
`DECEPTICON_QUANTUM_ALLOW_UNAUTHENTICATED=1` restores the old unauthenticated
behaviour only for a trusted local development process. Browser origins are
not accepted by default; opt in explicitly with `CORS_ALLOW_ORIGINS` or
`QUANTUM_AGENT_HTTP.http.cors`. Existing development
checkpoints with unscoped `/workspace/plan/...` file keys are retained but are
not silently assigned to a nested run workspace. There is no automatic
migration for these development files. An operator must verify ownership and
move any needed content into the intended run workspace explicitly. Tools use
virtual `/workspace/...` paths, including when the run workspace is nested.
A path prefixed with the run's `workspace_path` is treated as a virtual path
in this development mode, not as an alias for the internal checkpoint key.
The engagement backend also scopes binary uploads and rejects batches that
would replace operator-owned RoE or approval files.
The Rust builder now reads `slot_contract.json`, recorded from the current
`decepticon_core.contracts.slots`, and places implemented middleware in the
Python role's canonical order. Unsupported slots are still missing from the
Rust stack. Unknown roles require a future explicit plugin slot contract and
currently fail construction.
The engagement backend now awaits its per-run resolver. A trusted host can
provision and verify an OpenShell binding for a run before any filesystem
operation uses that run's backend; the default server does not yet supply
that resolver.
The RoE time-window slot now checks before the agent starts and before each
model call. It pauses a checkpointed graph for resume or ends a graph without
a checkpointer. The Rust `time_window_resume` binary uses the pinned Quantum
SDK to list interrupted threads and resume only due time-window pauses, with
one-shot, list and watch modes. Four selection tests pass. Live one-shot and
watch runs against the Rust API resumed due RoE pauses and saved assistant
responses and checkpoints. A second one-shot pass selected no work. Docker
sidecar replacement remains to be verified.
The generic dangling-tool-call repair slot uses Harness's
`PatchToolCallsMiddleware` and runs in Python's role order.
The skill slot now reads the packaged local skill tree through Harness's
filesystem backend, loads metadata into graph state, renders Decepticon's
grouped catalog with MITRE tags and trigger text, and adds full-body
`load_skill` lookup by path or slug. Role sources come from
`skill_sources.json`; Docker copies the package tree to `/app/skills`.
Local runs use the checked-out package tree unless
`DECEPTICON_SKILLS_ROOT` is set. Dynamic external plugin sources and asset
mounts still need a Rust extension contract.
The untrusted-output slot now wraps selected tool results with provenance and
heuristic risk, defangs chat-template literals, and adds the model policy
block. The pattern and tool-name inventories were recorded from Python. The
separate prompt-injection shield now wraps other tool results, flags its 13
recorded patterns and emits a custom stream event. The role builder disables
its optional policy block because the primary slot already adds one. Its
detector matches 15 Python-recorded cases. Skill-loader names currently use
Python's documented fallback set; live registry trust resolution remains pending.
The opt-in HITL approval slot now matches the Python high-impact rules and
uses `<workspace>/approvals/{requests,decisions}.jsonl`. It polls decisions
asynchronously, denies high-impact calls on timeout,
and supports operator redirects. The engagement filesystem reserves
`approvals/` for operator writes. An end-to-end operator UI and sandbox
access check is still needed before this gate can protect a live engagement.
After the step-budget integration, a local server process answered `/ok` and
`/assistants/search` with the `decepticon` graph using a disposable model key.
With the Quantum API's Postgres feature enabled, a separate local test stored
a thread and message checkpoint through the HTTP API, restarted the Rust
server, and read back the same thread, message and checkpoint ID. The test
used disposable Postgres and Redis containers and made no model request. A
second local test retained a completed error-run record across a restart. A
localhost mock then completed a real API run, retained its response and
checkpoint after restart, continued the thread and emitted SSE message events;
an RoE time-window interrupt also resumed after a restart. These are local
development results. Live source Compose starts the Quantum server.
Published `v2.2.2` still ships Python LangGraph.

The local server needs `DECEPTICON_QUANTUM_MODEL_BASE_URL` and a nonempty
`DECEPTICON_QUANTUM_MODEL_KEY_FILE`. Set `DECEPTICON_QUANTUM_MODEL` to use one
explicit model for every role. In `litellm` route mode, even that explicit
model must appear in the proxy's authenticated `/v1/models` list. Direct mode
uses an explicit model without proxy inventory. For Python-compatible role defaults, leave that
variable unset, point the base URL at a LiteLLM proxy with its model aliases
registered, and set `DECEPTICON_QUANTUM_MODEL_ROUTE_MODE=litellm`. The shared
model route requires HTTPS for remote endpoints. Numeric loopback HTTP is
allowed for local models, and `http://litellm:4000/v1` is allowed only in
LiteLLM mode for the bundled private Compose service. Other remote HTTP
endpoints are rejected before the model key is read.
The Rust
server then reads the proxy's authenticated model list and selects registered
aliases using `DECEPTICON_MODEL_PROFILE` (`eco`, `max`, or `test`),
`DECEPTICON_AUTH_PRIORITY`, and
`DECEPTICON_MODEL_<ROLE>` overrides. It selects per-role primary models,
ordered fallbacks, and temperatures from `role_model_catalog.json`. The
model request also applies the Python factory's output-token policy to each
selected route: a positive `DECEPTICON_LLM_MAX_TOKENS` wins, then an explicit
caller cap, then the reviewed route default. Local and custom providers omit
the cap when neither override is set. The policy is recalculated for each
primary, per-run override, and fallback. On the current Chat Completions
transport, Z.AI routes send `max_tokens` and other routes send
`max_completion_tokens`. The active proxy must accept the selected route and
its request fields. Rust unit and loopback request tests pass; live provider
output remains unmeasured. The Python factory's Responses API behavior for
prefixed GPT-6 routes is a separate parity gap. The proxy must have
corresponding routes and credentials; this Rust server does
not configure LiteLLM or implement direct provider OAuth. Missing registered
routes fail startup instead of selecting unconfigured provider aliases.
An explicit per-run model override does not inherit an unrelated role's
default fallback chain. A per-run `run_controls.fallback_models` setting can
still supply its own chain.
It builds the coordinator prompt from the bundled OSS Markdown and shared
fragments, including the current UTC date, `DECEPTICON_LANGUAGE`, and the
selected model's Claude compatibility transform. Set
`DECEPTICON_QUANTUM_PROMPT_FILE` only to replace the complete prompt during
development. The server fails startup when a required model setting or an
explicit prompt file is unavailable. Without `DATABASE_URI`, the API keeps
its thread records, checkpoints and store in memory. The `postgres` feature
is compiled in; set `DATABASE_URI` and `REDIS_URI` to use the upstream
Postgres records, checkpointer and store with Redis cross-instance messages.
Live source Compose starts the Quantum server. Published `v2.2.2` still
runs the Python server. Existing Python checkpoints have not been
migrated. Source Compose starting Quantum is not A5 completion.
Set `DECEPTICON_OPENSHELL_ENDPOINT` to the local gateway host and port, such as
`openshell-gateway:8080` (compose service DNS) or `127.0.0.1:8080` (the
gateway's loopback-published host port), to opt into the admitted OpenShell file and Bash
tools. A bare `host:port` means `https://`, and `DECEPTICON_OPENSHELL_TLS_DIR`
must then name a directory holding `ca.crt`, `tls.crt` and `tls.key` for the
gateway's mTLS. Compose sets both. A full `http://` URL is still accepted for a
plaintext gateway you run yourself; the shipped gateway refuses it. It uses
`DECEPTICON_OPENSHELL_WORKSPACE` (default `default`), optional
`DECEPTICON_OPENSHELL_IMAGE`, and the same RoE policy environment options as
the Python host. An invalid or unavailable configured gateway stops startup.
Public `web_search` and `web_fetch` use the released sandbox image for a
direct server run, or `DECEPTICON_OPENSHELL_IMAGE` if it is set. The released
Compose stack sets `DECEPTICON_PUBLIC_WEB_IMAGE` to the same versioned sandbox
image used by the engagement tools. Set a different image only when supplying
a compatible web CLI.
The web sandbox name and binding include that image reference. Rebuilding the
mutable `:local` tag requires deleting existing `dcptw-*` sandboxes so
the next request starts from the new image bytes.
The SDK must also report a healthy gateway before the graph is registered.
The server reads `DECEPTICON_RECURSION_LIMIT` with the Python coordinator's
default of 2000 and floor of 25, adds a Harness step-budget wrapper, and sets
the Quantum API default graph recursion cap to the budget plus 50 steps.
The wrapper also reads the graph task's `step` and `stop` counters. At 50 or
fewer remaining supersteps, it clears the model's tool list and asks for a
final answer, even if the per-turn message budget has not been reached.
Run-level overrides and checkpoint resume still need parity validation.

The runtime uses Quantum Agent 0.0.5 from the immutable Git commit recorded
in `assets/work_quantum_api_contract.json`.
It calls the Harness agent constructor with Decepticon's explicit tools and
middleware, rather than the preassembled preset. Exact versions and Git source
are declared in `Cargo.toml` and resolved in `Cargo.lock`.
Rust 1.100 or newer is required.

## Legacy checkpoint preflight

Before treating published installs as switched, run the read-only Rust
inventory against both local APIs while no runs are active. Live source
Compose starts the Quantum agent API on port 2024. Published `v2.2.2`
still starts the Python agent API on port 2024. A separate Rust
development API can still publish on host port 2025.

```sh
cargo run --locked --manifest-path runtime/quantum-agent/Cargo.toml \
  --bin legacy_checkpoint_audit -- \
  http://127.0.0.1:2024 http://127.0.0.1:2025
```

The command pages through the legacy `/threads/search` route, reads each
thread's state, rechecks its update timestamp, and compares its state key names with the Quantum
`decepticon` assistant schema. It prints counts for completed, empty,
pending, busy, error and malformed threads, plus unsupported key names and
their counts. The Quantum target must be a loopback IP origin. The audit sends
the installation API token only to that target and never to the legacy source;
neither client follows HTTP redirects. It never prints checkpoint values, messages, metadata, API
addresses, or thread IDs. It does not modify either service or decode `.pckl`
files. The report's `migration_supported` field remains `false`: an idle
thread with matching key names is still not proven safe to resume in Rust.
An API error, changed thread, mismatched requested and returned thread ID,
or duplicate thread UUID ends the audit without a partial report. The audit
also rechecks the Quantum assistant ID and full state schema before reporting,
including changes that retain the same state key names. Pagination has no
snapshot guarantee, so a thread deleted or inserted while the audit runs can
still be missed; stop runs and avoid thread changes during the inventory.
Keep the Python checkpoint volume and host workspaces intact for rollback.

The separate desktop WorkStore SQLite index checks the upgraded schema and
saved intake records before committing a migration. If those checks fail,
startup refuses the inconsistent index without committing the schema change.
The `v3_` cases in `tests/work_store.rs` exercise that failure and reopen a
separate offline SQLite snapshot to check saved chat and unsent draft recovery.
The [Linux rollback rehearsal](../../docs/verification/work-store-sqlite-rollback-20261218.md)
also reopened a restored schema v3 snapshot with the previous executable and
verified what happened to writes made after the snapshot.

## Read-only Rust local session metadata

The opt-in `quantum_local` binary can read one scoped page from the existing
Quantum API without starting a run:

```sh
quantum_local --api-url http://127.0.0.1:2025 sessions \
  --engagement local-review --workspace-path /workspace --limit 20 --offset 0
```

The command checks the Rust protocol response first, then sends a bounded
`POST /threads/search` query. It prints only thread ID, assistant ID and
update time, labels them unverified server metadata, and rejects a mismatched
engagement, workspace or legacy row. `nextOffset` is a hint for another bounded request,
not a stable snapshot cursor. The existing protocol metadata does not
advertise this standard Quantum API route as an operator capability. The CLI
does not identify the service process, verify workspace ownership, read a
transcript or grant resume/control. See [design](../../docs/design/quantum-local-sessions.md).

To inspect one thread from that page without reading its checkpoint or private
metadata, provide its canonical ID and the same engagement and workspace:

```sh
quantum_local --api-url http://127.0.0.1:2025 session \
  --engagement local-review --workspace-path /workspace \
  --thread-id c7d9c82f-8e31-447f-834e-f014bb13f0c0
```

The command returns the thread status and update time after checking the
returned ID and scope. This server metadata does not identify an active run
or grant control. See [single-session design](../../docs/design/quantum-local-session-status.md).

## Local Docker integration

Live source `docker-compose.yml` builds `containers/quantum-agent.Dockerfile`
as the default `langgraph` service on port 2024. That service uses
`ghcr.io/bittersecurity/decepticon-quantum-agent` and execs
`decepticon-quantum-server`. Service `time-window-resumer` uses the same
Quantum image. The launcher waits for the `/ok` healthcheck. The CLI uses
LangGraph SDK thread and run routes. `DATABASE_URI` points at database
`decepticon_quantum` on the shared Postgres instance.

Published `v2.2.2` still ships Python LangGraph. That release Compose uses
`ghcr.io/bittersecurity/decepticon-langgraph` and runs `langgraph dev`.
The public installer downloads the latest release Compose. Source Compose
starting Quantum is not A5 completion.

`containers/quantum-agent.Dockerfile` is a multi-stage image that fetches
locked public Quantum crates and includes the server, the Rust time-window
resumer, and `decepticon-mcp`. BuildKit retains its Cargo registry, Git
checkout, and release target between rebuilds. Those three binaries leave
the builder stage. `docker-compose.quantum.yml` is a compatibility overlay.
Default Compose now starts the same production process. The overlay still
overrides UID, networks, and the preview command used by older preview
workflows. It retains the `langgraph` service name used by the existing CLI
and OpsControl mount. The overlay requires an existing `.env` with a working
LiteLLM provider and the host UID/GID. It selects role profiles from the
proxy's registered aliases unless `DECEPTICON_QUANTUM_MODEL` explicitly
selects one registered alias for every role. Compose mounts
`LITELLM_MASTER_KEY` as a read-only file secret. The Rust server passes its
path to the real `ChatOpenAi` model. It rejects an unreadable key or mounted
OpsControl socket at startup. See
[`docs/verification/rust-quantum-compose-preview-20261206.md`](../../docs/verification/rust-quantum-compose-preview-20261206.md)
for the earlier local preview command and measured limits. Default Compose
now sets `DATABASE_URI` to host `postgres` and database `decepticon_quantum`
on the shared Postgres instance. Service `quantum-db-init` creates that
database when it is missing. LiteLLM keeps database `litellm`. Default
Compose disables cross-instance clustering for one local server and limits
the pool to 10 connections. Checkpoint persistence across restart was
measured with the current-source Rust image and a real LiteLLM route. The
Compose stack also forwards the existing Neo4j connection and waits for its
health before exposing the Rust KG tools.

The default Compose sandbox service still uses `decepticon-sandbox` and
starts `python3 -m decepticon_sandbox.server`. The Skillogy service still
uses the Python Skillogy image. Source Compose `langgraph` does not depend
on Skillogy. `GET /dc/v1` still reports `default_path: false`. Quantum
bundle toggle remains unsupported. Python checkpoints are not yet
resumable in Rust.

Switch the Compose service only after the domain tools,
middleware, and API flow pass parity checks. At that point remove the Python
LangGraph image, its runtime-only dependencies, and obsolete Compose settings
in the same change, keeping the user workspace and checkpoint migration safe.

## Existing Python runtime boundaries

- `agents/standard/decepticon.py` builds the coordinator with LangChain
  `create_agent`, Deep Agents `CompiledSubAgent`, Decepticon middleware and
  callbacks. Other standard and plugin role factories follow the same pattern.
- `agents/build.py` and `agents/middleware_slots.py` select per-role middleware,
  tools and plugin overrides. The Rust runtime must preserve their ordering,
  override behavior, and extension contract.
- `middleware/` contains Decepticon-specific engagement, workflow pinning,
  OPPLAN, approvals, model switching, streaming, and filesystem behavior. The
  Harness ports generic Deep Agents behavior, not these policies.
- `core/subagent_streaming.py` relies on LangGraph stream writers and state
  forwarding. Quantum Agent streams and checkpoints need equivalent client
  events and resume semantics.
- The CLI, MCP server, launcher, clients, and deployment use LangGraph SDK or
  LangGraph Platform endpoints. Their wire protocol and persistence contract
  must be replaced or faithfully served before Python can be removed.
- The default Python sandbox provider is OpenShell, selected in
  `backends/providers.py`; its `OpenShellSandbox` uses an admitted session
  bridge to the sandbox daemon. The former Rust HTTP-only tmux prototype was
  removed because it did not implement that active execution path. The Rust
  `sandbox` module uses the admitted SDK bridge transport on the pinned
  official v0.1.12 SDK. `sandbox::client` maps execute, binary file
  transfer, tmux, background jobs and session logs onto that transport and
  keeps a workspace-scoped job mirror. Trusted local admission and the Harness
  filesystem adapter are implemented. Gateway health and assistant registration
  were verified locally; live admitted workload execution, Rust daemon
  replacement and default Compose registration remain.
- `src/filesystem.rs` wraps Harness filesystem middleware and removes its
  generic `execute` and recursive `delete` tools, matching the Python tool
  selection. Engagement path scoping and the OpenShell-backed filesystem adapter
  are implemented; live workload verification remains.
- `src/workspace.rs` ports engagement path validation and virtual/real path
  mapping, including Plan-only paths and the read-only RoE file.
- `src/engagement_backend.rs` maps Harness file operations through that scope
  using the run's `workspace_path` (state before config), masks returned paths,
  and can select a different backend for each run without shared mutation. It
  uses the pinned Harness `BackendCx.state` addition and an admitted OpenShell
  file transport.
- `src/engagement.rs` declares the launcher and benchmark state channels,
  hydrates trusted run context, refreshes approval on resume, and checks a
  launcher-bound engagement before agent, model and tool calls.
- `src/evidence_chain.rs` ports the deterministic SHA-256/HMAC primitives from
  Python's evidence chain. `src/evidence.rs` appends and checks the existing
  JSONL manifest format, including drift, missing files and broken links.
  Python-derived hash/HMAC cases and local file tests pass. A scripted
  Harness graph invokes both tools and verifies the resulting manifest.
  Specialist graphs are registered; Asciicast export and the full HTTP/desktop
  flow remain open.
- `src/step_budget.rs` ports the Python coordinator's per-turn warning and
  final-answer tool cutoff. It uses the latest human message as the turn
  boundary so checkpointed earlier turns do not consume the new budget.
  A separate graph-superstep reserve requests a final answer with 50 or fewer
  supersteps remaining; a small Harness graph test exercises the transition
  from tool calls to a final answer.
  Harness omits `tool_choice` on a model request with no bound tools; the
  observable final-answer cutoff is preserved by clearing that tool list.
- `role_roster.json` and `src/roles.rs` preserve the 23 registered built-in
  subagent descriptions, parent/bundle filters and priority ordering. The
  server constructs the 18 standard specialists from this roster.
- Harness `task()` invokes compiled specialists after OPPLAN admission checks.
  Delegated runs emit Decepticon `subagent_*` custom events and append capped
  transcripts to the coordinator checkpoint. Error and cancellation events,
  reconnect behavior and desktop client rendering remain open.

## Migration acceptance

1. Port every production agent factory and Decepticon middleware/tool path to
   the Rust runtime, including plugin extension behavior and role prompts.
2. Preserve thread state, checkpoint resume, interrupt/approval, subagent
   events, model selection, and sandbox isolation in executable parity tests.
3. Run the real desktop CLI and affected API flow against the Rust service,
   then remove Python LangGraph/Deep Agents runtime dependencies and container.
4. Keep the public Quantum crate versions current and verify a clean build
   for each dependency upgrade.

Run the current boundary test with
`cargo +1.100 test --manifest-path runtime/quantum-agent/Cargo.toml`.
