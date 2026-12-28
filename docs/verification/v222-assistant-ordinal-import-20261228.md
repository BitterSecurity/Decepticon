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
The migration writes the imported assistant rows as a baseline in the same
transaction as the seven-file receipt, after strict initial live readback.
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
