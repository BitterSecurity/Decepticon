# Python checkpoint prewrite intent, 2026-12-28

Issue [#2034](https://github.com/BitterSecurity/Decepticon/issues/2034) and the
v3 recovery gate [#1254](https://github.com/BitterSecurity/Decepticon/issues/1254)
remain open. A target database can be created and populated before the old
helper writes `decepticon_python_migration_receipt`. If that process stops,
the next launcher sees a database without a receipt. It cannot infer that the
rows are a fresh Quantum installation. Merged launcher PR
[#2084](https://github.com/BitterSecurity/Decepticon/pull/2084) detects a table
named `decepticon_python_migration_intent` and refuses a Declined decision
when it exists.

The helper first checks the stopped seven-file source and empty target. It then
commits one `public.decepticon_python_migration_intent` row before PgMeta,
PgSaver or PostgresStore creates any public runtime table. The explicit schema
matches the launcher's marker probe even when a connection changes
`search_path`. The row contains the ordered
source file names, sizes and SHA-256 values, a SHA-256 of their JSON manifest,
the PostgreSQL cluster system identifier, database OID/name, a random operation
identifier, and a pending flag. The helper refuses a target whose public tables
are no longer empty, including an intent-only partial migration. It does not
delete or replay partial rows.

The helper checks `fsync=on` and sets `synchronous_commit=on` for the intent
transaction. After source and target verification, it creates the final receipt
and marks the matching intent complete in one PostgreSQL transaction. A crash
before that transaction commits leaves a pending intent and no successful
receipt. A successful `verify` requires a complete intent, matching source
manifest and current PG identity when an intent exists. Existing complete
receipts from older source-built helpers without an intent keep their full
source/target verification path; an absent intent does not turn a missing
receipt into success.

The default Compose service uses `postgres:17-alpine` with
`POSTGRES_USER=decepticon`, and the helper connects as `decepticon` to
`decepticon_quantum`. The [official PostgreSQL image](https://hub.docker.com/_/postgres)
creates `POSTGRES_USER` as a superuser on a fresh volume. An existing or
externally managed PostgreSQL role may have different privileges. The helper
queries [`pg_control_system()`](https://www.postgresql.org/docs/17/functions-info.html#FUNCTIONS-INFO-CONTROL)
before creating the intent and fails with an explicit identity-access error
if the role cannot read it; no target DDL has occurred at that point. The
disposable SQL prototype used PostgreSQL 16's default superuser. The actual
Compose 17 role remains unmeasured. PostgreSQL 16's default function grant lets
a newly created login role call `pg_control_system()`; role name or lack of
superuser status alone is therefore not a denial test.

The launcher from merged PR #2084 holds a local migration lock across its start
decision, and the helper refuses a target with another PostgreSQL client
session at its initial empty-target check. This PR adds the same session check
after target verification, before receipt commit, plus another source hash
check. Those checks cannot exclude a client that connects between checks or
an external PostgreSQL writer that ignores the launcher's local lock. A
database shared with external writers is outside this receipt guarantee;
installed-flow tests must keep the source and target stopped throughout the
migration.

## Measured SQL prototype

An isolated `postgres:16-alpine` container from image `e7642ac3e515`, with a
128 MiB tmpfs data directory and a synthetic `decepticon_quantum` database,
returned a cluster identifier, DB OID, `fsync=on` and
`synchronous_commit=on` from the planned identity query. A transaction that
created and inserted the intent then rolled back left `to_regclass(intent)`
null. The same transaction committed left one pending row. With that row
present, a transaction that created the receipt and set the intent complete
then rolled back left the receipt absent and the intent pending. Repeating and
committing left the receipt present and the intent complete. Every `psql`
command exited 0. The disposable container was stopped and removed; no named
volume was created.

The Rust helper at PR head `9dd64715d1556292856885a746878311a8847d2e`
also passed the shared-slot focused migrator binary unit suite: 12 passed,
0 failed, 1 ignored. The ignored test was then run explicitly against a new
`decepticon_intent_test_*` database in a separate disposable
`postgres:16-alpine` container with a tmpfs data directory. It passed 1/1 in
0.51 seconds. The test checked pending intent refusal, rejection of a wrong
operation ID without a receipt, atomic receipt/completion commit, and refusal
of a modified source manifest. The container was removed. This executes the
actual Rust/PostgreSQL path, while the SQL prototype above remains separate
evidence. `rustfmt`, `git diff --check`, and offline no-dependency Cargo
metadata parsing also passed. The test role was the container's superuser.

A separate disposable `postgres:16` database granted a login role schema
creation but revoked `pg_control_system()` execution from `PUBLIC`. The role's
`has_function_privilege` returned false. The focused ignored Rust test
`intent_refuses_revoked_target_identity_privilege_before_ddl` passed 1/1;
the target had zero public tables afterward. A first attempt with the default
function grant had passed the identity query and created one intent table,
which exposed the incorrect test assumption; that disposable container was
removed. Neither attempt used an actual Decepticon source or entered the
full migration command, whose assistant-version prewrite gate still refuses
the official v2.2.2 source before target access. Both disposable containers
were removed.

After launcher PR #2084 merged, this branch was rebased onto Decepticon
`main` `a36d5efa0fbb098f66b4102348706a70a45f9628`. The migrator now uses
the exact Quantum Agent 0.0.5 Git revision `99b31c2fd208fe1a0698f0816fdffe507bca2af3`.
Its complete local package suite passed 12 unit and 8 integration tests, with
the two PostgreSQL tests ignored by default. Both ignored tests were then
run explicitly against separate databases in a new disposable PostgreSQL 16
container: 2 passed, 0 failed. The successful intent/receipt database had
two public tables; the database with `pg_control_system()` execution revoked
had zero. That container was removed. This proves the actual Rust intent and
receipt functions on the new dependency pin, not an installed launcher or
process-kill recovery path.

After Item-slot preflight PR #2095 merged, this branch was rebased again onto
`main` `e8029fd170b3ec13c2c16c15dcfa7aae8a24a9e4`. The combined focused
migrator suite passed 13 unit tests with two PostgreSQL cases ignored by
default and 9 integration tests. The same two PostgreSQL tests passed 2/2
against separate disposable PostgreSQL 16 databases after this rebase. The
source build includes the #2095 preflight but no Item-row import; a nonempty
Item source is still refused before target writes.

## Exact packaged helper, stopped synthetic source

The source at `59907729d75fdb28645cc76ce0b90c5c93cfca7f` produced
`decepticon-quantum-agent:pr2090-599077`, image ID
`sha256:dd51a8f8c28ff28610909af75e2a23ccf32fa17c03cc1c607daa73e1982e6898`.
The Docker build exited 0 through the shared build slot. The test unpacked a stopped,
synthetic seven-file v2 source into a disposable read-only bind mount and used
the packaged `/usr/local/bin/python_checkpoint_migrate` against PostgreSQL 16
on disposable tmpfs. In one database, packaged `migrate` and `verify` both
exited 0; the intent was complete, the receipt existed, and all seven source
file hashes were unchanged.

In a separate database, a PostgreSQL event trigger delayed the first runtime
`CREATE TABLE` after the committed intent. The helper container was forcibly
stopped (exit 137). After the test-owned PostgreSQL client session drained,
the target held exactly two public tables:
`decepticon_python_migration_intent` and `lgs_migrations`. The intent was
pending and the receipt absent. Retrying the packaged helper exited 1 with
`target database already has tables; migrate only into an empty database`.
The public table list and intent row were identical before and after retry;
all seven source hashes were unchanged. The test-owned containers were removed.
The synthetic source and compact receipt were kept temporarily under
`/tmp/dc-intent-pkg-tevc20fs` and later cleaned. A separate packaged-helper run used
`postgres:17-alpine` image
`sha256:84962f84a57fd2e6333de040999ad81cb6497e10bbf428579955fec06c5db325`
with the default Compose role/database names (`decepticon` and
`decepticon_quantum`). Packaged `migrate` and `verify` both exited 0, the
intent was complete and the seven source file hashes were unchanged. Its
test-owned container was removed. These runs prove the helper's marker and
refusal at one controlled crash stage and the Compose 17 role path; they do
not prove the installed launcher's choice flow, an actual host power cut, or
full rollback.

## Nondefault PostgreSQL schema boundary

Independent review found that `require_empty_target` inspected only `public`
tables while the Quantum metadata and Store code issues unqualified table SQL.
In a disposable `postgres:17-alpine` database with `search_path=custom,public`
and an existing `custom.sentinel` row, the previous packaged helper returned
`migrate` exit 0. It created thirteen Quantum tables in `custom`, put its
intent and receipt in `public`, left the sentinel value 73, and left all seven
source hashes unchanged. This is an incorrect empty-target success on an
already populated external database; it does not prove that every possible
existing table would survive. The test-owned container was removed.

The helper now requires the effective schema list to be only `public` and the
configured path to be the PostgreSQL default (`"$user", public`) or `public`
before the empty-target check, and applies the same requirement to `verify`.
An existing schema named for the current user also causes refusal. The
disposable PostgreSQL 16 custom-path ignored Rust test passed 1/1 with zero
public tables and no intent created. The local current-source unit suite
passed 13/0/3 ignored, integration passed 9/0, and Clippy with `-D warnings`
passed. The revised exact-source Docker build exited 0 and produced
`decepticon-quantum-agent:pr2090-search-path`, image ID
`sha256:63c30434b5aaf97abdcad2830095ad3397792e01b0d7a4ae39c36f36dc99bf6b`.
The source file SHA-256 was
`75a9dca4a520f2b6d6dbca5dfa597eb06c40c34b21097de2b9c044646be66ffe`
at build and after the packaged tests.

With the revised image, a disposable PostgreSQL 17 Compose-role database
and read-only seven-file source returned packaged `migrate`/`verify` exits
0/0, a complete intent, and unchanged source hashes. Changing that database's
path to `custom,public` made the next packaged `verify` exit 1 with the
explicit `search_path` refusal. A second disposable database began with
`custom.sentinel(73)` and `search_path=custom,public`; packaged `migrate`
exited 1 before any target table or intent was created. The table list
remained only `custom.sentinel`, its value remained 73, and the source hashes
were unchanged.

The revised image also repeated the separate controlled kill after intent
commit. The helper container exited 137; after the PostgreSQL client drained,
the target retained pending intent plus `lgs_migrations` and no receipt.
Retry exited 1 on the nonempty target. Table names, intent row and all seven
source hashes matched before and after retry. The test-owned containers were
removed; the read-only source clone and receipt were kept temporarily under
`/tmp/dc-intent-pkg-v62sl54m` and later cleaned. Existing external installations with a custom
path must be reviewed; this unit does not relocate their data.

After unrelated install-guide PR #2111 merged, this branch was rebased onto
`main` `2b567789abf2c7ed460b7ce0af6b0b70de383018`. The migrator source
patch between each respective base and this branch stayed byte-identical
(SHA-256 `c71194866703095695503fe989a9beffc79540596736e080546e3bc46430b0d9`),
and the Dockerfile, runtime, migrator and packaged skills tree IDs match the
tested source. The changed main paths were only three README files and
`docs/setup-guide.md`; no runtime or Docker input changed.

## Paired launcher and image, one controlled restart

An additional fresh, synthetic stopped v2.2.2 clone used a diagnostic launcher
from the unchanged launcher source tree
`84c0b300bee50c5d25ab1af16b874a3f3be5cd1b`. Its embedded version was
`intent-0506c2e` and binary SHA-256 was
`bfc070391848bb4ca9f4a7bf30649d0f7711b3e277497edad2c04a8af27a0f50`.
Only the test clone used a matching local tag for the exact image
`sha256:63c30434b5aaf97abdcad2830095ad3397792e01b0d7a4ae39c36f36dc99bf6b`;
no existing tag was overwritten. The test-owned project was
`dcrollbackintent2090a`, separate from earlier six-volume replays.

During `decepticon migrate` Yes, a test-owned DDL trigger paused the helper
after its intent commit and before the first runtime table. Killing that
helper produced container exit 137 and launcher exit 1. The same PostgreSQL
volume was restarted after its sleeping test backend was cancelled. It retained
one public intent table with one pending row, no receipt and an unchanged
empty acknowledgment file. Launcher No retry exited 1 because the target had
existing tables; Yes retry exited 1 because the intent was incomplete and
required preservation of the original and partial target. The target marker
state and all seven original source hashes were unchanged after both retries.
The test-owned container, network and four volumes were removed after a final
read-only capture; compact evidence and source SHA-256 manifests were kept at
`/tmp/decepticon-intent-launcher-2090-receipt/` and later cleaned. This measured one installed
launcher-to-image choice/restart path with a diagnostic version, not a
downloaded release candidate or a host power cut.

Old-source restore, Windows power-cut, same-named storage replacement, and
other installed launcher recovery stages have not been measured. A past helper's
marker-negative partial target remains ambiguous
and must be preserved for manual review. The intent does not prove source
quiescence, external target writer exclusion, or full installation rollback.

## Requalification after version and telemetry changes on main

Unrelated PR #2101 changed the Quantum image Dockerfile and runtime Cargo inputs,
so the previous image is not evidence for the rebased branch. This branch was
rebased onto `main` `07b2fa689be8b2578caf5533ab03fbccb828bf46` at
`9fff0df8fa0494c5dfa0446f018c830ece03d611`. The migrator source patch
against the respective base remained byte-identical, SHA-256
`c71194866703095695503fe989a9beffc79540596736e080546e3bc46430b0d9`.
The new shared-slot Docker build exited 0 and produced
`decepticon-quantum-agent:pr2090-2101`, image ID
`sha256:3285a1241c2e2290526e2adf6d7ce1209e7327694f145d5ad744caa0a12cd66c`.
Its embedded `DECEPTICON_VERSION` is `2.2.2-dev`.

The previous temporary fixture had been cleaned, so these tests used a new
isolated seven-file source serialized by the cached published v2.2.2 LangGraph
image's Python writer. Its archive SHA-256 is
`4a29a56bddb8ab96252cfbb93840236496c23f2046bec48dba00ae76c2d5e243`;
the source and individual file hashes are retained at
`/home/catow/.local/state/storage-maintenance/2090-2101-replay-20261228`.
No existing installation volume or source was used. Against disposable
PostgreSQL 17 with the Compose role/database names, the exact image's packaged
`migrate` and `verify` exited 0/0, the intent was complete, and all seven source
hashes were unchanged. A later `verify` with `search_path=custom,public` exited
1. In a second PostgreSQL 17 database that already had
`custom.sentinel(73)`, the custom-first path made `migrate` exit 1 before any
target DDL; the table list remained only that sentinel, its value remained 73,
and source hashes were unchanged.

A third disposable PostgreSQL 16 run paused the first runtime DDL after intent
commit. The packaged helper exited 137 when stopped. The target then held the
pending intent and `lgs_migrations` only, without a receipt. Retry exited 1;
the two table names and intent row matched before and after, and the seven
source hashes remained unchanged. The test-owned containers were removed.
These are packaged helper and one controlled process-kill measurements, not a
downloaded release candidate or full rollback qualification.

The same exact image was paired with a source-built diagnostic launcher from
this branch's launcher tree, version `intent-2101`, binary SHA-256
`a80a485f5ffc9b94b96a3d271df9f4978eb7a93260f604d90b51f71b122c98c7`.
The new synthetic Compose project `dcrollbackintent2101a` started only its
PostgreSQL service. Its seven-file source was mounted read-only. During the
first `decepticon migrate` Yes, a test-owned DDL pause let the helper commit
the intent before it was killed: helper exit 137 and launcher exit 1. Restarting
the same PostgreSQL volume retained one public table, the pending intent, with
no receipt. The acknowledgment file was still `{}`. Launcher No retry exited
1 on existing target tables; Yes retry exited 1 on the incomplete intent and
instructed preservation of both stores. Target table/intent state and all seven
source file hashes matched before and after the retries. The compact fixture,
launcher, logs and hashes remain under the storage-maintenance path above.
The test-owned container and network were removed; PostgreSQL volume
`dcrollbackintent2101a_postgres_data` is retained temporarily for review.
This verifies one installed launcher choice/restart path for the source-built
diagnostic pair. It is not a published installer or an actual power cut.
