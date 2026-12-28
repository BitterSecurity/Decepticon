# Published v2.2.2 disabled custom cron import, 2026-12-28

Issue [#2034](https://github.com/BitterSecurity/Decepticon/issues/2034)
records the root cause: a previous helper accepted a published writer's cron
while leaving `lgs_cron` empty. The corrected base refused every nonempty
cron list before target writes. This unit accepts only a stopped, threadless,
disabled cron attached to a custom assistant that the same migration copies.
It retains the original ID, schedule, timezone, payload, next due time,
metadata, disabled flag and timestamps. Enabled, thread-bound, unknown-field,
duplicate-ID and system-default-assistant crons still refuse before target
writes. Runs, nonempty vectors/retry and unsupported Item rows remain separate
prewrite gates.

The pinned Quantum Agent 0.0.5 `PgMeta` startup SQL deletes a cron whose
assistant or thread row is absent. The helper copies the custom assistant
before inserting its cron and checks the imported row through `cron_get` before
writing the migration receipt. The system-default assistant is not copied by
the current helper; admitting a cron that references one would risk startup
deletion. Quantum's scheduler skips `enabled=false` before considering its due
time. No enabled-cron execution or due-time equivalence is claimed.

The helper writes the cron and a separate imported-row baseline in one
PostgreSQL transaction. Initial migration verifies both the live Quantum row
and the baseline against the stopped source. Later launcher verification
checks the baseline against the source while allowing normal Quantum cron
updates or deletion. The current Quantum runtime has no authenticated mutation
provenance for these rows. Consequently, later live-row deletion or corruption
cannot be distinguished from a user's legitimate delete. This is a remaining
post-start integrity gate, not a full recovery claim.

PostgreSQL JSONB rejects U+0000 even when it appears inside a nested JSON
string or object key. Cron decoding now checks the entire normalized record
before connecting to the target. Without this check, an otherwise valid cron
could fail at its final write after assistants and threads were already
inserted.

## Measured local source and database

- Source: a copy of the official synthetic v2.2.2 custom-assistant plus
  disabled-cron seven-file stopped fixture at
  `/tmp/decepticon-cron-only-20261228-zzwDRY/source`. The ops pickle is kept as
  a focused fixture with SHA-256
  `6d1986fb8d3df05773e60a8bb919a55f6687c72c3a78526e160664becec50258`.
  Six other source files are the empty protocol-2 dict SHA-256
  `ad2598304a8af697d0c335a50a3e5a1ba06c82d9b63ef5f9d3e730b54cf9148a`.
- Build: shared-slot local Rust binary SHA-256
  `6f82e1664415fb7482bb480536e581a3bd08290c7c1e45d415e63d937a830420`.
  Focused binary unit tests passed 13/13; full migrator tests passed 13 unit
  and 9 integration, zero failures. `cargo fmt` and `git diff --check` passed.
- Fresh disposable PostgreSQL 16 image
  `sha256:8c56a5f8982cf54400049fdfa1887ac6c3894f9a3c2e1c96646a69a7b9751084`
  used a tmpfs data directory, synthetic password, and loopback port 32819.
  `migrate` and a separate `verify` each exited 0. The target held one custom
  assistant, two version rows, one disabled cron, one cron baseline and one
  migration receipt. The cron retained ID
  `01a2b812-d6ff-7f11-a34a-01f46e5b756f`, assistant ID
  `b21c8652-698a-4e31-9f57-eb1e6336d863`, `0 0 1 1 *`, `UTC`,
  `enabled=false`, and `2027-01-01T00:00:00+00:00` next due time.
  All seven copied source SHA-256 values matched their pre-migration values.
- A database clone with only the live cron metadata changed verified with
  exit 0; a separate clone with the imported baseline schedule changed
  refused `verify` with exit 1 and `migrated cron baseline differs from SOURCE`.

The positive run used a source-built helper, not the final candidate image or
installed launcher. Actual server HTTP GET, active scheduling, app API
PATCH/DELETE, native Windows, complete rollback and source-to-v3 post-start
recovery remain unmeasured. The original published writer source and other
worktrees were untouched. The disposable PostgreSQL container and its tmpfs
database were stopped and removed after the recorded experiments.

## NUL prewrite regression

The follow-up source-built helper SHA-256 is
`8ebe3503116a27624c9504a70e786f629859a140626b97b254462962fd959d3d`.
Full migrator tests again passed 13 unit and 9 integration, zero failures;
the official fixture unit includes a nested payload string containing NUL and
a NUL object key. A separate seven-file stopped clone changed only the
official fixture's payload context string `cron` to `\u0000ron` within its
protocol-2 pickle. That clone's SHA-256 values were recorded before the run.
Against a fresh disposable PostgreSQL 16 database, `migrate` exited 1 with
`ops cron contains a NUL string that PostgreSQL JSONB cannot store`; the
public table count remained 0, and all seven cloned file hashes matched.
The same exact binary migrated the unchanged official source into a second
fresh database and separately verified it, both exit 0; cron, baseline and
receipt counts were each 1. Both sources retained seven matching hashes.
The disposable PostgreSQL container and tmpfs databases were removed.
