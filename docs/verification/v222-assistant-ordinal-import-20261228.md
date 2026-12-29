# v2.2.2 assistant version ordinal import qualification

This is a scoped [#2034](https://github.com/BitterSecurity/Decepticon/issues/2034)
data preservation unit. The published v2.2.2 writer appends duplicate system
version 1 rows on restart. The old migrator rejected these rows because its
target keyed versions only by `(assistant_id, version)`. The pinned Quantum
Agent revision from [#2086](https://github.com/BitterSecurity/Decepticon/pull/2086)
adds an absolute `ordinal` to that key. The migrator now decodes every system
and supported custom current row, keeps the absolute index of each source
version row, writes it in a transaction, and checks each target payload and
ordinal before the receipt. Unsupported graph IDs, orphan versions, malformed
JSON/timestamps, and unconverted runs/crons/store records remain prewrite
refusals. Recursive JSONB preflight also rejects NUL in assistant strings or
object keys, including nested config, context and metadata, before connecting
to the target. The receipt reads and writes explicitly use the `public`
schema.

The target API sorts versions by `version DESC, ordinal ASC` and selects the
lowest ordinal for `set_latest`. Initial strict live readback rejects a new
same-version row inserted before or between source ordinals; a later append
can retain the source order. A normal framework update may add a new higher
version and advance the current row while all imported rows remain intact.
The migration writes an imported assistant baseline in the same transaction
as the seven-file receipt, after strict initial live readback. The latest WIP
shape stores only row keys, absolute ordinals and canonical payload SHA-256
digests; the earlier pre-digest image stored full assistant JSON and can retain
configuration secrets after live deletion.
Later `verify` compares the unchanged source with that baseline, while normal
live Quantum assistant edits and deletions are allowed. Older receipts without
this baseline continue using the earlier strict live check.

## Disposable PostgreSQL 16 measurements

The task branch was rebased onto Decepticon main
`30c70fdff3889ec14736b073bd3583a26469c95d`, including exact Quantum
source/lock pin `99b31c2fd208fe1a0698f0816fdffe507bca2af3`. A local
`postgres:16-alpine` container `decepticon-assistant-ordinal-qa-20261228`
held only disposable databases. The focused migrator test build produced
`debug/python_checkpoint_migrate` SHA-256
`26ab4c954c2f67e8988c10e62d2df9dc2cca8f3b5cdb2780285007d1f249fe94`.
No customer source or operational PostgreSQL database was accessed.

| Stopped published source | Current row hash parity | Version row/absolute ordinal hash parity | Source SHA-256 after migration | Result |
| --- | ---: | ---: | --- | --- |
| One restart | 21/21 | 32/32, including 11 duplicate keys | All seven unchanged | `migrate` exit 0; separate receipt `verify` exit 0 |
| Two restarts | 21/21 | 43/43, including 22 duplicate keys | All seven unchanged | `migrate` exit 0; separate receipt `verify` exit 0 |
| Official custom rollback | 22/22; custom current version 1 | 34/34; custom version 2 remains historical | All seven unchanged | `migrate` exit 0 |
| Official modified system default | 21/21 | 44/44 | All seven unchanged | `migrate` exit 0 |

The row comparison independently read `lgs_assistant` in insertion order and
`lgs_assistant_version` in absolute ordinal order from PostgreSQL, then
compared normalized complete JSON row SHA-256 with the read-only source
catalog. It did not infer parity from the migrator's success message.

The exact pinned `PgMeta` API was exercised against clones of the 21/43
target. On a clone with three different version 1 names, `assistant_versions`
returned the three rows in source ordinal order and `assistant_set_latest(1)`
selected the first. On another clone, `assistant_update` appended version 2;
the API returned version numbers `[2, 1, 1, 1]`, and a separate migration
receipt `verify` still passed. A clone with an extra version 1 row at ordinal
`-1` and another clone with an inserted row between source ordinals at `10`
failed verification with `version order differs from SOURCE`. A clone
missing original ordinal 0 failed with `version set differs from SOURCE`.
The original 21/43 target still passed `verify` with 43 rows after those
clone-only mutations. Those front/middle/missing-row refusals used the
pre-baseline receipt and demonstrate the initial/legacy live check; they are
not claims that the new baseline mode authenticates later live edits.

With the new receipt shape, a fresh stopped 21/43 source migrated and then
verified with one row containing seven source hashes and 21 full imported
assistant baselines. On a clone, pinned `PgMeta::assistant_delete` removed one
live assistant and its three versions (20 current/40 version rows remained),
yet `verify` passed against the unchanged baseline. On another clone,
`assistant_update` appended version 2 and `verify` passed before and after a
PostgreSQL container restart. A clone with a changed baseline name failed
`verify` with `imported assistant baseline differs from SOURCE`. A separate
seven-file source copy with one changed byte failed with `SOURCE differs from
migration receipt`; the original seven source hashes stayed unchanged. The
pre-baseline receipt target still passed the new helper's legacy strict path.

At the current unmerged #2099 source, a synthetic seven-file source with a
NUL inside a nested assistant config key returned `migrate` exit 1 with
`assistant JSON contains NUL unsupported by PostgreSQL JSONB`. The disposable
PostgreSQL 16 database `pcm_nul` had zero public tables before and after the
attempt. All seven source SHA-256 values were unchanged; the ops-file hash was
`c5ac60a066712e06f525812947fe864048e40284c04b32be94caeebac0ee6027`.
The tested helper binary SHA-256 was
`fc7d664c5f9f5911bc36dfae898b26575dbcb65c82e6adf94c7cd77bbfb845d7`.
This proves a prewrite refusal for this assistant shape, not a complete
PostgreSQL input domain proof.

A live assistant's deletion provenance is not recorded by the Quantum API.
The new baseline proves the imported rows were checked and retained in the
receipt, but it cannot distinguish a legitimate API deletion from direct SQL
deletion after migration, or certify every later live assistant state. A
framework mutation journal or equivalent authenticated provenance would be
needed for that stronger guarantee. This limitation blocks any claim of
complete post-start live-data integrity.

The existing #2075 opaque archive/verify/export tool ran on the stopped
21/43 source. Each command passed with manifest SHA-256
`9d2b2dfee21a35bb93e0d5b940555f07c6ebc56b81b6466a0920f92233f4b522`,
and all seven exported file hashes equaled the source. This is a file-level
rollback artifact, not a complete installed application rollback.

The exact pinned focused Rust package tests passed 15 unit and 10 CLI checks,
including recursive JSONB NUL preflight and its no-target-connection path;
three PostgreSQL API tests are explicitly ignored in the default suite and
each passed when invoked against its disposable clone. Focused Clippy with
`-D warnings` passed. These results are local. A full release image, installed
`decepticon migrate` flow, actual Quantum server startup/restart and user
resume have not been qualified by this unit. #2034 remains open for cron,
run, store/vector/retry and complete upgrade/rollback paths. The later #2090
intent changes, including its target schema/search-path preflight, must be
integrated and retested on the exact merged image
before any RC qualification.

## Rebased #2099 measurement, 2026-12-29 KST

The isolated branch was rebased onto main `64b1e9af`, including #2090 target
intent and #2095 store preflight. The published-v2.2.2 two-restart source
was copied into a disposable directory. All seven SHA-256 values were unchanged
after migration. On a fresh PostgreSQL 16 target, `migrate` and a separate
`verify` each exited 0. Independent catalog-to-SQL comparison matched every
current assistant payload hash (21/21) and version payload hash, ID, version,
and absolute source ordinal (43/43). The receipt held seven source hashes and
21 assistant baselines; the target intent was completed. The pinned Quantum API
returned three duplicate version-1 rows in source order and selected the first
match on a disposable target clone.

Seven synthetic sources with an unknown ops collection, orphan version,
nonempty cron, run, store, vector, and retry each exited 1 before target DDL;
each fresh target kept zero public tables and each source kept its seven file
hashes. The pending-intent/wrong-receipt/completion transaction test and
focused Clippy `-D warnings` also passed. A cloned PostgreSQL target is **not**
a receipt recovery test: #2090 binds the intent to the original database
identity, and `verify` refused the clone with `migration target identity differs
from intent`.

**Blocked integrity finding:** On a fresh same-identity target, direct SQL
deletion of one imported assistant cascaded current/version counts from 21/43
to 20/40. The current helper's `verify` still exited 0 with `migration receipt
verified`. The baseline only proves import-time readback and unchanged source;
it does not prove current live state or deletion provenance. #2099 cannot be
marked ready while this false success remains. A fail-closed live-state check
or authenticated provenance is required before merging. #2034 remains open.

The exact pre-digest #2099 image at source head `58d0ae10e` was
`sha256:c85bbc1ed4d3b1760ef8bc05c957159ad40d849393c33a9c5bdfef45916a7445`,
bundling helper SHA-256
`907aab74e53c094e85ff5a60c2db24d9a818d4db0165841a8ccabd3193b19d30`.
With the exported published 21/43 source mounted read-only, image `migrate`
and a separate image `verify` each exited 0 on a fresh PG16 target; independent
current/version full JSON and ordinal parity was 21/21 and 43/43, with source
SHA7 unchanged. The source inventory SHA-256 was
`e42a6e48fb32129f2c5b821ee85f8a6a8abe1f44332f7a4307c6b8066ae88d46`;
the seven individual hashes are in the source catalog/manifest retained in the
local verification receipt. Their values, unchanged before and after both
image runs, were:

| Source file | SHA-256 |
| --- | --- |
| `.langgraph_checkpoint.1.pckl` | `7511df6229aee2bcbf4f71b0ea0e675ec299edae07035f4cdf7e55b61347e53e` |
| `.langgraph_checkpoint.2.pckl` | `ad2598304a8af697d0c335a50a3e5a1ba06c82d9b63ef5f9d3e730b54cf9148a` |
| `.langgraph_checkpoint.3.pckl` | `c01837b130f39460fa2cdf43e54c954a2cbe16df2b20d4328d5dc4f539096d38` |
| `.langgraph_ops.pckl` | `9d979a35e03001b5dc19aad1adbac998197460a1e33796e8b91a5b4f50d2429b` |
| `.langgraph_retry_counter.pckl` | `ad2598304a8af697d0c335a50a3e5a1ba06c82d9b63ef5f9d3e730b54cf9148a` |
| `store.pckl` | `ad2598304a8af697d0c335a50a3e5a1ba06c82d9b63ef5f9d3e730b54cf9148a` |
| `store.vectors.pckl` | `ad2598304a8af697d0c335a50a3e5a1ba06c82d9b63ef5f9d3e730b54cf9148a` |

A **second fresh same-identity image target** then imported the
same source, suffered one direct SQL assistant deletion and cascaded to 20/40,
yet the same image `verify` again exited 0. This reproduces the release
blocker in the bundled artifact, not merely a debug helper or cloned target.
The image does not contain the later digest-only receipt privacy work.

The later local digest-only WIP helper SHA-256
`274c7dcaaace7291cb4e17672496eb91a2a9c2782a9e861aa70efbcdd28a7913`
passed 18 default unit and 11 CLI tests. A new unit check put a synthetic
secret in current/version config and confirmed the receipt value contains only
keys, ordinals and hashes. A fresh 21/43 PG16 import plus separate `verify`
passed with 21/21 and 43/43 independent full-payload/ordinal parity and SHA7
unchanged. Its receipt held 21 assistant key/digest rows and 43 version
key/ordinal/digest entries; SQL inspection showed no `config` or `metadata`
field text. Tampering with one stored SHA-256 caused `verify` exit 1 with
`imported assistant baseline differs from SOURCE`. A separate
trusted synthetic source put a harmless secret marker into one current and
one version config. After import, each corresponding live table contained
one marker row, while the receipt contained zero; separate `verify` passed
and the synthetic source SHA7 was unchanged. This checks content nonretention
in the actual receipt write, in addition to the unit test. An old #2090 receipt without
the column remained readable in a disposable PostgreSQL test; early unmerged
full-row #2099 baselines also passed a separate new-helper `verify` on their
original target identity. They are accepted for read compatibility and are not
rewritten automatically. They may still retain prior raw content in database
storage and backups. This privacy change has **not** been built into the
image above. On a separate same-identity digest-only target, direct SQL
deletion still changed 21/43 to 20/40 and `verify` still exited 0. The
live-integrity release blocker is unchanged.
PostgreSQL reported 3,414 bytes for the earlier full baseline and 5,796 bytes
for the digest inventory on this synthetic seed fixture. Repeated full JSON
compresses well; the change reduces sensitive content retention, not stored
bytes in this measured case.
On a fresh database in this task's isolated PostgreSQL 17 Compose container,
the digest-only helper migrated the same stopped source, the container
restarted and became ready, and a separate `verify` exited 0. The receipt
remained digest-v1 with 21 assistant entries and no `config` field text.
This is a database restart check only; it does not prove launcher, server or
user-session restart behavior.

## 2026-12-29 KST: source-to-live journal integration in the draft

The false success had two causes: `verify` compared the assistant receipt
baseline only with the unchanged SOURCE, then `verify_target` skipped live
assistant rows whenever that baseline existed. A same-database delete left both
inputs intact. Strictly comparing the live rows with SOURCE on every start
would instead reject legitimate Quantum API updates and deletes.

This draft now pins QuantumAgent `8b8cf636` (merged assistant journal #61) in
the server and migrator. On an empty target the importer enables row triggers
before inserting assistants, labels the import transaction, checks all imported
rows, seals the journal against the seven-file source manifest SHA-256, then
commits the receipt and completed intent. A failure between seal and receipt
leaves an incomplete intent and no successful verification. `verify` requires
the receipt baseline and the source-bound journal anchor; old receipts without
that anchor fail closed for the stronger live claim. The journal permits
classified Quantum API edits and deletions after the seal. It records only row
keys and JSONB digests, not a second settings payload.

Measured on disposable PostgreSQL 16.16:

- A 21-assistant/43-version stopped synthetic source imported with 64 journal
  events. Receipt, anchor and live-row verification passed; all seven source
  file hashes stayed unchanged. After a container restart with a task-owned
  named volume, a separate `verify` passed with the same 21/43/64 counts and
  unchanged seven hashes.
- An unlabelled direct assistant deletion was rejected by the trigger without
  changing live counts. Disabling both triggers, deleting one assistant and
  cascading versions, then re-enabling them made `verify` exit 1 because live
  rows differed from the journal. Disabling one trigger with unchanged live
  rows also made `verify` exit 1; re-enabling it restored success. These
  checks detect unclassified writes and trigger bypass, but do not authenticate
  the actor that supplied a recognized cause.
- Quantum API update and set-latest on a 21/43 target retained duplicate
  version ordering and passed a subsequent helper `verify`. Quantum API delete
  on another imported target passed `verify` while the source receipt retained
  its 21-row baseline. The changed live state was classified in the journal.
- The PostgreSQL-backed Python migration suite passed 12/12, including the
  negative deletion case and modified system assistant payload preservation.
  One case removed the receipt baseline column and confirmed `verify` failed
  closed instead of accepting the older receipt shape.
  The standalone Rust helper default suite passed 20 unit and 14 CLI tests,
  with 4 database-only unit and 3 API integration tests ignored by default;
  three API cases were then run explicitly against disposable databases.
  Helper and server all-target checks, helper fmt, and helper Clippy with
  `-D warnings` passed. The changed Work graph pin's focused Rust library
  tests passed 9/9, including exact-pin refusal; they do not cover old paused
  production WorkV1 continuation.

An additional direct SQL counterexample used the same database credential as
the server and importer, set `quantum.assistant_mutation_cause` to `api_delete`
inside its transaction, then deleted one assistant. The named-volume target
changed from 21/43 to 20/41 assistants/versions; the journal grew from 64 to
67 events; separate helper `verify` still exited 0. This is a confirmed false
success for the stronger claim that all post-import changes came from the API.
The current `verify` checks internal journal consistency only. It must not be
used as a release or installed-data integrity gate in this configuration.

The fundamental cause is missing authentication at the database mutation
boundary: Compose gives the Quantum server the `decepticon` PostgreSQL owner
credential, while the trigger treats a freely settable custom session variable
as provenance. A durable fix must remove direct assistant/version DML from the
runtime role, constrain authorized writes to audited database routines or use
an independently held signing key and verify signed transitions outside the
database. Importer, runtime and verifier privileges must be distinct and
tested with the credentials shipped to OSS users. A database owner or someone
who can roll back the entire volume is outside any same-database-only trust
boundary; whole-volume backup and restore require independent evidence.
Source-backed installed restore and old WorkV1 continuation remain unproved.
Changing the Quantum source updates the Work graph API contract and pin from
`4ace7b41` to `59cc89d4`; old paused WorkV1 resume is still blocked by #2044.

### Required provenance contract before this draft can merge

The API mutation claim requires a boundary independent of the PostgreSQL
credential. A distinct SQL role by itself is insufficient when the direct SQL
writer can use the same role as the API. The intended design is to create a
per-install signing key outside PostgreSQL, grant its private half only to the
Quantum API process (and a separate import key only to the stopped importer),
and pin the verification public keys outside the target database. Each
assistant/version transaction must sign a canonical commitment to its complete
journal event range, prior signed head, cause, and post-write state **before
the transaction commits**. The verifier must require that every event after
the sealed import belongs to exactly one valid signed transaction, in order,
and that its signed head matches live rows. Missing signatures, a gap, extra
events, a changed event, or a wrong key must fail. The API signing step must
roll back the entire transaction on failure. An external durable high-water
mark or equivalent restore record is needed to distinguish a whole-database
rollback to an old, otherwise valid signed prefix.

Acceptance needs the actual OSS install credentials and process isolation:
direct SQL with `api_delete` and the database password alone must cause
`verify` to exit nonzero; API create/update/set-latest/delete must succeed;
all cases must survive server and database restart; missing/rotated keys and
restored volumes must fail safely or follow a documented recovery procedure.
Until these tests pass on an exact candidate image and installed launcher,
the current journal consistency check cannot qualify v3.0.0-rc.

### 2026-12-29 KST: authenticated journal integration under test

Merged QuantumAgent PRs #64 and #65 (`e2d46002`) implement a separate authenticated verifier. A 32-byte
installation key outside PostgreSQL seeds an import-bound HMAC chain and the
Quantum API signs its assistant event range in the same transaction before
commit. The trigger serializes event IDs through the state lock. This branch
pins that merged revision and its Work graph contract. The launcher generates
and retains `QUANTUM_ASSISTANT_JOURNAL_KEY_HEX` during onboarding or the
first upgraded start, passes it to the server and stopped migration helper,
and rejects a missing or malformed key before migration target writes.
`verify` calls the authenticated source anchor and reports that narrower
claim only after its HMAC, receipt, live-row and source checks pass.

Measured on disposable PostgreSQL 16.16 with the newly built helper:
the full 15-case migration suite passed, including the formerly expected
failure. The direct SQL writer used the same DB credential, set `api_delete`
and deleted an assistant; `verify` exited nonzero. The other cases preserve
legitimate import and source checks. Go launcher `cmd`, `internal/config`
and `internal/migrate` packages passed locally. Compose contract tests passed
54/54 after a local checkout executable-bit correction and accepting either
numeric or decimal-string memory bytes from Docker Compose v2.40.3. An
initial local run failed those two environment-dependent assertions plus a
missing render-only key placeholder; the latter was added to the dogfood
recipe. QuantumAgent exact-head Rust CI passed on PRs #64 and #65 with disposable
PostgreSQL and a synthetic key. The Decepticon exact-head CI and an installed
candidate image remain unverified. The host operator who can read the key, whole-volume
rollback, old production WorkV1 continuation and other v2.2.2 data classes
remain outside this proof.
Further review found that #64 could append with a different but well-formed
replacement key before `verify` reported failure. Merged QuantumAgent PR #65
adds an import-key proof checked before each API commit. Its PostgreSQL
integration test and exact-head CI passed. This branch pins that merged fix;
Decepticon exact-head CI and installed credential recovery remain pending.
The final source is `e2d460021d4de79e2f444cf964fc3eac61bc08ac`, tree
`949c8cc30e73dca102d006847be6a6afbb76049a`, with Work graph pin
`d1bc689b0fff73e2fd5fd5ca5a1461f2879fa5e50599a513456c2dac3544154f`.
On this final pin the helper default Rust suite passed 20 unit and 14 CLI
cases; four unit database cases and three API database cases were intentionally
ignored in that invocation. The disposable PostgreSQL 16.16 migration suite
passed 15/15 after the replaced-key assertion was updated for #65's new
import-key error, and the focused Work graph pin test passed 1/1.
At that head, integration with the later Store journal and an installed
candidate had not yet been measured. Earlier measurements in this file refer
to pre-journal helper heads.

### 2026-12-29 KST: exact-head CI schema-error regression

At head `910357a7`, hosted Rust formatting and all-target `check` passed, but
`cargo test --all-targets` reported 1,327 passed, seven failed and 32 ignored.
The seven failures were assertions in existing unattached tool tests that
expected the earlier Python/Pydantic validation-error text. The pinned
QuantumAgent harness still refused missing required fields, but reports a
structured `Expected a required field` error. The test correction at
`5958684e` checks the rejected tool, field and required-field meaning rather
than the prior wording. Those seven test-bearing source files are absent from
the Work graph inventory, so this change does not revise the persisted Work
pin. The hosted log, rather than the local all-target rerun, established this
cause: the local rerun ran out of cloud disk during linking and is not a code
test result. A fresh exact-head hosted suite is required before any merge claim.

### 2026-12-29 KST: Assistant and Store journal integration

The PR branch was merged locally with main after Store Item import PR #2105
and changelog sync PR #2170. The helper now retains both the Assistant
baseline and the Item baseline in one receipt transaction. It seals both
authenticated journals and rechecks the live target against SOURCE after
sealing. Both independently generated installation keys reach the server and
one-shot helper through the launcher environment. Missing or malformed keys
are rejected before target writes.

Measured on a disposable PostgreSQL 16 target with a helper built from this
combined source: the Python migration and verification suite passed 17/17,
including same-database-credential SQL spoof rejection, nonempty Item import,
and missing Assistant or Store key before writes. The helper's Rust unit suite
passed 21/21 with seven database-specific cases intentionally ignored, and its
CLI suite passed 14/14. The launcher's `go test ./...` passed, Compose contract
tests passed 20/20, and Compose YAML rendered. The PostgreSQL container and
its temporary data were removed afterward. These are local source checks;
exact-head hosted CI and installed candidate qualification must be recorded
separately. Nonempty run/retry/cron, old production WorkV1 paused-run resume,
backup/restore, whole-database rollback detection, and v3 RC publication are
outside this bounded migration result.
