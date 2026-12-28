# Disposable checkpoint acknowledgment retry qualification

This record tracks issue #1254 after the late acknowledgment failure measured
in #2076. It is a Linux qualification of synthetic, stopped v2.2.2 source
assemblies. It does not qualify full rollback, a published v3 release, a real
user installation, or model/agent work. The official original backup and the
A–F clones from #2076 were not changed.

## Source and target boundary

The retained A `one-start-baseline` archive under
`/tmp/decepticon-rollback-latea-20261228/backups/one-start-baseline` supplied
each new, unique G–O clone. Each clone had its own `dcrollbacklate*` Compose
project, four volumes, and private home. The source is the published-v2-writer
one-start LangGraph store assembled with the otherwise official v2.2.2 backup;
it is not an ordinary published installation. The migration launcher/image
pair used in G/H/J is the historical source-built `auth-78b5c383` candidate,
not a current-main or immutable release artifact.

The launcher `migrate` command copies into the Quantum target, and the target
receipt can be committed before the atomic `.migrations.json` acknowledgment.
The recovered target must be verified against the stopped source before a
Migrated acknowledgment is written. No target copy should run on that retry.

| Clone | Measured state and action | Result |
| --- | --- | --- |
| G | Yes wrote target receipt 1; parent directory mode 0500 rejected atomic ack. Restore write permission, retry Yes. | Retry exit 0, Migrated ack. Target counts 3 threads / 4 checkpoints / 16 blobs / 1 receipt unchanged; source seven hashes unchanged. Raw `pg_dump` hashes differed only because its random `\restrict` token changed, so those raw hashes are not row-integrity evidence. |
| H | Same late ack failure, then historical launcher retry No. | No exited 0 and wrote Declined while receipt 1 and migrated rows remained. Source hashes unchanged. This is an actual false-safe acknowledgment. Later WIP Yes verified receipt and replaced Declined; tampered receipt SHA refused with ack/source unchanged. |
| J | Same late ack failure, then WIP verified Yes retry. | Exit 0. Normalized data-only `pg_dump` SHA and sorted row digests for all 14 public tables matched before/after; source seven hashes unchanged. |
| K | Persisted Declined ack with an empty, newly created Quantum DB and no migration receipt. | Noninteractive `decepticon migrate` exited 0 without a prompt; the receipt table remained absent. This is a normal fresh-target control. |
| L | Fresh source and an existing **empty** Quantum DB (`public` tables 0), choose No. | Initial WIP incorrectly refused on DB existence. After checking public tables, No exited 0, wrote Declined, left target tables 0 and source hashes unchanged. |
| M | Fresh source and a receipt-negative target with one synthetic public table, choose No. | WIP refused with exit 1; ack remained `{}`, table and source unchanged. With a historical Declined ack instead, the pre-provenance WIP startup gate returned nil. The revised gate returns an ambiguous-target error and preserves the ack and source. |
| N | Fresh source and **absent** Quantum DB, choose No. | Pre-provenance WIP exited 0, wrote Declined, and left the target DB absent. Creating a DB at No time would change existing behavior. |
| O | Fresh source and absent Quantum DB, choose No with provisional single-file provenance; then create a synthetic fresh DB and table. | No exited 0 and left DB absent. Subsequent `RequirePythonCheckpointDecision` accepted the same-cluster first target creation, with unchanged ack/source hashes. This is launcher-gate evidence, not an actual Quantum app first run. |

G/H/J logs and target digests, K/L/M/N/O TTY records, source SHA manifests and
probe output are retained in `/tmp/decepticon-ack-retry-20261228/`. G/H/J/K/L/M/N/O
PostgreSQL containers and networks were stopped without removing their
volumes. Temporary Go probe test files were removed after the actual function
calls; the retained M and O logs contain their exit results. Sensitive `.env`
values and raw database rows are not included here.

## Unresolved recovery states

An old Declined acknowledgment with a nonempty target and no receipt can mean
either normal fresh Quantum use or a failed copy before the receipt was
written. Historical states lack a distinguishing provenance marker. The WIP
gate refuses that ambiguous state without altering either store and directs
the operator to preserve both stores for review. Issue #1254 remains open.

The provisional new Declined provenance records PostgreSQL's
`system_identifier` and target DB OID or `absent` in the **same atomic ack file
replacement** as the decision. Restoring the same PostgreSQL data archive to
L and O produced the *same* system identifier in different Docker volumes, so
that database value alone does not bind the configured physical storage. The
final implementation must include the rendered/verified Compose mount identity
from #2080 and be replayed after #2080 merges. An `absent` target that is later
created on the same cluster remains ambiguous if an older helper directly
writes partial migrated rows without a prewrite intent marker. Full
pre-receipt crash recovery and parent-directory fsync durability are not
established here.
