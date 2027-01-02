# Work and Thread inventory

This command examines a **stopped** v3 WorkStore SQLite v10 database before a
separately reviewed Thread migration. It does not migrate, delete, checkpoint,
update, or identify any API Thread. It is an independent Rust command because
the source database must never be opened through `WorkStore::open` (which can
create directories and migrate schema), and the product agent must not gain a
new startup dependency on this preparation step.

```sh
cargo run --locked --manifest-path migrations/work-threads/Cargo.toml --bin work_thread_inventory -- \
  --source /path/to/stopped/state/engagements/index.sqlite
```

The command requires v10 and the tables it reads. It copies `index.sqlite`
and present `-wal` and `-shm` files into a private temporary directory, then
uses a read-only, query-only SQLite connection against that copy. Hashes of the
original database and sidecars must match before copying, after copying, and
after the query; a rollback journal, symlink, missing table, invalid version,
or changed source fails closed. **Stop every Work service and writer first.**
Byte comparison detects many concurrent changes but cannot create an atomic
snapshot of a live writer or prove a process is stopped.

The JSON contains the exact source-file hashes, Work IDs, counts of product
ledger rows, the existence and revision of each unsent Work draft, and separately
named `legacy_intake_conversation_id` and
`legacy_checkpoint_thread_id` values. It omits titles and draft text. Every
Work has `api_thread_mapping: "unresolved"`; 101 or more rows are all read,
without title search or a client page limit. The legacy UUIDs were generated
inside WorkStore and are **not** evidence of an API Thread record.

The report counts every SQLite user table, including saver manifest entries,
and flags unexpected tables, unlinked rows, and foreign-key violations for
review. A report with `source_needs_review: true` cannot pass even the proposed
mapping field comparison. Treat the report as private local data: its Work IDs,
legacy IDs and source fingerprint must not be published in a PR. Draft content
is neither selected nor hashed by this inventory.

`compare_readback_fields` is a pure preparatory check for a later migration.
It requires the exact source fingerprint, Work ID, target server, account,
Thread UUID and a matching read-back. It does not authenticate the read-back,
write a migration receipt or mark data as moved. A matching field comparison
is **not** a verified migration receipt. A later step must query the
authorized Quantum API, preserve product approval and checkpoint attestations,
record a durable receipt, and re-read the target before any old record is
retired. A missing or inaccessible target is distinct from an empty Thread.
The current single-operator OSS token cannot demonstrate isolation between
separately signed-in accounts.

The source schema and ID distinction are recorded in
[ADR 0027](../../docs/adr/0027-assign-conversation-data-ownership.md). This
tool does not change the running v3 product, its Docker images, or public API.
