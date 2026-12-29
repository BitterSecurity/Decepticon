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

## Authenticated cron correction measured after the false positive

QuantumAgent [PR #67](https://github.com/BitterSecurity/QuantumAgent/pull/67)
adds an opt-in cron mutation counter and HMAC over the source digest, count,
and complete live cron table. The key is supplied by the host, not stored in
PostgreSQL. API writes and assistant/thread deletion cascades check the prior
seal and sign the new state in their transaction. A database-only actor can
increment the counter or alter rows, but cannot produce the matching MAC.
Whole-database rollback to an older valid state and host-key compromise remain
separate recovery boundaries.

Against disposable PostgreSQL 16, the upstream integration tests passed 2/2:
the imported cron seal survived normal claim, new API connection, and
assistant cascade, while same-credential SQL edits and disabled-trigger edits
made verification and later API writes fail. Upstream library tests passed
119/119. Decepticon's rebased migration helper and server compiled against
upstream PR head `5df85b17`; helper unit tests passed 22/22, with seven
DB-specific unit cases ignored. Its integration suite passed 19/19 against
isolated databases in the local PostgreSQL 16 service. The added v2.2.2
disabled-cron case imported one cron, then changed live `metadata.qa` with the
same DB credential; `verify`
failed with `cron state differs from authenticated seal`, and source hashes
stayed unchanged. Missing or replaced cron-key checks passed separately. The
launcher Go package tests and 41 Compose tests also passed. These are source
and local database results; published-image installation, restart, and
upgrade/rollback qualification are still outstanding.

## Exact-head CI failure analysis and correction

Hosted CI for `207acd0c` ran 1,334 Rust library tests: 1,333 passed and the
Work graph manifest pin test failed. The manifest's canonical JSON SHA-256 is
`3e60cc59fa808d056e347ba3e12d26422ca50269cc2382c733eef619f3ae7632`;
`work_graph_pin.sha256` still contained its pre-Quantum-pin value. The pin now
matches the canonical manifest; the six local version/inventory tests pass.

The same CI's sandbox proof compared a final-image Obscura binary from a
cached BuildKit source stage with a separately rebuilt proof binary. The final
build log showed `obscura-build` as `CACHED`, while the proof build compiled it
for 311 seconds, and `cmp` found different bytes at offset 41. This does not
establish that the final image used unrelated source; it establishes that the
proof compared different builds. A first correction selected the named builder
and imported GHA cache for the proof, but exact-head `b57d7f45` still rebuilt
Obscura for 314 seconds and failed at the same byte. The PR's `mode=min` cache
did not provide that source stage to the proof build. The second attempt
forced `obscura-build` and `sandbox-scanner-build` to build afresh for the final
image, then exported the proof stages from the same builder without remote
cache import. A small local BuildKit fixture with a deliberately varying source
payload confirmed that `--no-cache-filter source` followed by a proof-target
build on the same builder reused the just-built source stage and produced
identical bytes. Workflow YAML parses locally. Exact-head hosted proof remains
required before counting the real image as verified.

The next exact-head `1a96837a` run confirmed `no-cache-filters` built Obscura
fresh in the final image build, while the separately exported proof stage then
selected a cached Obscura result and `cmp` failed again at byte 41. The third
attempt stopped the second Docker build: the final Dockerfile stage mounted
the Obscura and scanner source-stage outputs read-only and compares them with
the installed bytes inside the same BuildKit solve. It handled the supported
`INSTALL_OBSCURA=false` build by requiring no installed Obscura binary. Local
small-image BuildKit tests passed for matching, tampered (expected failure),
optional-present, and optional-absent cases. The subsequent arm64 build exposed
another cache mismatch, described below.

On `64366b7f`, the arm64 build's in-graph bind-mount comparison also detected
an Obscura mismatch at byte 41: BuildKit reused a cached final-image COPY
result while resolving the mounted source-stage output differently. This proves
that resolving the same stage in separate graph branches is not a reliable
byte-for-byte provenance assertion for this non-reproducible Obscura build.
The new source stages emit each executable and its SHA-256 in the same `/out`
snapshot; one `COPY` transfers each pair into the final image. The final image
runs `sha256sum -c` on the installed bytes and retains the checksum in
`/usr/local/share/decepticon/source-checksums`. This checks the bytes actually
shipped without selecting a second source-stage result. A small local BuildKit
fixture passed for present and absent optional binaries, and rejected a
modified final binary. It does not establish cross-build reproducibility or
replace the pinned Obscura commit/lockfile check. Exact-head hosted amd64 and
arm64 image builds remain required.
