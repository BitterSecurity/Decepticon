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

## Check an explicitly supplied API Thread

After reviewing the private inventory, an operator may check **one supplied**
Work ID and API Thread UUID without changing either store:

```sh
cargo run --locked --manifest-path migrations/work-threads/Cargo.toml --bin work_thread_readback -- \
  --source /path/to/stopped/state/engagements/index.sqlite \
  --work-id work-00000000-0000-4000-8000-000000000001 \
  --thread-id 00000000-0000-4000-8000-000000000002 \
  --api-origin http://127.0.0.1:2024 \
  --token-file /path/to/private/api-token
```

The helper re-inventories the stopped v10 source, requires an existing Work ID
and no inventory findings, then sends only authenticated `GET /threads/{id}`
and, if that succeeds, `GET /threads/{id}/state`. It reads the token from a
small regular file; command arguments and output contain no token. The origin
must be HTTPS or loopback HTTP without credentials, a path, query or fragment.
The HTTP client does not use a proxy or follow redirects, and it bounds each
response. Source-file hashes must still match after the requests. Stop every
Work writer before this check, just as for the inventory.

The report distinguishes 401, 403, a readable Thread and `not_visible_or_missing`
for 404. Quantum Agent may return 404 for either absence or a record hidden by
an authorization filter. A readable Thread followed by an unavailable state
is reported separately. A 200 state with no checkpoint is
`no_checkpoint_visible`, **not** proof that the conversation is empty: the
pinned Quantum Agent API can emit that state when the graph is unavailable.
Mismatched IDs, invalid JSON, redirects, unexpected status codes and oversized
replies fail the check. A Thread and its state are separate reads, not one
atomic snapshot.

Every result remains `api_thread_mapping: "unverified"` and
`account_isolation: "unverified"`. WorkStore never created the target API Thread
record. Visibility does not establish that its messages, approvals, run events
or checkpoint correspond to this Work. The OSS API token currently maps to one
`decepticon-operator`, and this command cannot prove independent account
ownership or a cryptographic server identity from the URL. It produces no
migration receipt and never retires source rows. Keep the report private.

Only v3 WorkStore schema v10 is read. Earlier v3 schema versions are refused;
this command must not open the original with `WorkStore::open` to upgrade it.
The v2 Python package and its user data remain outside this conversion. Both
older data and all unmatched v3 Work records must remain available until
separately verified conversion paths exist.

The source schema and ID distinction are recorded in
[ADR 0027](../../docs/adr/0027-assign-conversation-data-ownership.md). This
tool does not change the running v3 product, its Docker images, or public API.

The qualification check uses the actual product `WorkStore::open` v10 writer
and official Quantum saver to produce a stopped private SQLite/WAL fixture. It
then reads that exact copy with both migration binaries, checks their SHA-256
before and after, and checks that the source database and WAL stayed unchanged:

```sh
python3 tests/qualification/verify_work_thread_readback.py
```

The script creates its own disposable source; it does not select a preexisting
test database or contact a deployed service. Its authenticated API replies
come from a loopback fixture and prove the CLI's read-only behavior, not
ownership or completeness of an operator's real API Thread.
