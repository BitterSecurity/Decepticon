# Rust Migration Inventory & Phased Roadmap

> **Superseded for planning.** The phased plan in "Recommended Next Phases"
> below is an earlier proposal and is superseded by the consolidated design in
> [rust-quantum-migration-design.md](rust-quantum-migration-design.md) and the
> goal in [GOAL.md](GOAL.md). This page is retained for its accurate
> snapshot of the current state of the Rust port; follow the consolidated design
> for the target architecture, stages, data migration, and switch gate.
> Current versus target owners, entry points, and data that must be
> preserved are recorded in [system-map.md](system-map.md). The
> LangGraph-compatible runtime contract is recorded in
> [runtime-contract.md](runtime-contract.md). The first `/dc/v1`
> resource contract is recorded in
> [dc-v1-contract.md](dc-v1-contract.md). The `/dc/v1` server stages
> are recorded in [dc-v1-server.md](dc-v1-server.md). Desktop Work
> execution-record event parity is recorded in
> [desktop-event-parity.md](desktop-event-parity.md).

The paths below belong to the historical migration snapshot. The agent
source now lives at `crates/agent`; see the [current package map](repository-layout/packages.md).

## Current State of the Rust Port

Decepticon already has a substantial, CI-verified Rust codebase (pinned to Rust `1.100`, edition `2024`) alongside the legacy Python packages (`packages/decepticon`, `packages/decepticon-core`, `packages/decepticon-sdk`). The default product path is still the Python/LangGraph Compose stack. Exhaustive current/target ownership is in [system-map.md](system-map.md).

| Component | Path | Status | CI Coverage |
| --- | --- | --- | --- |
| Quantum Agent Runtime | `runtime/quantum-agent` | Active (176+ modules: agent loop, opplan, work store, artifact registry, budget proxy, sandbox backend, reporting/CVSS, research/KG, search, workflow, verification, `skill_audit`) | `ci.yml` `rust` job (`fmt`, `check`, `test`, `clippy -D warnings`) |
| Sandbox Scanner | `runtime/sandbox-scanner` | Active native CLI binary | `ci.yml` `sandbox-scanner` job (`fmt`, `check`, `test`, `clippy -D warnings`) |
| Sandbox Web Fetcher | `runtime/sandbox-web` | Active native CLI + library (`wreq`/BoringSSL, WAF detector, session pool, scheduler) | Sandbox image build and CLI smoke; **missing dedicated `fmt/test/clippy` CI lane** |
| Desktop Shell (Tauri) | Separate private repository | Active Tauri Rust backend | Partial Windows packaging test only |
| Runtime Benchmarks & Parity Harnesses | `benchmark/agent-runtime`, `tests/llm_http/rust`, `tests/agent_parity/rust` | Active parity & benchmark harnesses | Manual / benchmark runs |

### Remaining Python Surface
- `packages/decepticon` (~800+ files): LangGraph server/graph definitions, operator CLI/compat shims, passive CT discovery, diagnostics, MCP server, defense/SIEM/EDR integrations, Skillogy graph builder & gRPC service.
- `packages/decepticon-core`: Core types, RoE loader/wildcards, event store contracts, plugin registry.
- `packages/decepticon-sdk`: Thin SDK host & scaffolding CLI.

---

## Completed in Phase 1 (`feat/rust-skill-audit-port`)

- Ported `decepticon.skill_audit` and `decepticon.capabilities.contracts` to `decepticon_quantum_runtime::skill_audit` with zero new crate dependencies (`Cargo.lock` unchanged):
  - YAML frontmatter parser (`frontmatter.rs`)
  - Canonical subdomain loader with embedded `subdomains.yaml` (`canonical.rs`) and alias resolver (`aliases.rs`)
  - Path-based offensive/non-offensive skill classifier (`path_kind.rs`)
  - MITRE ATT&CK / ICS / ATLAS classifier & list coercion (`mitre.rs`)
  - Strict `CapabilityContract` validator & corpus contract discovery (`contracts.rs`)
  - All 7 validation rules (`R-parse-error`, `R-missing-required`, `R-bad-subdomain`, `R-bad-mitre-format`, `R-no-attribution`, `R-duplicate-name`, `R-bad-capability-contract`)
  - Corpus scanner & native CLI binary `skill_audit` (`--root`, `--mode warn|strict`, `--json`) with exit-code and output parity to `python -m decepticon.skill_audit`.
  - Full unit & real-corpus parity test suite (validating all 6 specialist capability lanes and syncing with Python's `subdomains.yaml`).

---

## Recommended Next Phases

### Phase 2 — CI & Security Parity for Rust Crates
1. Add a dedicated `sandbox-web` job in `.github/workflows/ci.yml` (`cargo +1.100 fmt --all --check`, `check`, `test`, `clippy -- -D warnings`) gated on `runtime/sandbox-web/**`.
2. Add `rust` to the CodeQL matrix in `.github/workflows/security.yml` (with pinned Rust `1.100` setup) and add `cargo-audit` / `cargo-deny` advisory checks for `runtime/*` lockfiles.
3. Add a `Makefile` target (`make skill-audit-rust`) and cut over CI skill auditing to the native `skill_audit` binary once validated in parallel.

### Phase 3 — Core Engagement & Scope Utilities (`decepticon-core` + `decepticon`)
1. Port `passive_discovery.py` (CT-log `crt.sh` subdomain expansion with bounded host cap and strict root-suffix filtering) into `runtime/quantum-agent/src/engagement/passive_discovery.rs`.
2. Port `authorization.py` (`validate_operator_roe` 1 MiB byte-identity check + required field checks) and `roe_materialization.py` into `runtime/quantum-agent/src/engagement/`.
3. Port `diagnostics.py` into a native `quantum_diagnostics` subcommand/endpoint so operator health checks do not depend on the Python runtime.

### Phase 4 — Skillogy Graph Builder & Defense Tooling
1. Port `decepticon.skillogy.builder` (SKILL.md -> Neo4j graph ingestion & STIX ATT&CK resolution) into `runtime/quantum-agent/src/skillogy/`, reusing `neo4rs` and the new `skill_audit` parser.
2. Port `decepticon.tools.defense` (Blue Cell brief/conops and Splunk/Elastic/Sentinel/EDR read adapters) to Rust using `reqwest`.

### Phase 5 — MCP Server & Python Deprecation Cutover
1. Port `decepticon.mcp_server` to a native Rust MCP server binary backed directly by `decepticon-quantum-runtime`.
2. Retire the Python `langgraph` runtime container once all specialist graphs and MCP surfaces reach 100% parity under `tests/agent_parity/rust`, keeping `decepticon-sdk` as an optional thin Python client if needed.
