# Agent source path move qualification

Date: 2027-01-02 UTC. Initial stage base:
`7eef3e886b58150c97cb6268e08a61a1c92cf453`. The first PR base was
`a5dafbb28dbfe07c08be72f792fe6bdee3b15a2b`. After the Docker filter
fix, the local stage was rebased onto integration revision
`681f2f0e964ed91d48d7e532e4ca43ad1d48e2c6`. The source comparisons
and Work graph calculation were repeated against both integration bases.

This isolated branch moves `runtime/quantum-agent` to `crates/agent` and
changes repository path consumers. It does not change the agent package name,
binary names, Cargo dependency resolution, Work graph contract, container
service names or public API. It is an interim source ownership stage under
[ADR 0028](../adr/0028-move-agent-source-without-changing-cargo-ownership.md).

## Source and graph identity

- Compared all 434 former source files from a Git archive of the base revision
  with the moved files. Only `README.md` differs, in its two command paths.
- `Cargo.toml`, `Cargo.lock`, `assets/work_graph_inventory.json`,
  `assets/work_graph_manifest.json` and `assets/work_graph_pin.sha256` are
  byte-identical. The manifest and lockfile SHA-256 values are respectively
  `105d8f8139f0f89d8ea6d038e513f675482f613ad3d606f2a1b4519a1e7de71e`
  and `691d947e11c9e50d7ce9fdc3f11879cca728c74227a13dabe547cbff6915a376`.
- Independently recomputed every inventory file digest, all eight group
  revisions and the canonical manifest pin on the base and moved trees. Both
  give `adf7e6e5403ddd93b60ce60c17c2eafa0964455e8f5c57fcd53d5dd263a40745`.
- `cargo +1.100 metadata --offline --locked --no-deps` reports three members
  for the root workspace and the unchanged `decepticon-quantum-runtime`
  package in the separate `crates/agent` workspace. Its nine binary target
  names are unchanged.
- The Go launcher role-catalog parity test constructs its source path from
  separate `filepath.Join` components. Its path now resolves to
  `crates/agent/role_model_catalog.json`; the launcher and agent catalog bytes
  match (19,258 bytes). The local Go test remains unrun for the toolchain
  reason below.

## Checks run

| Check | Result |
| --- | --- |
| Cargo root and agent metadata, offline and locked | Passed |
| `python3 -m unittest tests.qualification.test_workspace tests.qualification.test_repository_layout` | 11 passed |
| `bash scripts/tests/test-dev-rust-cache.sh` | Passed |
| Path-related CI, version, catalog, Compose and architecture Python tests | 77 passed |
| Lockfile Ruff 0.15.14 `format --check .` and `check .` | 1,111 files checked at the first PR correction; 1,112 after the Docker filter rebase. All lint checks passed. |
| `scripts/dev-rust.sh +1.100 check --locked --lib` and `--bins` | Passed on initial stage; combined `--lib --bins` passed after rebase |
| `scripts/dev-rust.sh +1.100 fmt --all -- --check` | Passed |
| `scripts/dev-rust.sh +1.100 test --locked --lib canonical_manifest_pin_is_known_and_unsupported_stored_pin_is_not_dispatched` | Initial stage: 1 passed; 1,468 filtered out. The rebased tree has byte-identical graph inputs and an independently recomputed identical pin. |
| `docker compose -f docker-compose.yml -f config/compose/watch.yml config --quiet` with synthetic required values | Passed |
| `git diff --check` | Passed |
| #2558 Docker filter tests and related CI path tests on local `681f2f0e` rebase | 23 passed; `COPY crates/agent/` is covered by `crates/agent/**` and `.dockerignore` remains in the image filter |
| Benchmark product runtime tests and Docker COPY filter tests after preflight correction | 83 passed, including both image-bundle and source-build preflight branches |

The three source links in the current [data ownership ADR](../adr/0027-assign-conversation-data-ownership.md),
the new WorkStore source link in the [migration design](../architecture/rust-quantum-migration-design.md)
and the current package-map links in the historical system map resolve after
the move. The old path remains in dated audit and verification records as
revision-specific evidence. The historical system map now points readers to
the current package map and data ownership decision without rewriting its
grounding-revision table.

The first PR head failed the full CI Python formatting job: eight test files
with updated path expressions needed Ruff's line wrapping. The lockfile-pinned
Ruff formatter changed whitespace only. The repository-wide format and lint
checks passed before the corrected head was pushed for a new exact-head CI run.

The next exact-head full CI run exposed a benchmark preflight regression:
`test_product_driver_runs_real_safe_preflight_slice_then_retains_failure`
reported `PRODUCT_STARTUP` instead of the expected `PRODUCT_BEHAVIOR`. The
isolated install still copied `runtime/`, which this branch removes. Its
diagnostic lifecycle recorded `FileNotFoundError` for that source directory.
The benchmark source projection now copies `crates/` and checks the relocated
agent manifest. Independently, the existing projection omitted `migrations/`
and `sandbox/`, although the current agent and sandbox Dockerfiles require
those directories as local `COPY` inputs. Both are now present in the isolated
source-build context. A fake Docker system runs the preflight slice through
both image-bundle and source-build branches; the latter checks that every
local Dockerfile `COPY` or `ADD` source exists under the isolated home. This
is a build-context contract check, not a claim that a real image build or
Stage-0 product capture completed.

The local Python environment could not collect the package plugin parity,
HITL or workspace tool tests because `pydantic_settings` and
`langchain_core` are absent. The local `/usr/bin/go` is not the Go language
toolchain, so the launcher test was not run here. These checks require CI or a
prepared toolchain. No full Docker image build or TUI interaction was run on
this isolated branch; the whole-product gate belongs after this change joins
the integration branch. The private Desktop consumer's newest OSS revision
and source path have not been verified in this branch. This record does not
claim saved-Run resume against a published v3 graph pin.

The rebased branch preserves #2557's TUI image CI path and smoke job. It also
preserves #2558's Docker filter coverage. #2561 was still under review at this
qualification and may need a later rebase. The #2560 migration-design
correction retains the current SQLite WorkStore description; this path move
updates its source links without changing that description.
