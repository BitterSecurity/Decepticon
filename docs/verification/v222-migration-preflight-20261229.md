# v2 checkpoint migration preflight

The installed launcher must not create `decepticon_quantum` merely because an
old source exists. The v2.2.2 source can contain valid pickle shapes that this
release cannot map, including nonempty retry counters and runs. Previously the
launcher created the target database before the helper decoded those files. A
failed import then left an empty target that a later attempt refused as existing.

`python_checkpoint_migrate preflight SOURCE` now makes a private copy of the
stopped source and applies the same decode, thread classification, and
checkpoint-clock checks as `migrate`, without connecting to a target. The
launcher runs it from the selected versioned Quantum image with a read-only
source mount and no container network. An explicit helper override follows the
same path. The helper repeats all checks during the later import and compares
source hashes, so passing preflight does not assume the source stayed fixed.
Failure is reported before Postgres startup or target creation. The launcher
suppresses raw helper output because it may identify private threads.

Local verification on the branch: Go launcher `go test ./...` passed with build
and test scratch on `/dev/shm`; Rust `cargo +1.100 check --tests` and formatting
passed. The first Rust test link was interrupted by a full cloud overlay
(`ld` signal 7). Rebuilding in a separate `/dev/shm` target with debug data
disabled passed 22 unit and 15 CLI tests; seven unit and three PostgreSQL tests
were ignored by their declared fixture gates. The guarded Go PostgreSQL tests
were not executed locally because disposable Docker storage could not be
allocated on the full overlay. The Ubuntu CI launcher job runs them against an
isolated Compose project; its exact-head result is recorded on PR #2188.
Exact-head hosted CI must pass before merging. Installed candidate verification
is a separate release gate.

This changes failure timing only. It does not add support for nonempty v2 runs
or retry counters, validate a published image digest, or prove a real installed
upgrade, resume, or rollback.
