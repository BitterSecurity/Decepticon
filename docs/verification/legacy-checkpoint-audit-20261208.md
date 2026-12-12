# Legacy checkpoint audit measurement

Measured on 2026-12-08 KST from commit `15e323f0` in an isolated worktree.
The source was installed `langgraph-api 0.16.6` with
`langgraph-runtime-inmem 0.36.9`. The target was the existing
`quantum-decepticon-verifier-live:20261207` image. Both APIs listened on
localhost. The target had a test-only model key and no model request was made.
The fixture used disposable storage in `/dev/shm`; no Decepticon user volume
or workspace was mounted.

## Checks

- `cargo +1.100 check --locked --offline -p decepticon-quantum-runtime --bin legacy_checkpoint_audit`: passed through the shared build slot with the existing RAM target.
- `cargo +1.100 test --locked --offline -p decepticon-quantum-runtime --bin legacy_checkpoint_audit`: 5 passed, 0 failed.
- `cargo +1.100 build --locked --offline -p decepticon-quantum-runtime --bin legacy_checkpoint_audit`: passed.
- The compiled command queried the real Python and Quantum HTTP APIs. The first run found one completed, one interrupted, and one unrun thread. It reported `completed=1`, `pending=1`, `empty=1`, and `migration_supported=false`.
- A fourth Python thread used a completed graph with a nonempty `search_state` channel. The command reported `total=4`, `completed=2`, `pending=1`, `empty=1`, `completed_with_unsupported_state=1`, and `unsupported_nonempty_keys.search_state=1`. The report did not contain the channel value.
- A SHA-256 of the Python thread list and all thread states was identical before and after a command run: `123207d6faaa80d1e507de23d529085bb85acea8cbc4ded3ab1650be84c72b26`.

The command made only the legacy `POST /threads/search`, legacy `GET` thread
and state, and Quantum `POST /assistants/search` and `GET` schema requests.
It did not import, resume, or change a checkpoint. The Python graph in this
measurement was a small fixture, not the full Decepticon coordinator.
Pagination is not a snapshot: a concurrent insertion or deletion can still
hide a thread. Stop runs and thread changes before using this inventory.
This measurement does not satisfy the v3.0.0 checkpoint migration gate.

### Reject redirects outside the selected endpoints

An empty localhost fixture reproduced an HTTP 307 redirect from the selected server to a different local origin. The previous CLI completed successfully and made two requests to the unselected origin. The audit client now refuses redirects rather than following them. The new isolated regression requires HTTP 307 to be returned as a failure and records zero requests at the destination. The targeted Rust suite passed all six tests using the existing RAM build cache, with no user checkpoints, write requests, or model requests.
