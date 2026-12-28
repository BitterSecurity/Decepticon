# Private Python checkpoint migration snapshot

The existing `python_checkpoint_migrate` helper copied all seven v2.2.2
checkpoint files into a temporary directory before decoding. `WorkDir::create`
used ordinary `create_dir`, which can make both directories mode `0755` under
the host umask. `fs::copy` carries a source file's mode into the snapshot.
The helper also deleted its guessed temporary path before creation. A stopped
source can contain credentials or user state, so the copy must be private and
the temporary name must never cause removal of an existing path.

This change creates a random exclusive root with `tempfile::Builder` and
requests mode `0700` **in the mkdir call**, creates its `source` child with
mode `0700` in its mkdir call, and sets each copied file to `0600`. The owned
temporary root cleans up on drop; no pre-create `remove_dir_all` runs. On a
permission or creation failure, decoding and target writes do not begin.
The source file bytes and modes are unchanged. This affects `migrate` and
`verify`, which both use the same snapshot code. It does not change which
v2 sources are eligible for Quantum conversion.

## Local measurements

- Before the fix, a focused mode test measured a default temporary root at
  `0755` (actual decimal mode 493), disproving the assumption that default
  `tempfile` alone is private. The corrected root/source are `0700`, and a
  copied synthetic file from a `0644` source is `0600`. The random temp path
  is removed on drop, while a pre-existing marker directory remains. An
  `000` parent was refused without a created entry on this non-root runner;
  that permission test does not establish behavior under a privileged UID.
- Focused migrator Rust tests: 8/8 unit and 7/7 CLI pass. Focused Clippy with
  `-D warnings` and Rustfmt pass. Source-built debug helper SHA-256:
  `810a85d0082cf774fe41a40cc14546cf7ab00c948e6815e4bdad3e0fcde2da78`.
- A fresh copy of the stopped published v2.2.2 positive source migrated to a
  disposable Postgres database and separately verified, both exit 0. Target
  counts were 3 threads, 4 checkpoints and 1 receipt; all seven source SHA
  values stayed identical. The published 21/32 duplicate-system source still
  exited 1 before target writes in a second fresh database (zero public
  tables), with its seven source SHA values unchanged.

This is snapshot confidentiality and collision safety, not proof of a full
installed v3 upgrade. The helper's live-writer heuristic does not cover every
Docker mount namespace; stop the v2 writer and keep an independent backup.
Unknown or unsupported source data still refuses migration.
