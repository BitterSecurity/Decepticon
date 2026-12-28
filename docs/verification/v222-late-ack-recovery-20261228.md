# Disposable v2.2.2 late acknowledgment recovery boundary

This is a Linux Docker qualification for #1254, following the safe snapshot
helper in #2073. It is **not** a full v3 rollback or a current-main release
qualification. No user installation, original backup, or published writer
fixture was modified. No model, agent run, or target workload was invoked.

## Inputs and synthetic baseline

- Current documentation base: main `1dd9482c51d06c8c4c58cd48c7d26b4e4137af4f`.
- Untouched official v2.2.2 full-install backup:
  `/tmp/decepticon-rollback-2067-FZP7P4/backups/full-v2-default`, manifest
  SHA-256 `73c8bd6c80b9b7d887706ebc60745cb5ab30435201be49e20015a53fcb953ae8`.
  Its LangGraph source already has duplicate system version rows after a v2
  restart, so it correctly refuses migration before any target writes.
- Stopped, published-v2-writer one-start checkpoint source:
  `/tmp/decepticon-v222-qualification-Xap03k/source-positive`, with seven
  files matching `positive-inspect.json`; ops SHA-256 `e457b6f0d06c9e6ab7817dff7daaf5bc8cbbbd77af222131ea9f105b662450fe`.
  Read-only inspection in the published v2.2.2 image found 21 assistants,
  21 distinct `(assistant_id, version)` keys (all version 1), three threads,
  zero runs and zero crons.
- Restored the official backup to new project `dcrollbacklatea` under
  `/tmp/decepticon-rollback-latea-20261228`, with no containers running. Only
  **that disposable clone's** LangGraph volume was replaced from the stopped
  one-start source. The other three volumes and installed home came from the
  official backup. The restore helper's generated `.env.unbound` was preserved
  privately before removing it from this disposable clone so the helper could
  snapshot the combined baseline. This assembled installation is synthetic.
- The new baseline backup is `A/backups/one-start-baseline`, with manifest
  SHA-256 `c3a28c413bfc63933fce34167e267e1a792fa070c4f2cdd99f00748b96bb8eab`.
  Four file-level manifests contain 7 LangGraph, 1669 PostgreSQL, 90 Neo4j
  data and 5 Neo4j log files. Fresh projects `dcrollbacklateb`,
  `dcrollbacklatec`, and `dcrollbacklated` used separate 35000, 36000, and
  37000 port ranges. B and C's four pre-start manifests matched A byte for
  byte; D's seven source files matched A.

The safe helper was run through the shared build slot. The actual archive
calls (each root/project was unused before restore) were:

```sh
bash scripts/qualification/v222_rollback_snapshot.sh restore \
  /tmp/decepticon-rollback-2067-FZP7P4/backups/full-v2-default \
  /tmp/decepticon-rollback-latea-20261228 dcrollbacklatea 34000
bash scripts/qualification/v222_rollback_snapshot.sh snapshot \
  /tmp/decepticon-rollback-latea-20261228 dcrollbacklatea \
  /tmp/decepticon-rollback-latea-20261228/backups/one-start-baseline
bash scripts/qualification/v222_rollback_snapshot.sh restore \
  /tmp/decepticon-rollback-latea-20261228/backups/one-start-baseline \
  /tmp/decepticon-rollback-lated-20261228 dcrollbacklated 37000
```

B and C used the same baseline archive and unique roots/projects/ports noted
above. A was stopped before its LangGraph volume replacement and snapshot.

## Failed injection, then measured late failure

The candidate launcher and image are **historical source builds** from #2045:
launcher SHA-256 `25b17ac194c301797e629c20267dfcbec032d1f5e70c3ff5f01ee7cbd2ecc020`,
version `auth-78b5c383`; paired image ID
`sha256:1f8fe5e30d307748f99fc395cf35558c1f7a832b77566725468889da04c29466`.
They are not current-main or immutable RC artifacts.

An initial B-clone injection made the existing `.migrations.json` mode 0400
and confirmed direct `os.WriteFile` fails as launcher UID 1000. The actual
launcher writes an atomic temporary file and renames it over the old ack,
so migration instead **succeeded**: exit 0, target receipt 1, 3 threads,
4 checkpoints, 16 blobs, 0 writes; the ack changed to mode 0600. This is a
positive migration diagnostic, not late-failure evidence. B was stopped and
retained for inspection.

Fresh D came from A's untouched combined baseline, not B. Its `{}` ack was
readable, and its `.decepticon` directory was made mode 0500. As UID 1000,
reading `.env` and ack succeeded, while a separate `CreateTemp` probe in that
parent directory returned `PermissionError`. With an interactive **Yes**,
`decepticon migrate` exited **1** at the actual late ack operation:

```text
open .../.decepticon/.migrations-1480699100.tmp: permission denied
```

The candidate had already written target data: 3 threads, 4 checkpoints,
16 blobs, 0 pending writes, and **1 migration receipt**. A separate paired
image `python_checkpoint_migrate verify` against D's read-only source and
PostgreSQL target exited **0** with `migration receipt verified`. All seven D
source file hashes remained equal to the pre-run manifest; the ack remained
`{}` with identical before/after SHA-256
`ca3d163bab055381827226140568f3bef7eaac187cebd76878e0b63e9e442356`.
D's PostgreSQL container was stopped and all D state retained.

The initial D terminal stream was not captured to a file. To close that
evidence gap without changing A/B/C/D, two more unique clones were restored
from A: E (`dcrollbacklatee`, 38000-range ports) and F (`dcrollbacklatef`,
39000-range ports). Saved interactive transcripts show E reproduced the 0400
existing-ack false injection: success, `COMMAND_EXIT_CODE="0"`, and an ack
replacement. F reproduced the 0500 parent-directory injection: `.env`/ack
readable, same-UID CreateTemp denied before migration, then actual
`.migrations-*.tmp: permission denied`, `COMMAND_EXIT_CODE="1"`. Both targets
had 3 threads, 4 checkpoints, 16 blobs, 0 writes and one receipt. F's ack and
all seven source hashes stayed unchanged; separate paired-image `verify`
exited 0. E/F PostgreSQL containers were stopped; their state was retained.
These are independent replays, not a rewrite of the original D result.

The actual TTY command used `HOME`, `DECEPTICON_HOME`,
`DECEPTICON_COMPOSE_PROJECT`, and `DECEPTICON_STACK_NAME` set to D's unique
clone and project, then ran D's installed historical candidate `decepticon
migrate`; the operator selected **Yes**. `python_checkpoint_migrate verify`
ran separately in the paired candidate image with D's LangGraph volume
read-only and its Postgres container network. The target URI password came
from D's private `.env` and was redacted from the recorded output.

## Previous-binary reopen

C was independently restored from the same pre-migration A backup. Before
startup, **all four** volume file manifests matched A. The published v2.2.2
launcher hash was `0916498688d10eafd751d1a11a4c153fe01c056c3945d607c06c8e6c6dfd7f93`
and `--version` printed `Decepticon 2.2.2`. All six published v2.2.2 services
became healthy. The old API returned HTTP 200 for historical thread
`01a2b7c6-8bed-7ba3-a17d-4cb7eff0a468`, checkpoint
`1f201fcc-f3e7-6568-8000-29fadc02bb26`, two messages and no next task.
PostgreSQL `rollback_probe_2067` retained its benign marker row; Neo4j
retained one `RollbackProbe2067` node among 2142 nodes. C's services were
stopped without deleting volumes. This was readback only; no state update,
agent/model request or target operation occurred.
The second read-only C startup produced `C-api-redacted.json`, a **derived
redacted summary** of the HTTP response (status 200, exact checkpoint ID,
two-message count and empty `next` list), not the raw response body;
`C-pg-probe.txt` and `C-neo4j-probe.txt` record the benign marker counts.

## Limits and retained evidence

The result demonstrates a receipt-positive/ack-negative boundary and an
independent previous-binary readback from a **synthetically assembled**
stopped baseline. It does not demonstrate restoring the mutated D database
into the old runtime, arbitrary source rows, power loss, Windows/macOS,
current-main candidate behavior or a published v3 RC. Published v2 startup
itself mutates ops assistant version history as tracked in #2034, so post-start
volume bytes are not expected to equal pre-start hashes. #1254 remains open.

Local file manifests, D verify output, and B diagnostic counts are retained
under `/tmp/decepticon-late-ack-evidence-20261228/`. Its `replay/` subdirectory
holds E/F redacted terminal transcripts and exit files, F independent verify,
D ack-after SHA and target SQL counts, and C's redacted API/DB readback. The A
baseline archive, B/C/D/E/F disposable volumes and homes, original backup, and one-start
source remain available for independent review. No real installation was used.
A compact copy excluding raw terminal recordings and private `.env` data is
under `~/.local/state/storage-maintenance/receipts/decepticon-pr2076-late-ack-20261228/`.
`pytest -q scripts/changelog/test_sync.py` passed 13 tests; `git diff --check`
passed. The local pytest run emitted one pre-existing `asyncio_mode` config
warning. Hosted checks and independent review are separate gates.
