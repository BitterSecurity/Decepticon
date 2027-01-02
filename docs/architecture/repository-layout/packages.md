# Package ownership

[Layout index](README.md)

## Cargo boundaries

The [root manifest](../../../Cargo.toml) defines a virtual workspace. The workspace now owns two binary packages (three commands) and one internal library. The repository also has independent lockfiles for the agent, a migration, two sandbox projects, the benchmark and two test projects. A successful root test run covers only the root members. The [workspace test](../../../tests/qualification/test_workspace.py) checks which manifest owns each package and lockfile.

Use a flat workspace for product crates, consistent with the [Cargo workspace guide](https://doc.rust-lang.org/cargo/reference/workspaces.html). Reserve independent roots for demonstrated build isolation. The agent source now lives under `crates/` while it retains its independent Cargo workspace and lockfile. Its persisted Work graph inventory includes raw manifest and lockfile bytes; joining the root workspace requires a separate compatibility qualification. Keep a package's binary names and public package identity independent from its directory name.

| Location | Current responsibility | Proposed boundary |
| --- | --- | --- |
| `crates/backup/` | Offline file and PostgreSQL backup programs | Keep two binaries. Keep argument parsing, filesystem access, data encoding and database access distinct. |
| `crates/skillogy/` | The `document-archive` program preserves committed regular `SKILL.md` files | Keep the existing command, source IDs, database schema and migration numbers. This program does not establish feature parity with the Python service. |
| `crates/agent/` | Independently locked Rust agent package, moved from `runtime/quantum-agent/` | Keep its package identity, binary names, manifest, lockfile and Work graph inventory unchanged during internal grouping. Root workspace membership is a separate decision under [ADR 0028](../../adr/0028-move-agent-source-without-changing-cargo-ownership.md). |
| `crates/models/` | Proposed | Own Rust model identifier validation and inventory parsing when an independent package is justified. |
| `crates/settings/` | Proposed | Own Rust setting types and pure value validation. Each client retains its file and process environment semantics. |
| [`crates/privacy/`](../../../crates/privacy/src/lib.rs) | Suppress private subprocess diagnostics for the backup and document archive commands. See [ADR 0024](../../adr/0024-isolate-private-diagnostics.md). | Consent and product version resolution remain with the current readers. Separate them only after verifying consent precedence and product version independence. |

A proposed path is not a request to create a placeholder crate. Prefer explicit ownership over a general `common`, `core`, `storage` or `utils` package. Keep each package's API small and make internal modules private by default. Use `src/lib.rs` for a library and `src/bin/<name>/main.rs` for multi-file executables. Use `module.rs` and `module/` for new nested Rust modules. Keep package names in kebab-case, Rust files and functions in snake_case, types in UpperCamelCase and constants in SCREAMING_SNAKE_CASE.

The [agent model-selection source](../../../crates/agent/src/models) groups the
role catalog, authenticated proxy inventory, route validation and selected
role-chain recording. `src/lib.rs` keeps the existing public Rust module paths
for current server binaries and integration tests. The output-token policy and
Quantum model-call middleware remain at their existing paths. This grouping
does not create a separate `crates/models` package or change the embedded role
catalog consumed by the Go launcher.

### Offline data dependencies

Both [backup](../../../crates/backup/Cargo.toml) and
[document archive](../../../crates/skillogy/Cargo.toml) depend on
[privacy](../../../crates/privacy/Cargo.toml) for diagnostics. The privacy
library has no third-party dependencies. It does not parse successful output
or send telemetry.

The Python [telemetry configuration](../../../packages/decepticon/decepticon/telemetry/config.py)
still owns consent precedence and local identity access. Its private
[client metadata module](../../../packages/decepticon/decepticon/telemetry/client.py)
calculates host and version labels without reading consent or identity files.
The Rust [client metadata module](../../../crates/agent/src/telemetry/config/client.rs)
has the same ownership boundary. The Rust
[consent module](../../../crates/agent/src/telemetry/config/consent.rs) owns pure
environment precedence; `config.rs` retains bounded local settings access and
identity gating. Rust and Python pin the telemetry directory on POSIX while
resolving the marker, saved mode, identity and secret; Python preference writes
use the same directory boundary. A configured home symlink remains supported
and is resolved when the home directory is opened. The Go launcher checks only
whether reconsent should be offered and pins the same directory for that marker
lookup on Linux and macOS. All three consume the same opt-out marker
examples. Windows prompt and product readers do not yet guarantee behavior
under a concurrent path replacement. A marker added to the opened directory
after its lookup does not revoke the resolution already in progress; an
initialized sender does not re-resolve consent for each event. These are
remaining P1 boundaries, not
verified guarantees. Each reader retains its existing version fallback. Main-target
[#2484](https://github.com/BitterSecurity/Decepticon/pull/2484) covered an
older Rust source path, so this integration-branch change does not merge it.

The [workspace inventory](../../../crates/backup/src/bin/workspace_backup/offline/inventory.rs)
uses the filesystem and V1 manifest modules. Publication remains in the
[command](../../../crates/backup/src/bin/workspace_backup/main.rs).
The archive's [SQL statements](../../../crates/skillogy/src/snapshot/postgres)
belong to its transaction code. Keep [numbered schema migrations](../../../migrations/document-archive)
separate. The database backup's [V1 row checks](data.md#backup-coverage)
cover `public` only. They do not verify rows in `document_archive`.

## Clients and data

[ADR 0027](../../adr/0027-assign-conversation-data-ownership.md) describes
how to decide whether a missing data guarantee belongs in Quantum Agent,
Decepticon OSS or the local client. Apply it before adding a new owner under
the `crates/agent/` path.

| Current owner | Decision |
| --- | --- |
| `clients/launcher/` | Go host CLI. A future `clients/cli/` rename needs a separate Go module and import review. Preserve the installed command, help text, JSON, exit status and output streams. |
| `clients/tui/` | TypeScript terminal UI. Components render and edit. Client state owns persisted drafts. Keep external file names stable even when internal modules move. |
| `clients/shared/streaming/` | Existing npm package. Verify external imports and package distribution before considering a move to TUI. A single in-tree consumer is insufficient evidence to delete the package. |
| `packages/` | Keep existing Python package names and plugin author interfaces. Maintain v2-only paths. Retire code only after testing replacements and resolving active v3 consumers, with incompatible removals deferred to a major version. |
| `contracts/` | Shared examples for history, settings, privacy and [offline file backups](../../../contracts/backup/README.md). Add format examples for other readers when two independently implemented consumers need them. |
| `model-catalog/` | [Input schemas](../../../model-catalog/schema.py) validate the catalog, overlay and lock document. The [generator](../../../model-catalog/generate.py) reads the lock and verifies the catalog hash only when `overlay.product == "saas"`. For OSS it applies local policy and renders two LiteLLM and two TUI outputs. The two embedded role catalogs have a separate parity test. |
| `config/` | Distinguish authored configuration, generated data and Python programs. A file extension alone does not determine whether a consumer requires the file. |
| `migrations/` | Preserve previously released conversion inputs and SQL numbering. Keep conversion programs independently verifiable. |
| `containers/`, Compose and installers | Treat external paths as compatibility obligations until all consumers are accounted for. |
| `telemetry-gateway/` | Independent schema and service. A change to local consent logic must not require a live gateway. |

## How to add a consumer

For a new history viewer, first run the existing [identity and pagination examples](../../../contracts/history/README.md) against the new reader. If the consumer needs a missing distinction, document that distinction with a synthetic case and verify old readers before changing a response. Keep display names separate from stable identities. A commercial client owns its UI, accounts, billing, organizational policy and private configuration in its own repository.

For a new catalog field, identify the source and every generator output, add a compatibility example, and verify an older consumer's behavior when the field is absent. Do not edit generated copies independently.
