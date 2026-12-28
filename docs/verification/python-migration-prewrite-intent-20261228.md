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
The Docker build exited 0 through the shared build slot. Only this document
changed in the worktree after that build. The test unpacked a stopped,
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
The synthetic source and compact receipt remain under
`/tmp/dc-intent-pkg-tevc20fs` for audit. A separate packaged-helper run used
`postgres:17-alpine` image
`sha256:84962f84a57fd2e6333de040999ad81cb6497e10bbf428579955fec06c5db325`
with the default Compose role/database names (`decepticon` and
`decepticon_quantum`). Packaged `migrate` and `verify` both exited 0, the
intent was complete and the seven source file hashes were unchanged. Its
test-owned container was removed. These runs prove the helper's marker and
refusal at one controlled crash stage and the Compose 17 role path; they do
not prove the installed launcher's choice flow, an actual host power cut, or
full rollback.

Old-source restore, Windows power-cut, same-named storage replacement, and
installed launcher retry have not been measured. A past helper's
marker-negative partial target remains ambiguous
and must be preserved for manual review. The intent does not prove source
quiescence, external target writer exclusion, or full installation rollback.
