# Disabled cron migration rebase, 2026-12-29 KST

PR #2107's three commits were replayed on Decepticon `main`
`64b1e9af26bca25162e4761b95b93c98d115a091`. The only cherry-pick
conflicts were in the root CHAGELOG entry; the migrator source merged without
conflict. The PR remains draft and does not qualify a v3 RC upgrade.

`scripts/dev-rust.sh +1.100 fmt --manifest-path
../python-checkpoint-migrate/Cargo.toml --check` and focused locked
`test` (`--bin python_checkpoint_migrate --test python_checkpoint_migrate`)
passed: 14 unit and 9 integration tests, with 3 PostgreSQL-specific unit tests
ignored by default. Focused locked Clippy with `-D warnings`, binary build,
and `git diff --check` passed. The local binary SHA-256 was
`3def985b35cf791711956fb01c722e6f00959d9c87b49afd6506ffcd1d5e76e7`.

An isolated PostgreSQL 16 pgvector container used tmpfs data and a loopback
port. The stopped seven-file synthetic source copied the focused v2.2.2
custom-assistant/disabled-cron ops fixture (SHA-256
`6d1986fb8d3df05773e60a8bb919a55f6687c72c3a78526e160664becec50258`)
and generated six empty protocol-2 dictionaries (each SHA-256
`ad2598304a8af697d0c335a50a3e5a1ba06c82d9b63ef5f9d3e730b54cf9148a`).
`inspect`, `migrate`, and a separate `verify` exited 0. The target held one
assistant, two versions, one disabled cron, one cron baseline, and one
migration receipt. All seven source hashes matched after the run. The cron
readback retained its ID, assistant ID, schedule, timezone and disabled flag.

The same binary refused a separate cloned source whose cron payload contained
a nested NUL string before target writes (exit 1); the fresh target had zero
public tables. On the successful disposable target, an unclassified direct
SQL change to the live cron's `metadata.qa` still let `verify` exit 0. A
subsequent SQL change to the imported cron baseline's schedule made `verify`
exit 1 with `migrated cron baseline differs from SOURCE`. This confirms the
source baseline check and the absence of post-import live cron provenance.

These measurements used a source-built helper and synthetic database. They
do not cover a published installer or image, enabled-cron execution,
legitimate API PATCH/DELETE, live-row tampering detection, or full rollback.
The target and source were task-owned; no user installation was accessed.

## Latest main integration, 2026-12-29 KST

The cron commits were replayed on `main` `e84f3833`, preserving the merged
Assistant and Store migration changes. Conflicts in `DecodedStore`, initial
readback, and assistant decoding retained both the current Item and cron paths.
The local helper at this integrated head `bee90cf9` had SHA-256
`5b142c3ad86c9a8bf5e19c6561db84c243ea2f0ab42fdbd4c03086935dc0c9b2`.
Locked offline `cargo check` passed. Binary unit tests passed 22/22 with seven
database-specific tests intentionally ignored; Rust formatting and Git diff
checks passed.

An isolated PostgreSQL 16 container with tmpfs data received a copy of the
seven-file synthetic stopped source. `inspect`, `migrate`, and a separate
`verify` all exited 0. The imported target had one cron, one cron baseline,
and 22 assistant rows including system seeds. The helper reported an
authenticated **Assistant** journal. Direct SQL then changed the live cron's
`metadata.qa` field. A second `verify` still exited 0. All seven copied
source hashes remained identical. The disposable database was stopped and
removed. This is a measured false positive for cron verification on the
latest integrated source, not evidence of a safe migration.

The root fix needs a source-bound, host-key-authenticated cron mutation chain.
It must cover API create, update and delete, scheduler due-time claims, and
assistant/thread deletion cascades in their owning transactions. The migration
helper must bind the imported baseline to the source and reject unsigned or
discontinuous live mutations. Tests must prove legitimate API mutations still
verify, while same-credential SQL cause spoofing, row tampering, event removal,
and failed/restarted transactions fail closed. Until that is implemented and
measured, this PR remains unmerged and cannot qualify an RC.
