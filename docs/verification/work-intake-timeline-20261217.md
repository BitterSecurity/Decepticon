# Work-owned intake timeline verification

The task worktree started from fetched `origin/main` `a281298e` and uses the
official Entire project hooks. This PR moves only the durable intake-turn
storage and private service boundary from the old desktop stack. It does not
claim or run an agent, publish RoE, or create an OpenShell sandbox.

## Source disposition

| Source | Disposition in this PR |
| --- | --- |
| `71beade1` | Carried the v2 schema, first-turn backfill, idempotent work turn persistence and typed turn view into current `WorkStore`. Exposed turns through the current private Axum service, since the old desktop stdio/Tauri bridge is not on `main`. |
| `6d05b3b4` | Replaced its v0 backfill test with v0 and v1 integration migrations against the current store and a reopen check. |
| `96141201` | Carried the one-turn page bound for 1 MiB escaped messages into the private service contract. The old React pagination and stdio changes remain pending with the desktop bridge. |

No old `CHAGELOG.md` entry was copied. The normal generator will append this
merged PR in a later dedicated sync PR.

## Local measurements

| Check | Result |
| --- | --- |
| Linux `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime --test work_store --test work_service_local` | 13 store and 3 service tests passed. |
| Linux `bash scripts/dev-rust.sh --focused clippy -p decepticon-quantum-runtime --lib --test work_store --test work_service_local -- -D warnings` | Passed. |
| Native Windows `cargo.exe +1.100 test --locked --test work_store --test work_service_local` through `with-build-slot` | 11 store and 3 service tests passed against the real Windows SQLite and loopback server. |
| `cargo fmt --all`, `git diff --check` | Passed. |

The native target was `C:\Users\<user>\AppData\Local\decepticon-quantum-target`.
The latest Windows test executables were retained under its
`debug\build\decepticon-quantum-runtime\...\out` directory. The same path is
the native target selected for this task; no separate installer exists in this
slice. The Windows command exited 0 after 1m 33s of compilation and ran both
test binaries. Linux and Windows both exercised v1 database upgrade,
first-message backfill, request byte binding, service restart, bounded paging
and unauthorized access.

The stage has no model invocation, RoE approval, sandbox admission, rendered
React screen or Tauri package to verify. Those are later integration gates.
