# Rust chat work index, local verification

The host-owned `WorkStore` takes the already resolved `DECEPTICON_HOME` path.
It creates `state/engagements/index.sqlite` and commits a generated work ID
and its first user message in one SQLite transaction. A repeated client request
ID returns the original work if the message bytes match, and rejects changed
content. The initial state is `Provisioning`.

The store leaves `workspace/<id>` and `state/engagements/<id>` absent. A later
trusted service transition must create and verify those paths, then advance to
`Interviewing` before a Quantum intake model call. This unit provides no
scope approval, run admission, OpenShell sandbox or model-callable endpoint.
It does not write `plan/roe.json` or `plan/.started`.

## Local checks

- `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime work_store::tests --lib`: 8 passed, 0 failed, 457 filtered out. Cases cover reopen persistence, same and conflicting retries, two concurrent clients, title-only rename, invalid input, host path separation and Unix symlink rejection.
- `bash scripts/dev-rust.sh --focused clippy -p decepticon-quantum-runtime --lib -- -D warnings`: passed.
- `bash scripts/dev-rust.sh fmt --all -- --check`: passed.
- `git diff --check`: passed.

SQLx 0.9.1 and its existing locked SQLite driver are used; the lockfile adds
SQLx as a direct runtime dependency without changing its resolved version.
SQLite uses WAL, foreign keys, a five-second busy timeout, one connection per
pool and synchronous `FULL`. The controlled state directories are set to mode
0700 and the index file to 0600 on Unix.

Linux tests do not prove Windows ACL or reparse-point hardening, OpenShell
mount isolation or recovery of future workspace/protected-state creation.
Before model calls or execution, the future service must verify the canonical
workspace, protected state path and live binding on the target platform.
Independent review found no blocking issue in this metadata-only unit. The
store still permits separate processes to open writer pools; service ownership
must enforce one writer before CLI, TUI and desktop share it. Schema migration
and version checks are required before the first database schema change.
