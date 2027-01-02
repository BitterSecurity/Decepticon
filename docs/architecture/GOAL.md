# Product goal: Rust backend and Quantum Agent runtime migration

Status: in progress — top-level product implementation goal.

See the [repository layout proposal](repository-layout/README.md) for package ownership,
user data compatibility and evidence required before moving source files.

The architecture, stages, data migration, switch gate, and desktop product that
carry out this goal are specified in the consolidated design:
[Rust + Quantum Agent migration — consolidated design](rust-quantum-migration-design.md).
The Stage 0 / A1 entry-point and ownership inventory is
[docs/architecture/system-map.md](system-map.md).
The A2 LangGraph-compatible runtime contract is
[docs/architecture/runtime-contract.md](runtime-contract.md).
The first A2 `/dc/v1` resource contract is
[docs/architecture/dc-v1-contract.md](dc-v1-contract.md).
The first A2 `/dc/v1` server stage, including remaining prepare, start,
message, cancel, and live stream operations, is
[docs/architecture/dc-v1-server.md](dc-v1-server.md).
Desktop Work execution-record event parity with the TUI is
[docs/architecture/desktop-event-parity.md](desktop-event-parity.md).

## Goal and termination conditions

Move the backend orchestration and components that benefit from it to Rust,
and make the Quantum Agent the single agent runtime across every supported
execution path of the product. Retain Python domain tools behind versioned,
authorized sandbox interfaces where a Rust port has no demonstrated product
or operational benefit. Keep every user-facing feature and execution flow that
Decepticon OSS supports today working on both fresh installs and upgrades of
existing installs. OSS users still download a Docker image and run it.
Preserve user data and supported behavior. After the switch, remove legacy
runtimes and execution dependencies that are no longer needed. Resource
numbers are records, not switch gates. The final deliverable is a complete product that
an OSS user can install and use normally.

**Execution priority is switching backend orchestration and every supported
agent execution path to Rust and the Quantum Agent.** Port an embedded tool
only when its boundary, deployment, compatibility, or measured operating cost
justifies the move. After the switch, measure memory, CPU, disk, elapsed time,
idle memory, and idle CPU on real product workflows and disclose the record.
Those numbers are not a pass or fail gate for the switch or for completion.
Do not let isolated performance tuning delay the port or the runtime switch.

This goal is not satisfied by a plan, a partial port, a single file backup, or
a performance win on one Rust binary. To declare completion, conditions 1, 2,
3, and 5 must be met with real measured evidence. Condition 4 is a disclosed
measurement record. It is not a completion gate.

1. An OSS user can perform a fresh install and an upgrade of an existing install
   from the real install artifacts, including the Docker image OSS users
   download and run, and use the supported CLI, services, TUI, MCP, and
   desktop connection flows normally. Each path's backend and agent
   orchestration and agent execution run on Rust and the Quantum Agent; the
   default configuration and shipped artifacts do not fall back to another
   agent runtime. Admitted Python sandbox tools may still execute as tools.
2. After the switch, legacy backends, agent runtimes, execution dependencies,
   bridges, and temporary fallback paths that are no longer needed are
   removed. This removal is not a switch gate. Retained Python tool packages
   and their admitted bridge remain supported product components, with an
   explicit versioned contract and authorization boundary. Every remaining
   component is justified in an exhaustive list, either as required by the
   product or as an out-of-product development tool. Counting file extensions
   is not evidence of removal.
3. Every user feature, execution flow, API, state transition, failure behavior,
   and data-preservation scenario that Decepticon OSS supports today is verified
   in the new implementation. Completion is not declared by deleting or
   disabling an existing feature. Intended differences require a separate user
   decision and a compatibility record. No data loss is allowed.
4. After the default path runs on Rust and the Quantum Agent, a resource
   comparison on real product workflows records memory, CPU, disk, elapsed
   time, install size, idle memory, and idle CPU. Disclose the before and
   after numbers. A single-function or backup-CLI number is not a substitute
   for a product-wide record. This record is not a switch gate and not a
   completion gate. A missed resource reduction, or a resource regression,
   does not hold the switch or completion.
5. Every migration PR is merged and present on remote `main`. On the final
   `main`, the supported features and execution flows, plus product and package
   verification, are re-run against the real install and upgrade artifacts.
   There is no outstanding required verification, approval, or data-migration
   decision, and the result record points at the latest commit. Without
   verification that an OSS user can use it normally, the implementation is not
   complete.

A formal release, deployment, or production data deletion is a separate
approval. A merge alone does not declare a deployment or a release.

## Scope and fixed product decisions

| Item | Decision |
|---|---|
| Product scope | Decepticon OSS backend orchestration, selected embedded engines and retained domain tools, their execution, packaging, and data boundaries, and the CLI and TUI. The private desktop client uses the same public contract. |
| Clients | The CLI, TUI, MCP, skills, and desktop retain their own implementation stacks and consume the same state, event, and error contract on the Rust backend and Quantum Agent. This migration changes clients only as needed for backend connection and existing behavior. New desktop features follow the verified release candidate. |
| Runtime target | The Quantum Agent is the single owner of agent execution. Rust is the default path for product execution. |
| Work priority | Complete the Rust orchestration boundary and single-runtime switch to the Quantum Agent first. Keep domain tools in Python when their admitted interface preserves behavior and a Rust port is not justified. Then record the memory, CPU, disk, elapsed time, idle memory, and idle CPU comparison at the product level and disclose it. Those numbers are not a pass gate. |
| Data policy | Optional compatibility: preserve the originals and keep existing records readable. Resume is supported only for verified combinations. |
| Verification inputs | Isolated synthetic data and approved test environments. Personal records and credentials are never placed in public evidence. |

The desktop is an independent Tauri + Rust native app. Desktop source, native
packaging and preview builds stay in the private workspace. Only reviewed
installers are intended for public distribution. The Rust Work service and
client contracts remain open source. Previously published code retains its
existing licenses.

The desktop’s base screen structure
and interactions reproduce a general-purpose assistant desktop experience, and
its Decepticon-specific capabilities bring over the engagement progress,
findings, and Browser / Terminal / Ghidra / BloodHound observation surfaces.
Chat configures the engagement, rules of engagement (RoE), targets, and scope,
and one engagement maps to one isolated OpenShell sandbox. This client work does
not create a separate runtime or fallback.

## Boundaries of the system to migrate

The first task is not to guess a porting order. Investigate the execution entry
points and call relationships in the code and in real runs to build the
following inventory.

| Boundary | What to inventory exhaustively | Evidence of completed migration |
|---|---|---|
| Startup and deployment | Default Compose, install/update, service start/stop/restart, per-platform packages | The installed artifacts start Rust processes normally and do not fall back to a previous runtime. |
| Client contract | CLI, TUI, desktop connection, public API, streams and errors | Representative and failure flows of existing clients work on the same contract. |
| Agent execution | Execution requests, model-call boundaries, state persistence, resume, interrupt, approval, observation events | The Quantum Agent is the single owner of execution state, with no duplicate execution or state divergence. |
| Data | Config, conversation/work history, attachments, artifacts, checkpoints, backups | A per-version preservation/read/resume support table and restore checks pass. |
| Operational config | External services, containers, network, credential passing, error boundaries | Required dependencies match the docs and artifacts, and failures are surfaced clearly. |

The repository's [extension contract](../design/extension-contract.md)
separates ownership of the capability core, knowledge, workflows, execution
state, and client adapters. The migration design records the current and target
owner for each boundary, one row at a time. Authorization, scope, approval,
immutable workflow pins, and audit records are preserved across the runtime
change.

## Porting contract

Use a record / port-per-unit / diff / benchmark / gate workflow. Do not treat
any tool's output as the sole basis for product verification. State that a
bridge cannot represent, external effects, long-running execution, concurrency,
and packaging get their own real checks.

1. Inventory entry points, dependencies, residual Python paths, and `keep` /
   `blocked` units via whole-app analysis, profiles, and source investigation.
   Record tool versions and constraints in the run log. Do not design a
   framework migration as function substitution alone.
2. Run the existing product twice on the same input and record the
   user-visible results and state: CLI exit codes and output, API status/body/
   stream, persisted data, and interrupt/resume outcomes. If the two baseline
   runs diverge, classify the cause and do not normalize meaningful fields away.
3. For each porting unit, record the original version, input, expected result,
   errors, side effects, and callers. Do not mark a unit complete before its
   gate passes.
4. Apply app-level record and replay to whole execution paths. While the old
   path remains, observe the fallback rate and call paths, and confirm the
   fallback is zero before promoting the new default path. Do not declare a full
   port complete while unresolved obligations remain.
5. Manage units the tooling does not support with an independent behavior
   contract and real-run verification. Do not weaken test cases, error messages,
   tolerances, or obligations to force a pass.

Intended compatibility changes, obligation waivers, and possible data-migration
loss are not approved unilaterally by the implementer. Record the items needing
a decision together with observed evidence, and block the affected unit.

## Stages and evidence for each stage

| Stage | Output | Condition to advance |
|---|---|---|
| 0. Baseline and full map | Current/target ownership table, entry-point and dependency map, porting obligation list, product measurement tooling and raw data | All supported paths and unverified scope identified; existing representative flows reproduced |
| 1. Data protection | Per-version preservation/read/resume support table, restore and rollback evidence | Original preservation and new-data separation verified for supported combinations; unsupported resume documented |
| 2. Rust backend unit migration | Per-unit original record, Rust implementation, diff/gate results | Each unit verified down to callers and failure paths; residual path list updated |
| 3. Quantum Agent integration | Execution ownership and client-contract verification, real start/interrupt/resume results | The Quantum Agent owns execution at supported entry points, with no implicit fallback to the old runtime |
| 4. Default path switch | Compose/packaging/docs changes | Fresh install and existing-data upgrade pass on the real artifacts, with CLI, TUI, MCP, and previously working features still working |
| 5. Final verification and disclosed resource record | Before/after resource raw data in the same environment, disclosed as a record, plus the final `main` verification record | Conditions 1, 2, 3, and 5 in the first section are met. The resource record is disclosed and is not a pass gate |

Stages express dependencies. Do not bundle a stage into one PR. One PR carries
one change and its verification evidence. A dependent PR starts from the latest
`main` after confirming the previous PR merged. Independent investigation and
tooling work can be separate PRs. Independent units may proceed as parallel PRs.

## Product-level performance criterion

In Stage 0, measure the existing product and the target product on the same
machine, OS, filesystem, input, and service configuration. At minimum separate
fresh-install idle, service start, existing-data read, representative task
execution, interrupt/resume, and normal shutdown. Settle the support scope for
flows that are not actually supported first. Keep input generation and external
result checking outside the measured time, but include the product's own
synchronization and checking cost.

For each condition, record peak RSS, idle RSS, CPU-seconds and idle CPU, final
allocated disk bytes, peak additional disk bytes during a run, and elapsed time.
Count the install image and runtime data separately. If external services differ
between the two configurations, disclose that difference and the measurement
boundary. Only include runs that confirmed the same task result and data
integrity in the performance comparison.

For repeatable conditions, warm up first, then alternate order across 10 paired
comparisons and disclose the median, range, and per-pair differences. Adopt a
direction only when at least 8 of 10 pairs agree and the absolute median of the
per-pair differences exceeds their interquartile range. This is an exploratory
criterion, not a claim of statistical significance. Re-confirm decisive disk-byte
differences with file/image lists and hashes.

Fix the representative flows and measurement boundary in Stage 0 and record them
with raw data before seeing candidates. After the default path runs on Rust
and the Quantum Agent, compare the existing product and the new product on
those flows. Disclose the pairwise median, range, and per-pair differences
for peak RSS, CPU-seconds, allocated disk bytes, elapsed time, idle memory,
and idle CPU. If a baseline is 0, record the absolute difference and
functional impact instead of a ratio. A missed resource reduction, or a
resource regression, does not hold the switch or completion. These numbers
are a disclosed record, not currently achieved values, and not a pass line.
