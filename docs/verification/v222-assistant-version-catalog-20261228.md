# Read-only v2.2.2 assistant version catalog

Issue [#2034](https://github.com/BitterSecurity/Decepticon/issues/2034)
remains open. The published v2.2.2 writer
`sha256:dfebfd8b01cab108abd66ce83b0ba30c4fbc43d3334b53c3504021f6640811cb`
appends eleven duplicate system assistant version-1 rows per restart. Quantum's
`lgs_assistant_version` primary key is `(assistant_id, version)`, so ordinary
target rows cannot represent all of that visible history. The migrator still
refuses those sources before target writes.

`python_checkpoint_migrate catalog SOURCE` is an **optional internal diagnostic
audit**, not an operator upgrade step, migration, or recovery claim. The
user-facing upgrade interface remains the single `decepticon migrate`
command. The catalog requires exactly seven regular source files,
checks the existing live-writer heuristics, copies the source to a temporary
snapshot, verifies all seven file hashes before and after parsing, and uses
the bounded Rust pickle reader. It never invokes Python pickle loading, opens
a target database, or emits config, context, metadata, names, thread payloads
or credentials. An unsupported pickle shape or unknown assistant field stops
the report instead of omitting a row.

Each current assistant and assistant-version row has its **zero-based absolute
index in the corresponding source list**, ID, version, timestamps, and a SHA-256
of its normalized decoded fields. The raw pickle record cannot generally be
given an independent contiguous byte span because protocol-2 memo references
can cross record boundaries. The exact raw bytes remain in the seven-file
archive from [PR #2075](https://github.com/BitterSecurity/Decepticon/pull/2075).
The durable row locator is `(source_inventory_sha256, source_ops_sha256,
collection, source_index)`. `source_inventory_sha256` is SHA-256 of compact
`serde_json::to_vec` serialization of the seven `SourceFile` objects sorted by
filename, with fields in `name,bytes,sha256` order. It is **different** from
the mode-bearing #2075 archive-manifest digest. The normalized row hash is a
comparison aid, not a replacement for the raw source or a proof of original
pickle byte identity.

The report marks the first assistant row selected by v2's ID lookup, the
unfiltered `get_versions` rank, and the first source row that v2 `set_latest`
would select for each `(assistant_id, version)`. Published
`langgraph_runtime_inmem/ops.py` builds the versions list in source order,
performs a stable descending version sort, and uses `next(...)` for
`set_latest`. Metadata/auth filters can change a particular API response; the
reported rank is explicitly **unfiltered**. V2 `set_latest` updates config,
metadata, version, name, description and timestamp, but leaves graph ID and
context; Quantum's current method also changes graph ID. Thus this catalog
does not establish target API parity or make duplicate rows safe to insert.
`old_api_set_latest_first_match` names the unfiltered source row that would
be chosen **after** current-assistant lookup and authorization succeed; it is
not an authorization result or a guarantee that the request can run.
An orphan version row remains in the catalog with a null API rank and false
first-match marker: the published v2.2.2 `get_versions` and `set_latest`
implementations first look up a current assistant and return 404 if absent.
The row is still preserved by its source ordinal in the opaque archive.

For offline qualification, stop the v2 writer and make a separate installation
backup. Prefer running this optional diagnostic against a **verified export to
a fresh path** from #2075:

```sh
python3 scripts/qualification/v222_opaque_ledger.py verify /absolute/ledger
python3 scripts/qualification/v222_opaque_ledger.py export /absolute/ledger /absolute/new-export
python_checkpoint_migrate catalog /absolute/new-export > /private/catalog.json
```

Keep the report private: assistant IDs and timestamps can identify an
installation. The live-writer check observes temporary files and processes'
working directories, not every Docker bind-mounted writer. Source quiescence
is an operator requirement, not a lock proven by this command. Preserve the
opaque archive and original seven-file source for rollback. Running the old
binary on an exported copy will itself append duplicate versions on restart.

## Local qualification

Three read-only official seed-only states contained 21 assistants and
21 → 32 → 43 versions. Catalog output had 21 → 32 → 43 rows, with zero →
eleven → twenty-two nonfirst duplicate `(assistant_id, version)` rows;
all seven source SHA-256 values were unchanged after each catalog run. The
source inventory digests were:

| State | `source_inventory_sha256` |
| --- | --- |
| Initial | `692cff69b8f246e02f0a1ed88ec970806b3f7e9c3b02cd7ed2cb541654cf49c0` |
| One restart | `00d58b4e6e56ce4e9a7fddb29184fd2d245ffbbcefd723c5ee985dd67fd0c4f4` |
| Two restarts | `e42a6e48fb32129f2c5b821ee85f8a6a8abe1f44332f7a4307c6b8066ae88d46` |

On a fresh disposable official 21/32 clone started once more, all 21 current
assistant version/timestamp pairs and all 43 per-ID version/timestamp lists
returned by the old HTTP API matched the stopped-source catalog's ranks.
On a separate restarted clone, canonical SHA-256 of every complete old-API
JSON row also matched the catalog's normalized field SHA: 21/21 current
assistant rows and 43/43 version rows. This checks decoded fields without
printing config or metadata in the catalog or committing the API response.
The 21/21 and 43/43 field-hash comparison passed again after the private
snapshot prerequisite #2081 merged. The catalog canonicalizes UUID text
before grouping and hashing; a synthetic mixed-case UUID regression passed.
An independently modified default generated a visible edited v2; after a
published restart its current row reset to new v1 while the catalog retained
the edited v2 and three distinct v1 source ordinals. An official custom
assistant v1/v2 fixture reported 22 assistants, 23 versions and current v2;
an official rollback fixture reported current v1 with both custom versions.
All source SHA sets stayed unchanged. These histories must not be silently
deduplicated or inferred from the maximum version number.

The #2075 archive→verify→export path restored an official 21/32 source into
a fresh disposable directory with seven identical hashes. The published old
binary read all 32 pre-restart visible version rows across 21 assistants,
then appended its expected eleven new rows. The original archive still
verified afterward. This proves old-binary readback on that disposable
source only, not a complete installation rollback.

Four isolated Postgres databases tested the existing migrator against the
official 21/32 and 21/43 sources, the modified-default clone and the
custom-rollback clone. Each migration exited 1 on duplicate system versions,
left zero public target tables and kept seven source hashes unchanged. No
duplicate version conversion write was made. Focused Rust unit and CLI tests
passed 11/11 and 8/8 on main after #2082; focused Clippy `-D warnings` also
passed. The catalog CLI test includes a synthetic config secret
that must be absent from output and an unknown-file refusal. Full image,
installed launcher, real user volume and any v3 API conversion of duplicate
rows remain unverified.
