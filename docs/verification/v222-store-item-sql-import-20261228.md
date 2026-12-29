# v2.2.2 Item-only store import: bounded evidence

## Source and scope

The published v2.2.2 stopped writer produced a protocol-2, 400-byte
`store.pckl` with one `langgraph.store.base.Item`, namespace
`("qa", "profile")`, key `user-defined`, JSON value
`{"role":"analyst","active":true}`, and distinct microsecond creation and
update times. The bytes are committed as the #2095 fixture, SHA-256
`c1128e811bcdf75468589aede3fe960fdb06d05da891acdf2fc354e89399ea5e`.
The seven-file stopped source clone is disposable and remains outside the
repository. No user volume is used.

Quantum Agent 0.0.5 stores Items in PostgreSQL `store(prefix, key, value,
created_at, updated_at, expires_at, ttl_minutes)`. Its normal `put` stamps
new times. This conversion validates the exact Item class and five slots,
enclosing namespace/key equality, JSON object, target namespace rules,
nonempty SQL-safe key, and canonical Quantum UTC microsecond timestamps in
order before target writes. Alternate timezone spellings are refused because
the target API normalizes them and cannot return the original string exactly.
It inserts original times with parameters and verifies every SQL row, exact
table cardinality, and a fresh Quantum `Store::get` readback before writing
the receipt. The receipt and imported Item baseline commit in one PostgreSQL
transaction. Later `verify` compares that baseline and the seven source
hashes, while allowing normal Quantum Store put/delete changes to live rows.
A changed, missing, or extra baseline row makes `verify` fail.

Nonempty vectors and retry counters, unknown auxiliary files or shapes,
unrepresentable namespace buckets, and unsupported ops/checkpoints still
fail before target writes. The baseline proves the imported original, not
the integrity or provenance of post-start live Store mutations. That requires
an atomic runtime mutation history or equivalent framework-level evidence.
This does not establish vector/retry conversion, a complete installation
rollback, or full #2034 recovery.

## Verification

All measurements below used only a disposable PostgreSQL 16 container
`pcm-item-sql-20261228`, separate database names and stopped source clones.
The positive input was a **synthetic assembly**: the official published
v2.2.2 three-thread/21-system-seed positive seven-file source, with its empty
`store.pckl` replaced by the official 400-byte Item writer file. It was not
claimed to be a single untouched published volume. The first attempted
source clone included a disabled cron and correctly refused before target
writes (`ops crons is not an empty list`).

An initial debug build revealed that a Rust String cannot be serialized by
`tokio-postgres` as a `timestamptz` parameter; its attempt exited 1 with
`error serializing parameter 3`, before any receipt. The corrected SQL binds
text and casts it server-side. The corrected helper passed the full focused
package suite: 13 unit and 9 integration tests, 0 failures, with two
disposable-DB tests ignored in the default suite. Both ignored tests were
then run explicitly and passed, one measured put/delete and one measured
fresh API readback after PostgreSQL restart. `cargo fmt --check` and
`git diff --check` passed.

On fresh `pcmitem2`, `migrate` exited 0: two readable and one empty thread,
zero unsupported; its internal initial SQL and Quantum `Store::get` readback
passed. A separate `verify` exited 0. SQL counted exactly one live `store`
row, one imported baseline row, and one receipt. The live row had prefix
`qa.profile`, key `user-defined`, value
`{"role":"analyst","active":true}`, creation
`2026-12-27T17:44:05.869648+00:00`, update
`2026-12-27T17:44:05.869652+00:00`, and both TTL columns NULL. Its
`row_to_json` line SHA-256 was
`e767aae25501943e9533d30cdaabdc2ccd314dae41cfcf7b237ad1381b01dd7e`.

The actual Quantum Store API then put `new-key={"post_start":true}` and
deleted the imported `user-defined` key; both API operations/readbacks
passed. Separate helper `verify` exited 0. After restarting PostgreSQL,
a fresh Quantum Store API connection found `new-key` with that value and
found no original live key. Separate helper `verify` again exited 0. SQL
showed the new key only in live `store`, and the original key/value only in
the imported baseline.

On an isolated target database clone, changing the imported baseline value
to `{"role":"corrupted"}` made `verify` exit 1 (`imported Item baseline
differs from SOURCE`). On a separate source clone, replacing the Item value
string `analyst` with same-length `tamper!` made verification against the
untouched positive target exit 1 (`SOURCE differs from migration receipt`).
The original positive source's seven SHA-256 lines matched before and after
all measurements; its sorted manifest SHA-256 was
`eb763d1a9c09d0dc387b3062982957f215d221f47f566b5c080e5b4defec4a38`.
The disposable sources and manifests remain under
`/tmp/pcm-item-sql-20261228-KP8Oie` for review.

This is source-built helper and direct Quantum Store library API evidence.
It is not an exact packaged image, installed launcher, HTTP API, Windows,
real model, or full RC release qualification. Post-start live mutation
provenance remains a separate release gate.

## Custom PostgreSQL search path follow-up

Independent review found that the receipt and imported Item baseline SQL
used unqualified table names. A disposable `pcmitem_searchpath` database
cloned the verified target, then added a `shadow` schema with a counterfeit
receipt (`format_version=9`) and wrong imported Item value. Its role/database
default `search_path` was `shadow, public`. The previous helper's separate
`verify` exited 1 with `migration receipt is missing`, reproducing the
unqualified read. This PR now qualifies every receipt and imported Item
baseline CREATE/INSERT/SELECT with `public.`. Before integration with #2090,
the required behavior for a non-public-only effective search path is prewrite
refusal, not successful migration or verification.

At this branch head, a focused disposable PostgreSQL test called only the
helper's `read_receipt` and `verify_imported_items` through a fresh connection
with `search_path=shadow, public`. It observed the counterfeit unqualified
receipt version 9, then passed both public-qualified checks against the real
seven-file receipt and Item baseline (1/1 test passed). The full migrator
package suite passed again: 13 unit and 9 integration tests, with three
disposable tests ignored by default.

The standalone helper's full `verify` under that same search path still
exited 1 (`migrated target thread is missing`): Quantum `PgMeta::connect`
created empty `shadow.lgs_*` tables and resolved those instead of the three
public threads. This test database now contains those shadow tables and is
not a successful full CLI verification. The #2090 target search-path guard
is measured after rebase below.

The Item JSONB preflight recursively rejects NUL bytes in all string values
and object keys. It also rejects NUL in Item keys and namespace labels before
target writes. The unit test exercises a NUL string value.

## Rebase on current main, 2026-12-29 KST

The three PR #2105 commits were replayed on Decepticon `main`
`64b1e9af26bca25162e4761b95b93c98d115a091`. The Item baseline
inserts and source receipt now share the transaction that marks #2090's
previously durable migration intent complete. The pre-commit target-stop and
source-hash rechecks remain in place. The `public.` SQL qualification remains.

Focused Rust formatting, Clippy with `-D warnings`, the default package tests
(14 passed unit, 9 passed integration), and binary build passed. An ignored
PostgreSQL 16 test on a disposable empty database checked that a mismatched
intent operation ID rolls back both the receipt and Item baseline table; the
correct operation ID commits both and passes Item baseline readback. A second
disposable test confirmed that a custom `search_path` with a shadow table is
refused before public target DDL.

A new stopped seven-file synthetic source used the 21 seed assistant records
from the earlier local disabled-cron fixture, removed its custom assistant and
cron, kept six empty protocol-2 dictionaries, and substituted the published
400-byte Item fixture. It is an assembled test input, not an untouched v2.2.2
user volume. `inspect`, `migrate`, and separate `verify` passed against a
fresh isolated PostgreSQL 16 database. The target had one live Store Item,
one imported Item baseline, one source receipt, and one completed intent.
The source hashes stayed the same. Changing the imported baseline JSON made
`verify` exit 1 with `imported Item baseline differs from SOURCE`.

This local check covers the rebased transaction and source-built CLI. It does
not establish an installed release migration, real user volume recovery,
post-start mutation provenance, or complete rollback.

### Authenticated Store continuation (2026-12-29)

The earlier `verify` result was a source-to-import readback, not authentication
of subsequent live Item changes. QuantumAgent PR #66 adds an HMAC chain over
Store events with a key outside PostgreSQL. This branch pins the framework's
immutable implementation commit `e4cf08c32830a0594a8a1d466cbcd7be0f122535`, activates
the journal before Item import, labels imported rows, seals them against the
verified source manifest digest, and requires that digest during later live
verification. The launcher generates and preserves a separate Store key and
passes it to the server and helper container without putting the key in the
container command line.

On a disposable PostgreSQL 16 target, the helper compiled against that pin.
The existing 16 default unit and 12 CLI tests passed. The source-built CLI's
ten PostgreSQL migration tests passed, including a nonempty published Item
fixture. In that test, normal `migrate` and independent `verify` succeeded;
direct SQL with the same DB credential set `api_batch` and deleted the Item,
then `verify` exited 1 for unsigned mutations. The source bytes were
unchanged. Go tests for launcher config, commands and migration passed; eight
Compose tests passed after restoring the checkout's tracked executable bits
on the PostgreSQL init scripts. This is synthetic source and source-built
code, not an installed OSS upgrade or whole-volume rollback. The QuantumAgent
PR and this Decepticon PR require their final exact-head CI checks before
merge or release.

### Hosted formatting correction

The first rebased head `7c11add5` failed the hosted Rust job at **Check
migration helper formatting**. Its Quantum workspace formatting, check, test,
and lint stages had passed; helper check/test/lint did not run after the format
failure. The local formatting command had covered only the Quantum workspace,
so the earlier formatting claim above did not cover this helper.

After applying `cargo +1.100 fmt` to the helper manifest, the exact helper
`fmt --all --check`, `check --locked --all-targets`, `test --locked
--all-targets` (14 unit and 9 integration passed; 6 disposable tests ignored),
and `clippy --locked --all-targets -- -D warnings` all passed locally. The
format-only correction does not change the measured migration behavior.

### Post-seal source equality check (2026-12-29)

The Store seal authenticates the target event history but receives only a
digest of the source files. It cannot infer the expected Item values from that
digest. The first target equality check ran before writing the receipt and
sealing the journal. A write during that gap could therefore become part of a
validly signed but source-divergent baseline. Migration now repeats the strict
target equality check immediately after sealing, before its final independent
`verify`. A write before sealing fails source equality; a write after sealing
fails authenticated journal verification. Rust formatting and diff checks
passed for this correction. A source-built helper on a disposable PostgreSQL
16 target passed the focused nonempty Item spoof test and the full Python
migration integration file (10/10). The first full run hit the cloud's root
disk limit while creating many test databases; rerunning with the disposable
database and temporary files on `/dev/shm` passed all ten tests. The test
container and its data were removed afterward.

The first hosted run on this branch's updated dependency pin passed Python
and other jobs but failed eight Rust assertions: seven legacy tool error tests
compared the old Python validation wording, and the WorkV1 pin fixture still
contained the pre-upgrade manifest digest. The assertions now check the tool
name, rejected field and validation meaning, and the fixture pin is recomputed
from canonical manifest JSON. Exact-head hosted rerun is pending. Changing
the WorkV1 pin still requires a separate old-Work resume qualification before
the RC release.
