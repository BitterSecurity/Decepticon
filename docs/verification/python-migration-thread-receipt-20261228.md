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
  dependencies. A separate packaging fix must remove the compiled-target
  cache mount before this PR can qualify an exact image. That first image is
  **invalid** for this PR.
- Exact candidate image and installed launcher pairing: **pending**. The
  debug-helper/prior-runtime measurements are not final image qualification.

## Scope

This checks current thread **values** against selected checkpoint state and
verifies the migration bridge. Branch structure does not cryptographically
prove operator fork intent. This does not check every mutable thread/run field,
store item, vector or custom assistant. Issue #2034 remains open. Unsupported
v2 records still refuse migration before target writes.
