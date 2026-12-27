# Historical Python checkpoint writes

This stacked change starts from receipt PR #2041 head
`5835daddc8700bf72cf7ee6457f107e422662a2f`. It addresses the ordinary
v2.2.2 case in #2034 where a completed second thread update leaves a write
attached to the first checkpoint. The v2.2.2 saver retains that write after
the second checkpoint is created. The earlier converter refused the whole
thread because it had no way to preserve the write.

## Source and target boundary

The source was written by the published v2.2.2 image
`ghcr.io/bittersecurity/decepticon-langgraph@sha256:dfebfd8b01cab108abd66ce83b0ba30c4fbc43d3334b53c3504021f6640811cb`.
The legacy container was stopped before migration. The source had three
threads: two readable and one empty. One readable thread had a parent
checkpoint `1f201fb6-c942-62f5-8000-7d084ef00f1f` and a completed child
checkpoint `1f201fb7-2244-6ff0-8001-6fea73730525`. Its one historical write
had outer key `(thread_id, namespace, parent_checkpoint_id)`, inner key
`(task_id, idx)`, and tuple `(task_id, channel, (type, raw bytes), task_path)`.
The row used task ID `46a95dd7-1271-500c-9dc5-484fc8aa2097`, index `0`,
channel `messages`, type `msgpack` and task path
`~__interrupt__, 0000000000`. The raw typed blob was kept byte for byte.

The converter now consumes every source write key, requires a matching source
checkpoint, and checks the task ID in both positions. It writes the original
thread, namespace and checkpoint IDs, task ID, index, path, channel, type and
raw blob into PostgreSQL `checkpoint_writes`. `verify SOURCE TARGET` queries
each original row by its full key and compares path, channel, type and raw
bytes. It also requires the target's write count for every original checkpoint
to equal the source count, so an unexpected added row cannot silently alter
replay. A write with an unsupported typed value is refused before target writes.
A checkpoint with writes and no child also remains unsupported before target
writes. Empty inner write groups are refused because their completion meaning
has not been established. Busy, interrupted and error threads remain
unsupported. Source hashes
and the receipt continue to guard the copied snapshot. If a target write or
receipt is damaged, the target remains available for inspection and the
launcher cannot acknowledge the migration.

## Local measurements

The first isolated debug helper SHA-256 was
`b728bbb09e84f291dc6b30e97fb2a1941e5c993ff1f126bf652d9779435c56c6`.
It performed the published-source PostgreSQL/fork run below but predates the
unsupported-write-type preflight. The rebuilt debug helper containing that
preflight was
`0ad749b3a9b8e966b8045954af3afb9f5cb211a46869df947f4634f51d44e2f8`;
its synthetic historical-write case passed again.
The pre-rebase debug helper added exact original-checkpoint write-set counts:
SHA-256 `c6c85ea857aa475c84242a5cc618384fdbe3f36fcd93e364b83ec55c09d4bf38`.
It verified both the initial historical target after a state fork and resumed
run and a separate target after a direct run configured from the old parent;
the original parent retained exactly one write in both.
The final image must include this guard and repeat the published-source run.
The next debug helper rejects empty inner write groups whose meaning has not
been verified: SHA-256
`df52615b32631867bc22242eda66c4331d6433848e2815a431913bbb37062a76`.
Its focused synthetic historical-write case passed, and it migrated and
separately verified the published two-update source in another fresh database.
The final combined image must include this guard as well.
After rebasing onto #2041's mutable pickle-alias guard, the debug helper
SHA-256 `0ca564d48d1dd3b3a5637154e87d3a7bb1438a1d00f6a723ef026265069af836`
passed binary unit tests 4/4, Rust integration tests 7/7 and the isolated
PostgreSQL Python suite 7/7 in 146.585 seconds. That suite includes original
write field mutations, an extra target row, source ops/auxiliary coverage and
orphan refusals. This is a pre-crate-split debug measurement; the exact
combined image and published-source replay still need reruns after the helper
is moved to its own Cargo package.
The earlier #2041 image's bundled helper was
`39cb26baa95b46f1f296289952d9d3ea374fe866e977c7257cb55a6078d516a4`;
it refused this two-update source. The source inventory record
`source-inspect.json` has SHA-256
`70f50207771d9064f4deb3fdb57fc62c7f8b1c70d945255c4687fccb950cf2ff`.
The seven original files matched these hashes after migration, verification,
fork and resume:

| Source file | Bytes | SHA-256 |
| --- | ---: | --- |
| `.langgraph_checkpoint.1.pckl` | 1829 | `c469fc2a89d181ec3bdb9aaa2cc8b8b9ab02b11dd9ae5271bd2eba7393086512` |
| `.langgraph_checkpoint.2.pckl` | 314 | `9c6d025e8576e175233f4a8220aee5c5431ae1820491da7c7a9562d925fe246d` |
| `.langgraph_checkpoint.3.pckl` | 2191 | `4f273938ec25a870b7b445d42355b95a6185e1d339af74e849fcca574dd6f9a9` |
| `.langgraph_ops.pckl` | 7563 | `91463ced5a5a0ea9a108624afb806eaf2a8b948fbb33a8240266d710dfa44026` |
| `.langgraph_retry_counter.pckl` | 6 | `ad2598304a8af697d0c335a50a3e5a1ba06c82d9b63ef5f9d3e730b54cf9148a` |
| `store.pckl` | 6 | `ad2598304a8af697d0c335a50a3e5a1ba06c82d9b63ef5f9d3e730b54cf9148a` |
| `store.vectors.pckl` | 6 | `ad2598304a8af697d0c335a50a3e5a1ba06c82d9b63ef5f9d3e730b54cf9148a` |
It ran against a new PostgreSQL 16 database `pcm_historical_v222` using the
stopped published v2.2.2 two-update source. `migrate` exited 0 with two
readable and one empty thread; a separate `verify` exited 0. PostgreSQL had
one exact historical write row with the original IDs, task metadata and typed
blob. All seven source file SHA-256 hashes were unchanged against the initial
`source-inspect.json` inventory in the disposable qualification record.

The existing Quantum server image
`sha256:6c88835810e169cbfdc5cd126c52be6edb39fbed4748c55613de3708e4903e0c`
was connected to this new database. It read the original parent checkpoint
with the two initial messages and the child checkpoint with the follow-up.
`POST /threads/{id}/state` with the original parent checkpoint ID created a
fork whose parent was that ID and whose messages contained the two original
messages plus a new fork probe. A run from that fork finished `success` and
appended a further probe and a local model-stub answer. The original parent
and child checkpoint IDs remained, the receipt count was one, and another
`verify` exited 0 after the fork and run. This is a real checkpoint fork and
resume against a disposable PostgreSQL target; the server image predates this
helper source change, so an exact combined image run is still required. The
earlier #2046 launcher built for that image had SHA-256
`e56b25ac722dfa277e6ec815ea2bba884c12da2a7a2cdddf46826bf42bc33117`;
it is not a launcher built against this new helper image.

The first image built from this branch was
`sha256:0360e3bbc5c078ecc318080e88efdf19afde702edd76b628e2d0388a2267a4e9`
with helper SHA-256
`9c2cc855fc59dd05c5829bb1d18b7543993781aaacfda96eb3e15466e98ce8e6`.
It predates the typed-write-kind preflight and is diagnostic only. Its direct
read-only source mount migrated and separately verified the published
two-update source in fresh PostgreSQL. A diagnostic #2046 launcher binary
SHA-256 `217c7e2a84ad1fb3f19395d01df1a72e443b8630b44ae33f0c5adf45a696733f`
used this image via a matching local tag and migrated the same source after
TTY consent in another fresh PostgreSQL database. A later noninteractive
`decepticon migrate` verified the receipt and exited 0. Initial target counts
were three threads, three checkpoints, three typed blobs, one historical write
and one receipt; the acknowledgment was recorded and seven source hashes were
unchanged. This does not replace the required final combined-image run.

Focused Rust checks passed: binary unit test 1/1 and integration tests 7/7.
The isolated synthetic PostgreSQL suite passed 6/6. Its new case compares
the raw task metadata and typed bytes, mutates each target field in turn and
confirms verification fails. It injects an extra target write for an original
checkpoint and confirms verification fails. A write on a childless leaf
checkpoint and a write with a mismatched task ID or unsupported type are refused
before any public target table is created; an empty write group is also refused.
Ruff check,
Ruff format and `git diff --check` passed.

## Remaining qualification

An exact image built from this branch must repeat the published v2.2.2
two-update migrate, separate verify, parent and child reads, fork and run,
and source-hash comparison. The launcher must then be tested with that image.
This does not qualify a real user volume, a native Windows upgrade, custom
assistants or crons, or a real model. The source is retained unchanged and
the merged Work graph pin compatibility fix #2044 is a separate dependency.
Two measured fork paths (state update from the parent and a run configured with
the parent ID) did not add writes to the original parent checkpoint. A future
runtime path that legitimately adds such rows would fail this conservative
receipt check and needs a separate, proven compatibility rule.
The repository's canonical changelog is root `CHAGELOG.md`, and this PR has a
linked Proposed entry there.
Receipt PR #2041 now refuses custom assistant, cron and run records in
`.langgraph_ops.pckl`, populated auxiliary stores and mutable pickle alias
shapes that its decoder cannot prove faithful. This stacked branch has been
rebased onto that guard, but the combined exact image run is still required
before this historical-write PR can be marked ready. A separate migrator Cargo
package is also being prepared on main; this branch must be rebased onto that
package before its final image is built.
