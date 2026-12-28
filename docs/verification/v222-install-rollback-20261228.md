# v2.2.2 installation rollback qualification

Issue [#1254](https://github.com/BitterSecurity/Decepticon/issues/1254) requires a
previous executable to reopen restored data after an interrupted v3 upgrade.
This record separates backup mechanics from that release gate. No existing
installation or user volume was used.

## Exact old installation

The source was Git tag `v2.2.2`. Its unmodified `scripts/install.sh` ran inside
a Bubblewrap filesystem view that bound only a disposable directory over the
process's home. `VERSION=2.2.2 SKIP_PULL=true` left Docker images untouched.
The installer downloaded and checked the published configuration manifest and
Linux amd64 launcher, then wrote `.version` and exited 0. The installed
launcher SHA-256 was
`0916498688d10eafd751d1a11a4c153fe01c056c3945d607c06c8e6c6dfd7f93`;
the binary printed `Decepticon 2.2.2` with `--version`.

The disposable source root is
`/tmp/decepticon-rollback-2067-FZP7P4`. The installer wrote only under its
`user/` child. The published `decepticon-langgraph:2.2.2` image ID already
present locally was
`sha256:dfebfd8b01cab108abd66ce83b0ba30c4fbc43d3334b53c3504021f6640811cb`.
The published `decepticon-litellm:2.2.2` image was also present. This step
did not start the official stack.
The downloaded release `checksums.txt` records the same launcher hash.
`image-digests.txt` pins LangGraph to the image ID above, LiteLLM to
`sha256:cfe5dc1720d6e957c080cca3e5078b463fa0db8a7e1f76de62918d5caa63b5b9`,
Sandbox to
`sha256:bb01513e07b0af82fa7444824c37f00156a2c58f7c3757612048a86dc67bb943`,
and Skillogy to
`sha256:408b52a672160f85c3e16b685292f651937c712208cc3565df1e7fe4337d0aa0`.
The exact v2 Compose render has six default services: PostgreSQL, LiteLLM,
Neo4j, Skillogy, Sandbox and LangGraph.
The release tag `v2.2.2` (`d839e0ab`) and installed Compose bytes both have
SHA-256 `37c9cf130b37dba4af6fccf8443a8985c51b85e566fff3f79cce466e89ebc394`.

## Archive rehearsal

`scripts/qualification/v222_rollback_snapshot.sh` accepts only a disposable
root and Compose project. It checks that the project is stopped, each of the
four default state volumes belong to that project and have no running user,
no other running container has a bind mount overlapping the installed home,
no optional-profile volume exists, and the configured v2.2.2 home and launcher
are present. It archives the full
home and launcher separately from `langgraph_data`, `postgres_data`,
`neo4j_data` and `neo4j_logs`, then records archive and provenance hashes.
The archive helper image is pinned to Alpine digest
`sha256:d9e853e87e55526f6b2917df91a2115c36dd7c696a35be12163d44e6e2a4b6bc`.
Restore validates tar member paths and types, original project/home binding,
published launcher SHA and version before creating anything. It requires a
fresh target root and a project with no existing containers, volumes or
networks. A stopped but previously used project was refused before creating
the target root. A fresh `dcrollback2067r5` synthetic restore then exited 0
with the published launcher hash; that superseded probe root and its four
volumes were removed after verification. The restored `.env` is rebound
to that root, project and distinct ports in a private staging directory.
The four volumes are restored before the bound home is published at `user/`.
The original source `.env` is retained as
`.env.unbound` and cannot direct the clone back to the source installation.
It never deletes a source volume or installation. External symlinks are
refused, since copying a link alone would omit its target. Backups use mode
`0700` directories and `0600` archives because `.env` contains credentials.
The operator must keep the source stopped exclusively during the snapshot;
the preflight does not lock out a concurrent restart, which was not tested.
An archived `.env.unbound` is refused before restore so no existing user file
can be overwritten by that rename. Snapshot and restore check official
Compose bytes and rendered default-service bind sources; only paths inside
the archived home and `/dev/null` credential placeholders are accepted.

The first disposable rehearsal seeded an official v2.2.2 stopped seven-file
checkpoint fixture into `dcrollback2067s_langgraph_data`, plus synthetic
markers in the other three volumes. The final synthetic snapshot and restore
into separate `dcrollback2067r4_*` volumes exited 0. The restored launcher SHA matched the
published binary above. The seven restored checkpoint file hashes matched the
source; for example `.langgraph_ops.pckl` was
`e457b6f0d06c9e6ab7817dff7daaf5bc8cbbbd77af222131ea9f105b662450fe`.
These other three volumes contained markers, not database files. This proves
archive mechanics only. An unrelated running container mounted to the
checkpoint volume made the next snapshot exit 1 before writing a backup.
An unrelated running container with a writable bind mount of the installed
home also caused refusal before writing a backup and was stopped afterward.
After stopping that disposable writer, the snapshot exited 0; its backup
directory and `home.tar` measured `0700` and `0600`. A non-disposable root
(`/home/catow`) was rejected before any Docker access. A forged source
provenance, a rehashed tar archive containing `../escape`, and a rehashed
archive containing an outbound symlink each failed
before a target root or volume was created. The final `workspace` archive
restored into a fresh `dcrollback2067r4` project with a newly bound home
and port set. A benign workspace note had the same SHA-256 in both roots,
`95e5c333729317eb2df3eb48d8ac140c1adf7ad9f4fb12ad7845f777a98debbd`.
Rendered restored Compose name was `dcrollback2067r3` in the first rebound
probe and `dcrollback2067r4` after the atomic `.env` stage change. Its LangGraph
workspace and telemetry binds resolved under the restored root, not the
source root. The restored launcher printed `Decepticon 2.2.2` with
`--version`. No restored service was started in this rehearsal.

Later defensive probes refused a `user` parent symlink and a `.local`
launcher parent symlink before backup, and an unlabeled volume with a
colliding target name before target-root creation. A rehashed archive with
modified Compose bytes failed the tag-byte check. A workspace override
outside the archived home failed the rendered-mount check. A rehashed archive
with a benign existing `.env.unbound` file was refused before target creation;
that archived file remained unchanged. A controlled failure on the second
target-volume creation left `root/user` absent, with the source `.env` only
under the staged `.env.unbound` name and a target-bound `.env` in the stage.
The first partial volume was retained for inspection. This tests interruption
during restore, not a crash or power loss.
After pinning the helper image digest, a fresh synthetic `dcrollback2067r6`
restore exited 0; the final launcher hash and rendered Compose mounts matched.
Its superseded root and four volumes were removed after verification.

The measured archive commands, with disposable names, were:

```sh
bash scripts/qualification/v222_rollback_snapshot.sh snapshot \
  /tmp/decepticon-rollback-2067-FZP7P4 dcrollback2067s \
  /tmp/decepticon-rollback-2067-FZP7P4/backups/workspace
bash scripts/qualification/v222_rollback_snapshot.sh restore \
  /tmp/decepticon-rollback-2067-FZP7P4/backups/workspace \
  /tmp/decepticon-rollback-2067-restored4 dcrollback2067r4 27000
```

Each backup and restore target must be new when rerunning these commands.

## Stopped full default-profile restore

After the shared image build released its slot, the missing official v2
Sandbox and Skillogy images were pulled by their release digest. The exact
tagged Compose also used `postgres:17-alpine` at
`sha256:84962f84a57fd2e6333de040999ad81cb6497e10bbf428579955fec06c5db325`
and `neo4j:5.26.28-community` at
`sha256:ff32db30b2baff97971e441b46bfd9c832c1b62c970398ef579244c06b21d357`.
These two base-image digests were measured locally; the v2 release file pins
the Decepticon images, not these base images. C: free space was 33 GiB before
pulls and 31 GiB after them.

The `dcrollback2067f` project used separate 28000-range ports. All six
official default services reached healthy with `--no-build --wait`. A
published-writer stopped Python fixture was copied into its LangGraph volume.
The old API returned the original thread
`01a2b7c6-8bed-7ba3-a17d-4cb7eff0a468`, checkpoint
`1f201fcc-f3e7-6568-8000-29fadc02bb26`, two messages and no next task.
The disposable PostgreSQL `litellm` database held one benign probe row; the
Neo4j probe node existed among 2142 nodes. `pg_dumpall` was saved mode 0600
with SHA-256
`2660980d96a23436cb1599e1bab6bc8bc08fe8c0ef2a8e92657e653023aca0c1`.
The workspace held the benign note above.

After stopping every source container, the snapshot helper archived the home,
published launcher and the four actual default volumes into
`/tmp/decepticon-rollback-2067-FZP7P4/backups/full-v2-default`. The manifest
SHA-256 is
`73c8bd6c80b9b7d887706ebc60745cb5ab30435201be49e20015a53fcb953ae8`.
Restore into the fresh `dcrollback2067rollback` project and
`/tmp/decepticon-rollback-2067-reopen` root exited 0. Before restarting,
file-by-file hashes were identical for all four source and restored volumes:
7 LangGraph files, 1669 PostgreSQL files, 90 Neo4j data files and 5 Neo4j log
files. The original project stayed stopped and its volumes were untouched.

The restored six-service v2.2.2 stack again reached healthy. The old API read
the same historical checkpoint ID and two messages. The restored PostgreSQL
probe row and Neo4j probe node read back; the Neo4j node count remained 2142.
The restored v2 API created a separate benign thread, accepted a one-message
state update with HTTP 200, and returned that message from its new checkpoint.
The previous published launcher printed `Decepticon 2.2.2` and its `doctor`
reported Docker, Compose, config and LangGraph OK. `doctor` exited 1 only on
the deliberately unconfigured model authentication; an interactive
`start --resume` and first model response were not measured.

Published v2 startup itself changed `.langgraph_ops.pckl` on both launches:
the original fixture hash `e457b6f0...` became `6a5f189f...` on the source
startup, then `d9806ed4...` after restored startup. This matches the known
non-idempotent default assistant registration tracked by #2034; it is not a
byte-for-byte post-start restore claim. The pre-start volume copies matched.

With the final staged-restore code, the stopped full source was snapshotted
again as `full-v2-final`; its complete `SHA256SUMS` manifest matched the
earlier full backup byte for byte (manifest SHA-256
`73c8bd6c80b9b7d887706ebc60745cb5ab30435201be49e20015a53fcb953ae8`).
The duplicate `full-v2-final` archive was removed after that equality check;
`full-v2-default` remains the retained copy.
The final code restored the full backup to a fresh `dcrollback2067final`
project and root. The published home passed the rendered Compose mount check
and retained the published launcher hash. All six previous-version services
became healthy. The historical checkpoint again had two messages and no next
task; both database probe records read back. A benign HTTP 200 state
write/read created checkpoint `1f2025ab-2984-66cd-8000-23e0f4cdcb2a`.
The final stack was stopped.

At source head `c4df581f` (the final safety implementation before this
evidence-only update), a fresh `full-v2-exact` snapshot again had the same
complete manifest SHA-256 above. Restore into a new `dcrollback2067exact`
project and `/tmp/decepticon-rollback-2067-exact` root exited 0. Before
startup, all source and restored file hashes matched for the four volume
counts: 7, 1669, 90 and 5. All six published v2 services reached healthy;
the old checkpoint `1f201fcc-f3e7-6568-8000-29fadc02bb26` had two messages
and no next task; PostgreSQL and Neo4j probe records read back. The previous
API accepted a separate benign HTTP 200 state write/read at checkpoint
`1f2025c0-9a59-6d9a-8000-81bca3285552`. This exact-source stack was
stopped. The duplicate `full-v2-exact` archive can be removed after review.

## Candidate migration refusal before receipt

A second disposable clone of the untouched stopped backup was restored at
`/tmp/decepticon-rollback-2067-upgrade`, project `dcrollback2067up`, with
separate 30000-range ports. The published previous installation was retained
in the backup and in the first reopened clone. Only this upgrade clone's
launcher was replaced. The candidate launcher was built from PR #2045 source
whose Go launcher tree matched its later head `78b5c383`, with version label
`auth-78b5c383`. Its SHA-256 was
`25b17ac194c301797e629c20267dfcbec032d1f5e70c3ff5f01ee7cbd2ecc020`.
The paired locally built candidate image was tagged only as
`ghcr.io/bittersecurity/decepticon-quantum-agent:auth-78b5c383`; image ID
`sha256:1f8fe5e30d307748f99fc395cf35558c1f7a832b77566725468889da04c29466`.
These are source candidates, not published v3 release artifacts.

The upgrade clone had a readable `{}` `.migrations.json` owned by the
non-root launcher user (UID 1000) with mode `0400`. That would make a later
ack write fail while permitting `loadAcks` to read it. A directory at this
path was ruled out because it fails in `loadAcks`, before migration. The
actual `decepticon migrate` run selected **Yes, migrate** and exited 1
earlier, with:

```text
decode failed: ops system assistant decepticon ID b4beb031-4e87-5408-99e1-66c7ab19cfeb matches assistants 1 versions 2; migration refused before target writes
```

This is the v2 startup duplicate-version condition documented in #2034.
The candidate correctly refused the ambiguous source. All seven source
checkpoint file SHA-256 values matched their pre-run values; the ack file
remained the original `{}` with mode `0400`; the newly created
`decepticon_quantum` database had zero public tables. The target receipt and
ack-write failure were **not reached**, so this run does not establish
post-receipt rollback. The candidate PostgreSQL container was stopped after
inspection. The prior-binary read/write receipt above was measured on a
separate restored clone, not after this attempted migration.

After that refusal, the same untouched backup was restored to a **third**
disposable root `/tmp/decepticon-rollback-2067-afterrefusal`, project
`dcrollback2067after`, on 31000-range ports. All six previous-version services
reached healthy. The published v2 API again read the original historical
checkpoint `1f201fcc-f3e7-6568-8000-29fadc02bb26` with two messages and
no next task. The PostgreSQL and Neo4j benign probe records both read back.
The previous v2 API created another benign thread
`01a2ba20-255c-73a2-b6d2-8d95248ee30b`, wrote one HumanMessage with HTTP
200, and read it back from checkpoint
`1f202589-b35a-6c3f-8000-ac158c642a39`. This third stack was then stopped.
It proves previous-version reopening and a benign write from the retained
archive after this pre-receipt refusal; it does not prove reopening a target
that was partially migrated.

A faithful late-write interruption still requires a valid, unambiguous
stopped v2 source and measurement of the target receipt before ack failure,
followed by previous-binary reopening from an independently restored clone.
This attempt instead demonstrates fail-closed refusal for a real official-v2
source that acquired duplicate default assistants on startup.

No immutable v3.0.0-rc launcher or full image set exists, so this is a
source-side Linux default-profile restore and pre-receipt refusal measurement,
not the required released-artifact rollback receipt. Windows/macOS, optional
web/C2/BHCE volumes, custom assistants, crons, pending runs, old Work pins,
actual model responses and power loss remain outside this result.
`decepticon remove --preserve-workspace` is not a rollback mechanism: it
removes database volumes.
