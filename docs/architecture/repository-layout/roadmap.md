# Change sequence and decision register

[Layout index](README.md)

The package map describes ownership. This register lists the evidence needed to change a boundary. Each item should be reviewable on its own. Numbers identify work, not releases.

## Target map

Paths marked proposed describe decisions still under review. The other entries
show source ownership in this revision. A directory move does not establish a
new external package or a data migration.

```text
Cargo.toml                       virtual workspace and shared product metadata
Cargo.lock                       resolution for root members
crates/
  agent/                         independent agent workspace (interim stage)
    Cargo.toml                   unchanged package identity and dependency pins
    Cargo.lock                   independent dependency resolution
    src/                         agent implementation and process entry points
      models/                    model selection source; existing Rust module paths remain
        catalog.rs               role assignments and provider preferences
        inventory.rs             authenticated LiteLLM route inventory
        route.rs                 configured model route validation
        provenance.rs            selected role chain recording
      tool_output/               tool-output detector and quarantine source
        injection_detector.rs    recorded pattern matching and token neutralization
        prompt_injection_shield.rs secondary quarantine middleware
        untrusted_output.rs      primary quarantine middleware and audit record
  backup/src/bin/
    workspace_backup/
      main.rs                    command coordination and publication
      cli.rs                     operands and display
      offline/
        filesystem.rs            descriptor-relative access and metadata
        inventory.rs             tree traversal, byte hashes and bundle verification
        manifest.rs              V1 archive encoding
    quantum_checkpoint_backup/
      main.rs                    backup, inspection and restore
      cli.rs                     operands
      postgres.rs                database access
      manifest.rs                versioned snapshot data
  skillogy/src/
    main.rs                      existing document-archive command
    source_id.rs                 source identity
    snapshot.rs                  original document comparison
    snapshot/
      git.rs                     committed sources
      git/object_id.rs           Git object format and revision IDs
      manifest.rs                exact path inventory
      postgres.rs                transaction coordination
      postgres/
        copy.rs                  binary-safe COPY row encoding
        receipt.rs               post-commit response checks
        compare.sql              compare stored originals
        record_copy.sql          record provenance for a copy
        store.sql                store an original revision
  models/                        proposed Rust data types and validation
  settings/                      proposed Rust setting types and parsing
  privacy/src/lib.rs             private diagnostics for offline data utilities
clients/
  launcher/                      current Go module and host CLI
  cli/                           proposed rename of launcher/
  shared/streaming/              existing npm package
  tui/src/
    components/                  editing and rendering
    settings/                    local environment file and process overrides
    state/                       local drafts and view state
      composerStorage.ts         draft encoding and edit conflicts
      draftFiles.ts              private writes and recovery files
      checkpoints.ts             saved message and revision validation
      threadPages.ts             conversation page bounds and offsets
contracts/                       shared data examples by subject
packages/                        Python distribution and compatibility
migrations/                      conversion programs and historical SQL
model-catalog/                   reviewed catalog and overlay inputs
  schema.py                      input types and validation
  generate.py                    policy application, rendering and drift checks
config/                          settings and existing provider integrations
containers/                      existing image definitions
telemetry-gateway/               independently managed telemetry service
docs/adr/                        durable decisions
docs/architecture/               implementation and ownership records
tests/                           cross-package compatibility
benchmark/                       separately measured workloads
scripts/                         repository maintenance
```

Additional existing directories keep their current owners. No new service, dependency or public package follows from a directory name.

## Independent work items

| ID | Scope | Required before approval |
| --- | --- | --- |
| D1 | Document ownership, version policy and compatibility | Verify paths, mark proposals, distinguish supported interfaces from implementation details |
| B1 | Separate offline file access from manifest encoding and publication | Compare V1 data with the prior binary and the independent reader. Exercise existing destinations and interrupted writes. |
| C1 | Move local draft persistence into TUI state | Keep disk paths, bytes, permissions, editing behavior and reload semantics. Use isolated fixture homes. |
| V1 | Resolve development-version differences | Recheck existing version work. Verify unstamped, standalone and release displays in every supported consumer. |
| P1 | Evaluate privacy extraction | Compare both readers against consent fixtures. Check disabled identity creation and product version independence. |
| M1 | Review model data ownership | Regenerate existing outputs without drift. Verify separately embedded data and old readers. |
| S1 | Review settings extraction | Preserve documented differences between environment readers. Require a concrete second consumer or separate test boundary. |
| H1 | Reconcile stored conversation identities | A stopped-v3 inventory and explicit authorized Thread read-back are preparation only. Prove account isolation, retained drafts and migration of prior records before cutover. Keep unmatched data intact. |
| B2 | Review snapshot coverage | Check each claimed schema after restore, including any non-public schema, before broadening coverage. |
| C2 | Review client directory and package names | Inventory module imports, external consumers, package contents and previous client compatibility. |
| E1 | Formalize external contracts | Review the API decision record and compatibility policy. Verify an independently versioned consumer. |
| A1 | Move agent source under `crates/` | Preserve Cargo manifest, lockfile, graph pin, package and binary names. Update every build and test path consumer. Root workspace unification requires separate saved-Run compatibility evidence. |

## Extension rules

A new module names the data it owns, who reads it and how old readers behave. Add a private module before exposing a crate. Put wire examples in the contract directory only when the format is shared. Introduce a versioned API or event directory only once the corresponding proposal is accepted. Require round-trip examples for new persistent formats. Never expose unsubmitted input or locally stored preferences to another consumer by default.

Keep private integrations in their own repositories. An API compatibility review should be possible with synthetic examples alone. Public examples must contain neither real accounts nor internal service addresses.
