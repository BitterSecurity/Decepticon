# Python migration thread receipt verification

Issue [#2034](https://github.com/BitterSecurity/Decepticon/issues/2034). The
merged migrator verified original checkpoint/blob rows after receipt creation,
but later `verify` accepted `lgs_thread.vals = '{}'` for an original thread.
Quantum's `PgMeta::thread_get` reads that column as the thread's current values.

The published v2.2.2 writer also kept some fields only in the thread row. A
Quantum run derives its new row from the checkpoint state, so it discarded 19
such fields from the isolated positive fixture. Checking only the row would
reject this valid run after it had already lost the data. The repair instead
adds a deterministic UUIDv6 bridge checkpoint after the latest original root
checkpoint. It carries only source-row fields proved to be channels in the
pinned `decepticon` coordinator. The original checkpoint, typed blobs and
historical writes remain intact. Unknown keys, a row/checkpoint disagreement,
a source-only field on an unsupported graph, or a source checkpoint newer than
the target clock fail before target writes.

The receipt recomputes and reads back the bridge checkpoint, its parent and
typed values. It follows the **selected latest root checkpoint** to the bridge
or an original source checkpoint and compares its state channels with the
current thread row. A continuation through the bridge must retain source-only
values. An explicit historical fork from an original checkpoint may omit
fields that did not exist in that older checkpoint; the bridge still retains
them for readback. The runtime's `files = {}` and `pinned_skills = []` defaults
are the only allowed newly materialized fields without a checkpoint channel.
Compact checkpoint messages may omit `name = null`, which the API materializes.

## Local measurements before final image

- Diagnostic bridge helper, published v2.2.2 one-update clone:
  `/tmp/pcm-thread-bridge-debug/source`, with seven SHA baselines in
  `/tmp/pcm-thread-bridge-debug/source-before.sha256`. Migrate and separate
  verify exited 0. Target had 3 threads, 4 checkpoints (2 originals, 2
  bridges), 16 typed blobs, 0 writes and 1 receipt. An isolated runtime image
  read the original two messages plus 19 row-only fields, completed a benign
  same-thread model-stub run, and retained all 20 original keys in the new
  state. Postrun verify exited 0; ten value mutations, including removal of
  `authorization_confirmed`, exited 1; restored verify exited 0. A bridge
  value mutation and parent mutation each exited 1. All seven SHA values were
  unchanged. The helper preceded the latest branch-aware change, so this is
  diagnostic evidence, not final qualification.
- Published v2.2.2 two-update clone:
  `/tmp/pcm-thread-bridge-fork-debug/source`. The original parent checkpoint
  and raw historical write survived migration. A benign API fork from that
  parent and same-thread model-stub run completed; the latest state reflected
  the older parent without row-only fields. The old bridge-only verifier
  rejected this fork, which led to the branch-aware rule above. This must be
  repeated with the final helper and exact image. All seven source SHA values
  stayed unchanged.
- Latest branch-aware debug helper: Rust unit 6/6 and CLI integration 7/7;
  synthetic PostgreSQL suite 8/8 in 138.395 seconds. Its regression covers
  source-value rollback, bridge value tampering, source-only field removal,
  default type swaps, a detached higher-ID root, a bridge descendant and a
  historical fork. Unknown empty source state and source row/checkpoint drift
  refuse migration with zero target tables.
- Fresh official one-update clone `/tmp/pcm-thread-bridge-debug-v2/source`:
  migrate and separate verify exited 0. The prior #2051 runtime image read
  the original two messages and source-only fields, completed a benign
  same-thread model-stub run, and retained every original key. Postrun verify
  exited 0. Ten isolated current-row mutations, including source-only field
  deletion and rollback, each exited 1; restored verify exited 0. Its seven
  source SHA values stayed unchanged.
- Fresh official two-update clone `/tmp/pcm-thread-bridge-fork-v2/source`:
  migrate and separate verify exited 0. The prior runtime image read the
  original parent, forked from it and completed a benign same-thread run.
  Postrun branch-aware verify exited 0; the original historical write remained
  count 1 with raw SHA-256
  `88eda50884f9ff28c56d9a4be809bb034e205eb6d4ffe6dc3da7f87f4cac1735`.
  The bridge retained source-row-only values while the intentional historical
  fork reflected the older parent. Seven source SHA values stayed unchanged.
- The first head `2356465d` Docker build exited 0 but packaged the prior
  helper SHA-256 `02e5f50b63852c06995e58bd2b15316722e82780b9503164370699bd32671fc3`.
  Its separate diagnostic database migrated the official one-update source
  with zero bridge checkpoints and two original checkpoints. The BuildKit
  target cache kept an older helper binary while Cargo reported the helper
  build fresh in 0.65 seconds. This also threatens vendored Quantum path
  dependencies. Merged PR #2061 removed the compiled-target cache mount.
  That first image is **invalid** for this PR.

## Exact image and launcher measurements

Slash-separated counts below are threads/checkpoints/typed blobs/writes/receipts.

- On main `1c135b3a`, source head `19a69147` built the local Quantum image
  `sha256:b9aba3906bc0f74b8be5a12a8da8b9c6d818de26d2653aa4134368995bb50949`.
  Its packaged migrator SHA-256 is
  `dbe526ae934e84e8e4c283946bf3d4db1670d7c6736d8fd41db1c522295c1605`;
  direct `--help` exited 0. The local GHCR tag used by the launcher resolved to
  the same image ID. This image has the source-scoped compiled build from
  merged PR #2061.
- Fresh published v2.2.2 one-update clone
  `/tmp/pcm-thread-final-19a69147/one/source` had seven unchanged hashes.
  Image `migrate` and a separate `verify` exited 0. The target had 3 threads,
  4 checkpoints (2 originals and 2 bridges), 16 typed blobs, 0 writes and 1
  receipt. The same image read 2 original messages and 20 source row keys;
  a benign local model-stub same-thread run succeeded with 4 messages and 29
  keys. After stopping the server, `verify` exited 0 with 3/17/22/21/1 target
  rows. Ten isolated current-row mutations and two bridge metadata/parent
  mutations each made `verify` exit 1; restoring each row made it exit 0.
- Fresh published v2.2.2 two-update clone
  `/tmp/pcm-thread-final-19a69147/two/source` also kept all seven hashes.
  Image `migrate` and separate `verify` exited 0, initially with 3/5/17/1/1
  target rows (3 original checkpoints, 2 bridges). The server read the old
  parent checkpoint, forked from it and completed a benign same-thread
  model-stub run; latest messages advanced 3 to 5. Stopped-server `verify`
  exited 0 with 3/19/24/22/1 rows. The original historical write remained
  count 1, raw blob SHA-256
  `88eda50884f9ff28c56d9a4be809bb034e205eb6d4ffe6dc3da7f87f4cac1735`.
- A fresh launcher binary from this branch had SHA-256
  `d82131f3a8e8d7b480bed482cbbfd4b97c2f7f76c3ab0fb4b3a1a9b5cbdcab42`
  and printed version `thread-receipt-19a69147`. In isolated Postgres and
  synthetic home, TTY `decepticon migrate` with Yes exited 0, then separate
  noninteractive invocation verified the receipt and exited 0. The target
  had 3/4/16/0/1 rows and 2 bridges; acknowledgment was written only after
  receipt verification. The same exact image then read and resumed the old
  thread through a local model stub (2 to 4 messages; all 20 source keys
  retained). Stopped-server launcher `decepticon migrate` verified again with
  exit 0 and 3/17/22/21/1 rows. Seven source hashes stayed unchanged.
- Two further isolated launcher attempts used published v2.2.2 writer records:
  a pending-run source refused with `ops runs is not an empty list`, and an
  idle custom-assistant/version/disabled-cron source refused with `ops crons
  is not an empty list`. Both TTY Yes invocations exited 1, left zero public
  target tables and no acknowledgment, and kept seven source hashes each.
  These are safe refusals, **not** conversion of those user records.

The source baselines, disposable database names and benign API results are at
`/tmp/pcm-thread-final-19a69147` and
`/tmp/pcm-thread-launcher-19a69147`. Hosted checks for source head `19a69147`
completed without failure. No native Windows installed upgrade, real model,
real user store, custom-record conversion or full v3 release is claimed.

## Scope

This checks current thread **values** against selected checkpoint state and
verifies the migration bridge. Branch structure does not cryptographically
prove operator fork intent. This does not check every mutable thread/run field,
store item, vector or custom assistant. Issue #2034 remains open. Unsupported
v2 records still refuse migration before target writes.
