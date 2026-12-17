# Work index initialization lock, 2026-12-17

Status: focused Linux Rust verification passed; native Windows and security rerun pending. Base: `origin/main` at
`a02736e1`.

Hosted Rust all-target testing on #1494 head `ee52c364` failed in the unchanged
`concurrent_open_serializes_initial_schema_creation` test. The result was
`12 passed; 1 failed`; the failing open returned SQLite code 5, `database is
locked`, in 0.07 seconds. That branch does not change `WorkStore` or this test.

SQLx 0.9.1 executes its connection PRAGMAs before `WorkStore` starts
`BEGIN IMMEDIATE`. Its `SqliteConnectOptions` source states that changing into
WAL mode needs an exclusive lock that `sqlite3_busy_timeout()` cannot wait on.
Two fresh connections can therefore collide at `PRAGMA journal_mode=WAL` before
the migration transaction serializes them. A Python `sqlite3` two-thread
fresh-database probe with a 5-second busy timeout reproduced one initial-WAL
`database is locked` error in 100 trials.

The proposed correction holds a private OS file lock across connection setup,
schema migration and the initial pooled connection. It reuses the work-server
lease's secure path checks, so separate processes coordinate without keeping
the lock for the lifetime of a `WorkStore`. A process-local mutex would not
coordinate two server processes. Lock waiting has no fixed deadline because
v1-to-v2 backfill duration depends on stored message count; a caller waiting on
a live process that never releases the lock remains pending until cancelled.

`cargo +1.100 fmt --manifest-path runtime/quantum-agent/Cargo.toml --all` and
`git diff --check` passed. The first focused Rust test through
`scripts/dev-rust.sh --focused` returned exit 75 before compilation: Windows C:
had 4.2 GiB free against the shared coordinator's 5 GiB floor; WSL had
754.3 GiB free.

After C: recovered to 5.2 GiB, the same shared slot ran the current-head
`--test work_store` suite: 14 passed, 0 failed. The isolated
`concurrent_open_serializes_initial_schema_creation` test passed four further
runs, then optional repetition stopped to free the shared build slot. Focused
`check -p decepticon-quantum-runtime` passed. No native Windows result is
claimed. `--focused clippy` is unsupported by the coordinator's limited-debug
profile; the current-head hosted all-target Rust check remains a separate
supplement, not local evidence. The latest hosted Semgrep job failed while
starting its registry image before any rules ran; it still needs a clean rerun.
