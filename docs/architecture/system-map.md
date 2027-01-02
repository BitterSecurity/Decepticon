# A1 system map

Status: historical Stage A1 product inventory. Grounding revision
`64c91b441d1dadbc489267aa70fb20b0f116ae60`. This document extends the
existing maps listed below. It does not replace them, and it does not
start A2 or later stages.

This is a historical inventory at the grounding revision, not a live topology
report. In source `main` on 2026-12-30, the default Compose service named
`langgraph` starts `decepticon-quantum-server` from the Quantum image, the
interactive client lives under `clients/tui`, and the separate public-web
image check has been removed. Published v2.2.2 still uses Python LangGraph.
Paths and words such as “today” in the tables below refer to the grounding
revision. The agent source subsequently moved to `crates/agent`; consult the
[current package map](repository-layout/packages.md) and
[data ownership decision](../adr/0027-assign-conversation-data-ownership.md)
for current source locations and WorkStore status.
Use [the distribution contract](oss-distribution-contract.md) for the target
install and client boundary, and [the release gate](GOAL.md) for what
remains unverified.

The migration design names this stage
[A1 System map](rust-quantum-migration-design.md): inventory entry points,
call relationships, and the current versus target owner of each
component. [GOAL.md](GOAL.md) Stage 0 requires the same
current/target ownership table. Data protection belongs with this stage:
the preservation inventory records what must stay readable. This map
does not start A2 or later stages, and it does not perform the A4
migration.

This map was built from source investigation of the default Compose
stack, launcher, clients, LangGraph graphs, Quantum preview, stores, and
install/upgrade paths. It does not claim a new live product run. Live
default-path evidence remains the Stage 0 and A0 measurement records.

## Existing maps this inventory extends

| Existing map | What it already records | How this document uses it |
|---|---|---|
| [rust-quantum-migration-design.md](rust-quantum-migration-design.md) | Target architecture and A0–A6 stages | Target owners follow this design. |
| [rust-migration-roadmap.md](rust-migration-roadmap.md) | Snapshot of already-ported Rust crates | Current Rust surface is updated against that snapshot. |
| [rust-port-obligations.md](../design/rust-port-obligations.md) | Open Rust behavior obligations | Obligations stay listed there; this map does not close them. |
| [python-langgraph.v1.json](../../benchmark/product_runtime/implementations/python-langgraph.v1.json) | Stage 0 measured paths, 11 required services, source anchors | Default measured boundary is that implementation file. |
| [product-runtime-baseline.md](../verification/product-runtime-baseline.md) | Stage 0 whole-product outer-cgroup baseline | Measurement boundary is unchanged. |
| [a0-per-container-baseline.md](../verification/a0-per-container-baseline.md) | A0 per-container idle measurement | Same 11-service `cli`+`openshell` closure. |
| [agent-file-mapping.md](../agent-file-mapping.md) | Engagement workspace artifact owners | Workspace files stay with those owners. |
| [runtime-contract.md](runtime-contract.md) | A2 LangGraph-compatible client and operator surface | Later stage; this map does not implement it. |
| [dc-v1-contract.md](dc-v1-contract.md) | First A2 `/dc/v1` resource names for Engagement, Session, Attempt, and Event | Specification only; this map does not add a `/dc/v1` server. |
| [dc-v1-server.md](dc-v1-server.md) | A2 `/dc/v1` Quantum preview HTTP surface, including remaining operations | Later stage; default Compose stays on the Python path. |
| [desktop-event-parity.md](desktop-event-parity.md) | A2 desktop Work execution-record events with TUI content | Later stage; default Compose stays on the Python path. |
| [extension-contract.md](../design/extension-contract.md) | Capability, knowledge, workflow, OPPLAN, client layers | Layer ownership is preserved across the runtime change. |
| [cross-client-work-owner.md](../design/cross-client-work-owner.md) | Current split between CLI threads and desktop Work | Records the two current identity systems. |
| [inventory.json](../research/rust-port-20261116/inventory.json) | 2026-11-16 physical-line inventory, before Rust crates | Historical size snapshot only; not a current owner map. |

## Target owners from the consolidated design

- CLI, TUI, MCP, and desktop become thin clients of one Rust backend.
- The Quantum Agent is the single owner of agent execution.
- The default container replaces today's LangGraph image; the same binary
  can also be built natively. The desktop connects to that backend.
- One store: Postgres for conversations, execution, checkpoints, scheduled
  runs, and Work-domain tables. Workspace files remain files.
- A CLI engagement and a desktop Work item are the same Engagement.
- OpenShell remains the single permission and RoE boundary.
- A3 required ports: graphs, tools, middleware, optional Blue autobot.
  MCP, diagnostics, headless CLI, and the skill-knowledge service must still
  work after the switch. Port those units when the switch needs them,
  including when leaving them unported would force a Python install onto the
  desktop. Do not gate those ports on a measured win.

Until A5, the default product path stays Python/LangGraph. Quantum
Compose, Quantum local CLI, and the desktop `work_server` are preview
paths.

## Default call path today

```text
install.sh / install.ps1
  -> ~/.decepticon launcher binary + Compose/config
decepticon  (bare command) / decepticon start
  -> onboard if .env is absent
  -> migrate.Registry() on every start
  -> compose up --profile cli
  -> services: postgres, litellm, neo4j, openshell-sandbox-image,
     openshell-gateway-init, openshell-client-bundle, openshell-gateway,
     langgraph, time-window-resumer, skillogy, cli
  -> Ink TUI (clients/tui) -> LangGraph HTTP :2024
  -> Python graphs from langgraph.json
  -> LiteLLM, Neo4j, Skillogy, OpenShell gateway
```

`decepticon serve --engagement` starts the same stack without opening the
TUI. `decepticon mcp serve` execs `decepticon-mcp --transport stdio`
inside the running `langgraph` container.

Desktop preview is a separate path:

```text
Tauri desktop (private repository)
  -> work_server (Rust)
  -> SQLite $DECEPTICON_HOME/state/engagements/index.sqlite
  -> optional Quantum intake when a model route and OpenShell runtime
     are both configured
```

A CLI thread ID is not a desktop Work ID. See
[cross-client-work-owner.md](../design/cross-client-work-owner.md).

Quantum preview is also a separate path:

```text
docker-compose.yml + docker-compose.quantum.yml
  -> replaces langgraph with decepticon-quantum-server on :2024
  -> quantum-db-init creates database decepticon_quantum on postgres
  -> leftover volume quantum_postgres_data stays undeclared
  -> decepticon-time-window-resume
```

## Component ownership

Columns: current owner, target owner, callers, required after the
runtime switch. `required` means the product still needs the component.
`preview` means it is shipped or runnable but is not the default path.
`remove-after-switch` means it exists only to keep the current default
runtime alive.

### Startup, install, and upgrade

| Component | Current owner | Target owner | Callers | Required |
|---|---|---|---|---|
| `scripts/install.sh` | Bash installer | Same installer; artifacts become Rust default images | Fresh Unix/macOS/WSL installs | required |
| `scripts/install.ps1` | PowerShell installer | Same installer | Fresh Windows installs | required |
| Launcher binary `decepticon` | Go `clients/launcher` | Same launcher as client adapter; Compose default image becomes Quantum | Install, update, every operator command | required |
| `decepticon version` | Go launcher | Same version readout as `--version` | Operators, install checks | required |
| `decepticon onboard` | Go launcher | Same, plus v3.0.0 migrate-or-fresh prompt at A4 | First start, explicit onboard | required |
| `decepticon update` | Go launcher | Same | Operator, launch-time AUTO_UPDATE | required |
| `clients/launcher/internal/migrate` | Go start-time steps | Same, plus A4 data migration | Every `decepticon start` | required |
| `decepticon remove` | Go launcher | Same | Operator uninstall | required |
| Default Compose `docker-compose.yml` | Python/LangGraph services | Same file with Quantum as default `langgraph` service at A5 | Launcher, Make, Compose | required |
| `docker-compose.quantum.yml` | Opt-in Quantum preview | Becomes the default image wiring | Preview operators | preview until A5 |
| `config/compose/dev.yml`, `config/compose/watch.yml` | Development overlays | Development overlays | Contributors | out-of-product development |
| `docker-compose.havoc.yml` | Optional C2 overlay | Same optional overlay | `ops_start("c2-havoc")` when that workload is selected | required when C2 Havoc is used |
| Per-platform packages / GHCR images | Current image set in the Stage 0 install_set | Same operational images except the agent-server image | Installer pull, launcher | required |

### Clients

| Component | Current owner | Target owner | Callers | Required |
|---|---|---|---|---|
| Bare `decepticon` and `decepticon start` | Go launcher `runStart` | Same launcher, Quantum backend | Operator TTY | required |
| `decepticon attach`, `engagements`, `cancel` | Go launcher | Same client operations on Engagement IDs | Operator | required |
| `decepticon serve --engagement` | Go launcher `runStartMode` | Same desktop/scripted start | Desktop bootstrap, scripts | required |
| Ink TUI `clients/tui` (`decepticon-ink`) | TypeScript Ink + `@langchain/langgraph-sdk` | Thin TUI on the shared contract | Launcher `cli` service | required |
| `decepticon status`, `logs`, `doctor`, `stop` | Go launcher | Same | Operator | required |
| `decepticon kg-health` | Go launcher calling Python `decepticon-kg-health` | Keep until a measured native replacement | Operator | required today |
| `decepticon skill install` | Go launcher | Same client adapter | Operator | required |
| `decepticon infracontrol` with `daemon`, `install`, `status`, `uninstall` | Go launcher + opscontrol | Same opscontrol boundary | Default start, specialist workloads | required |
| `decepticon mcp` / `mcp serve` | Go launcher exec into `langgraph` | Thin MCP client of the Rust backend | External coding agents | required |
| Python MCP `decepticon.mcp_server` | Python in the agent-server container | Conditional A3 port | `decepticon mcp serve` | required |
| Headless `python -m decepticon.cli` | Python | Conditional A3 port | CI, Compose resumer, operators | required |
| Desktop Tauri (private repository) | Tauri + `work-api.ts` | Thin desktop on the shared Engagement contract | Windows/macOS app | required for the desktop product |
| Desktop `work_server` | Rust `runtime/quantum-agent` binary | Same process family; Work tables move to Postgres at A4 | Tauri host, local attach | preview today; required for desktop |
| `decepticon-quantum-local` | Rust read-only local CLI | Client of the Quantum server | Local diagnostics | preview |
| `clients/shared/streaming` | TypeScript streaming helpers | Same client helpers | Ink TUI | required |

### Agent execution

| Component | Current owner | Target owner | Callers | Required |
|---|---|---|---|---|
| Default agent server `langgraph` | Python `langgraph dev` on :2024 | `decepticon-quantum-server` on the same client port | TUI, MCP, resumer, serve | required; implementation switches |
| `langgraph.json` graphs | Python factories | Quantum graphs | LangGraph server | required until switch |
| Plugin graphs `PLUGIN_GRAPHS` | Python, opt-in bundle | Quantum, same bundle contract | `/plugins`, `DECEPTICON_PLUGINS` | required when the plugins bundle is enabled |
| AutoBot `autobot` graph | Optional Python package install at container start | Optional Blue in the Quantum binary, default off | `DECEPTICON_ENABLE_BLUE=1` | required only when Blue is enabled |
| Plugin HTTP app `plugins_api.py` | Python FastAPI mounted by LangGraph | Quantum operator API | TUI `/plugins`, MCP plugin tools | required |
| Operator contracts `/_decepticon/roe/validate` and `/roles/{role}/purpose` | Python | Quantum operator API | Clients | required |
| Quantum operator API | Rust preview server | Default server API | Quantum preview clients | preview until switch |
| `time-window-resumer` | Python `decepticon.cli time-window-resume` | `decepticon-time-window-resume` | Default Compose | required |
| Model calls | LiteLLM proxy | Same operational proxy unless a later measured change | LangGraph, Skillogy embeddings, Quantum preview | required |
| Workflow pins and OPPLAN | Python runtime checkpoint state | Quantum runtime | Orchestrator, specialists | required |
| Interrupt, resume, cancel | LangGraph threads/runs | Quantum sessions | TUI, MCP, launcher | required |

Standard graphs currently registered in `langgraph.json`:
`decepticon`, `recon`, `autohunt`, `soundwave`, `exploit`,
`finding_verifier`, `finding_reporter`, `postexploit`, `analyst`,
`reverser`, `contract_auditor`, `cloud_hunter`, `ad_operator`,
`phisher`, `mobile_operator`, `wireless_operator`, `osint_operator`,
`iot_operator`, `ics_operator`, `forensicator`,
`supply_chain_operator`.

Plugin graphs currently registered in `graph_registry.py`:
`vulnresearch`, `scanner`, `detector`, `verifier`, `patcher`,
`exploiter`.

### Skills and knowledge

| Component | Current owner | Target owner | Callers | Required |
|---|---|---|---|---|
| Skill sources `packages/decepticon/decepticon/skills/**/SKILL.md` | Markdown knowledge | Same files | Agents, Skillogy builder, skill audit | required |
| `python -m decepticon.skill_audit` | Python CLI | Rust `skill_audit` binary already exists | Make, CI | required; native binary is the target |
| Skillogy service `skillogy` | Python `python -m decepticon.skillogy` | Conditional A3 skill-knowledge service | LangGraph `find_skill` | required |
| Skillogy builder | Python | Same catalog publish path until ported | Image build | required |
| Neo4j knowledge graph | Neo4j 5.26 | Same graph store unless a later decision moves it | Agents, Skillogy, kg-health | required |
| Reference hydrate | Python and Rust `references_hydrate` | Rust helper | Knowledge ingest | required |

### Stores and sandboxes

| Component | Current owner | Target owner | Callers | Required |
|---|---|---|---|---|
| `$DECEPTICON_HOME/.env` and generated secrets | Launcher onboard | Same | Every service | required |
| Engagement workspace bind mount | Host files under workspace | Same files | Agents, TUI, MCP findings | required |
| LangGraph API state volume `langgraph_data` | Python LangGraph local API dir | Quantum/Postgres checkpoints; originals preserved | Default server | required until migrated |
| Postgres `postgres_data` | Postgres 17, databases `litellm`, `decepticon_quantum`, and BHCE `bloodhound` | One product Postgres, including Quantum and Work tables | LiteLLM, Quantum Compose preview, optional BHCE | required |
| Neo4j `neo4j_data` / `neo4j_logs` | Neo4j | Same | Agents, Skillogy | required |
| Desktop Work index | SQLite `state/engagements/index.sqlite` | Postgres Work tables at A4 | `work_server` | required for desktop |
| Quantum leftover volume `quantum_postgres_data` | Undeclared leftover preview volume | Readable leftover. Live preview uses database `decepticon_quantum` on `postgres` | Operators inspecting old preview sessions | leftover preserved data |
| Event logs `events.jsonl` | Workspace/runtime files | Same or Quantum event log | Export, telemetry | required |
| Telemetry identity `$DECEPTICON_HOME/telemetry` | Host files | Same | CLI and agent container | required |
| OpenShell data dir | Host bind, default `/var/lib/openshell` | Same | Gateway | required |
| Engagement sandbox | Kali `decepticon-sandbox` image, created by the OpenShell gateway | Same | Quantum server through the gateway | required |
| OpenShell gateway services | Upstream gateway + init | Same permission boundary | Default start | required |
| `decepticon-sandbox-web` | Rust binary in `decepticon-sandbox` image | Same image, separate web policy | OpenShell public-web path | required |
| `decepticon-sandbox-scanner` | Rust native CLI | Same | Admitted scanner tool | required |
| Python sandbox web/browser modules | Python in sandbox image | Keep where the Kali tool path still needs them | Browser tools | required today |
| Optional `rea-mcp` | Profile `reversing` | Same optional workload | Reverser path | required when reversing |
| Optional `c2-sliver` | Profile `c2-sliver` | Same optional workload | `ops_start` | required when C2 is used |
| Optional BHCE `ad` profile | `bhce-postgres-init`, `bhce-neo4j`, `bhce` | Same optional workload | AD operator path | required when AD is used |
| Sliver/Havoc volumes | Named volumes | Same | C2 services | required when those workloads ran |

### Support processes and development tools

| Component | Current owner | Target owner | Callers | Required |
|---|---|---|---|---|
| LiteLLM | Compose `litellm` | Same model gateway | Agent server, Skillogy | required |
| `python -m decepticon.diagnostics` | Python | Conditional A3 diagnostics | Doctor/deep checks | required today |
| `python -m decepticon.graph_registry` | Python | Not needed after LangGraph removal | Blue-enabled container start | remove-after-switch |
| `decepticon-sdk` scaffold CLI | Python SDK | Optional plugin authoring tool | Plugin authors | out-of-product development |
| Benchmarks and parity harnesses | Python/Rust test trees | Development tools | CI and measurement | out-of-product development |
| Telemetry gateway | Node service | Same opt-in collector | Clients with consent | required only for opt-in telemetry |
| `legacy_checkpoint_audit` | Rust audit binary | Migration helper for A4 | Operators/migration | required for A4, not for default start |
| `workspace_backup` | Rust backup binary | Preserve/export helper | Backup flows | required for data protection |
| `quantum_checkpoint_backup` | Rust Quantum Postgres backup binary | Snapshot and restore of a stopped `decepticon_quantum` database into a new empty database | Operators | required for Quantum checkpoint restore |
| `python_checkpoint_migrate` | Rust Python checkpoint migrate binary | Offline identity-preserving migration of a stopped `.langgraph_api` store into a new empty Quantum database | Operators/migration | required for A4 checkpoint copy, not for default start |
| Blue observer binary | Rust `blue_observer` | Same optional Blue surface | Blue observation | required only when Blue is enabled |

## Launcher command inventory

Every registered launcher command on this revision:

| Command | Role |
|---|---|
| `(bare) decepticon` | Same as start |
| `start` | Boot stack and open TUI |
| `attach` | Reattach an engagement |
| `engagements` | List engagements |
| `cancel` | Cancel a run |
| `serve` | Start services for one engagement without TUI |
| `mcp` / `mcp serve` | Stdio MCP bridge |
| `status` | Service status |
| `logs` | Follow service logs |
| `doctor` | Installation diagnosis |
| `version` | Print the installed launcher version |
| `kg-health` | Knowledge-graph health |
| `onboard` | First-run configuration |
| `update` | Apply a release |
| `stop` | Stop services, keep data |
| `remove` | Uninstall |
| `skill install` | Install a skill pack |
| `infracontrol` | Opscontrol daemon and install |
| `daemon` | Infracontrol daemon process |
| `uninstall` | Infracontrol uninstall |

Python scripts shipped beside the agent server:
`decepticon-cli`, `decepticon-kg-health`, `decepticon-mcp`,
`decepticon-sdk`.

Headless CLI subcommands: `scan`, `schedule`, `auth`,
`blue-engagement`, `zip`, `export-transcript`, `telemetry`, `view`,
`time-window-resume`.

## MCP tool inventory

Lifecycle: `decepticon_list_graphs`, `decepticon_start_engagement`,
`decepticon_engagement_status`, `decepticon_engagement_findings`,
`decepticon_cancel_engagement`.

Interactive: `decepticon_list_engagements`, `decepticon_send_message`,
`decepticon_transcript`, `decepticon_engagement_state`,
`decepticon_watch`.

Plugins: `decepticon_plugin_bundles`, `decepticon_plugin_enable`,
`decepticon_plugin_disable`.

Blue, registered only when Blue is available:
`decepticon_blue_status`, `decepticon_blue_sources`,
`decepticon_blue_events`, `decepticon_blue_incidents`,
`decepticon_blue_notifications`, `decepticon_blue_body`,
`decepticon_blue_search`, `decepticon_blue_timeline`.

## Quantum preview binaries and routes

Binaries under `runtime/quantum-agent/src/bin`:
`server` (`decepticon-quantum-server`), `time_window_resume`,
`decepticon-mcp`, `work_server`, `quantum_local`, `skill_audit`, `legacy_checkpoint_audit`,
`references_hydrate`, `blue_observer`.

Offline binaries have separate build boundaries. The root workspace package
`crates/backup` owns `workspace_backup` and `quantum_checkpoint_backup`.
The independent `migrations/python-checkpoint` package owns `python_checkpoint_migrate`.

Quantum operator routes: `GET /_decepticon/local/protocol`,
`GET /_decepticon/roles/{role}/purpose`, `GET /_decepticon/bundles`,
`POST /_decepticon/roe/validate`, `POST /_decepticon/roe/preflight`.

Work service routes live under `/v1/works` and related intake, RoE,
and execution-intent paths in `work_service.rs`. Desktop invokes
`work_create`, `work_list`, `work_get`, `work_first_message`,
`work_provision`, `work_intake_send`, `work_timeline`,
`work_intake_status`, `work_intake_turn`, and `work_execution_record`.

## Compose service inventory

Default no-profile services: `litellm`, `postgres`, `neo4j`,
`openshell-sandbox-image`, `openshell-gateway-init`,
`openshell-client-bundle`, `openshell-gateway`, `langgraph`,
`time-window-resumer`, `skillogy`. `openshell-sandbox-image` is a one-shot
that pulls or builds the image the gateway runs engagement sandboxes from.

Launcher default start adds profile `cli` (`cli`), for 11 services. The
recorded Stage 0 / A0 baseline retains its historical 11-service set, which
had the removed `sandbox` service and `openshell-public-web-image`.

Optional profiles: `reversing` (`rea-mcp`), `c2-sliver` (`c2-sliver`),
`ad` (`bhce-postgres-init`, `bhce-neo4j`, `bhce`), `c2-havoc`
(`c2-havoc` overlay).

Named volumes: `langgraph_data`, `postgres_data`, `neo4j_data`,
`neo4j_logs`, `sliver_data`, `bhce_neo4j_data`, `bhce_neo4j_logs`.
Quantum preview adds service `quantum-db-init`. Leftover volume
`quantum_postgres_data` stays undeclared so Compose `down -v` does not
delete it. Havoc overlay adds `havoc-data` and `havoc-profiles`.

## Data that must be preserved

A1 records preservation. It does not rewrite stores. Originals stay
readable. Resume is allowed only for combinations later verified in A4.
No data-loss migration is approved here.

| Data | Location | Why it must survive |
|---|---|---|
| Installation config and secrets | `$DECEPTICON_HOME/.env`, generated passwords, LiteLLM master key | Upgrade and restart fail closed without them |
| Onboard and upgrade acks | `$DECEPTICON_HOME/.migrations.json` | Interactive migrations must not re-fire incorrectly, and must not skip required ones |
| Stale profile rewrite backup | `$DECEPTICON_HOME/.env.bak` when the launcher writes it | Operator recovery of the previous env |
| Engagement workspace | `$DECEPTICON_HOME/workspace/<engagement>/` including `plan/`, findings, evidence, reports | User work products and RoE |
| Canonical RoE | `plan/roe.json` | Authorization record; upgrades do not rewrite or reapprove it |
| Workflow pins | Checkpoint / protected runtime state | Resume must keep the pinned workflow bytes |
| LangGraph threads, runs, checkpoints | Volume `langgraph_data` | Current conversation and interrupt/resume state |
| Event logs | Engagement `events.jsonl` | Transcript export and audit |
| LiteLLM spend database | Volume `postgres_data` | Existing operational records |
| Knowledge graph | Volumes `neo4j_data`, `neo4j_logs` | Findings graph and Skillogy catalog |
| Skillogy catalog inputs | Image dump plus Neo4j | Retrieval after upgrade |
| Desktop Work index and drafts | `$DECEPTICON_HOME/state/engagements/` | Desktop conversations already stored |
| Quantum leftover preview database | Volume `quantum_postgres_data` | Preview sessions already created. Live preview writes to database `decepticon_quantum` on volume `postgres_data` |
| OpenShell state | OpenShell data directory | Sandbox admission continuity |
| Telemetry install id and consent | `$DECEPTICON_HOME/telemetry` and `.env` | Identity stability; no collection without consent |
| OAuth credential mounts | Host Claude/Codex credential files | Existing model login |
| Optional C2/AD volumes | `sliver_data`, Havoc volumes, BHCE Neo4j volumes | Workloads that already ran |
| User skill installs | Skill install destination under the home/workspace contract | Operator-added knowledge |

`decepticon stop` preserves data. `docker compose down -v` deletes named
volumes and is not an upgrade path.

Unsupported resume stays documented rather than guessed. The existing
legacy checkpoint audit already reports `migration_supported=false` for
Python checkpoints it inspected; A4 owns the later support table.

## Unverified or residual scope

- This revision did not re-run the Stage 0 five-trial product baseline or
  a new A0 idle sample. Those records remain the live measurement
  evidence.
- Default `langgraph` still starts `langgraph dev`. The shipped image CMD
  and compose command pin `--no-reload` so a `.py` write under `/app`
  cannot restart the server mid-stream (#1809). Development stacks restore
  reload with `DECEPTICON_LANGGRAPH_RELOAD=1`.
- Desktop Work and CLI threads are still separate identities.
- Quantum Compose is opt-in. The launcher default does not select it.
- Native Windows desktop packaging is outside this Ubuntu map PR.
- Open obligations in `rust-port-obligations.md` remain open.
- Conditional A3 ports are listed as current owners; this stage does not
  decide the measured-win question.

## What this stage does not do

- No runtime port, Compose default switch, or client rewrite.
- No A2 `/dc/v1` contract work.
- No A4 migrate-on-consent implementation.
- No CHANGELOG edit.
- No claim that hosted CI ran.
