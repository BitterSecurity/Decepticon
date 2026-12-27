# Python migration thread receipt verification

Issue [#2034](https://github.com/BitterSecurity/Decepticon/issues/2034). The
merged migrator verified original checkpoint/blob rows after receipt creation,
but later `verify` accepted `lgs_thread.vals = '{}'` for an original thread.
Quantum's `PgMeta::thread_get` reads that column as the thread's current values.

The repair compares an unchanged thread's values to the source. When a target
checkpoint descends from a source checkpoint, it also compares each latest root
checkpoint state channel with the current thread row. Unchanged source-only
fields remain exact; the runtime's `files = {}` and `pinned_skills = []`
defaults are the only allowed newly materialized fields without a checkpoint
channel. Unknown values fail closed. Compact checkpoint messages may omit the
optional `name = null` field materialized by the Quantum state API.

## Local measurements before final image

- Rust migrator unit tests: 5 passed. Rust CLI integration tests: 7 passed.
- Synthetic PostgreSQL migration suite: 8 passed in 68.616 seconds. Its thread
  regression inserts a descendant root checkpoint with a distinct typed
  messages blob. It rejects original-value rollback, accepts the corresponding
  new current state, and rejects six value/default mutations.
- Published v2.2.2 stopped source clone:
  `/tmp/pcm-thread-receipt-official-20261228/source`. The seven-file baseline
  is `/tmp/pcm-thread-receipt-official-20261228/source-before.sha256`.
  An isolated target run using the prior #2051 runtime image completed on the
  original thread. The new debug migrator verified the valid run (exit 0),
  rejected source-value rollback and eight current-value mutations (exit 1
  each), then verified the restored row (exit 0). All seven source hashes
  remained unchanged. This is diagnostic until repeated against the final
  exact image.
- `cargo fmt`, Ruff lint/format and `git diff --check`: passed.

## Scope

This checks current thread **values** against the latest root checkpoint after
an observed descendant write. It is not a cryptographic attestation of later
Quantum writes or a full check of mutable thread metadata, run rows, store
items, vectors or custom assistants. Issue #2034 remains open. Unsupported v2
records still refuse migration before target writes.
