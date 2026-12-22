# Reference cache invalidation, 2026-12-17

Task start: `origin/main` at `1de0738a200c84faedb4b9333147bcadd0d837a1`.
After the fix, the branch was rebased onto `origin/main` at `3d21a793`.

## Cause and boundary

The hosted Rust all-target run for PR #1494 reported that the methodology reader
returned `new chapter` before the test's own hydration call. The test had cached
`old chapter`, then replaced its file without changing the repository directory
mtime. The old `hydrate::invalidate_readers()` cleared all five process-wide
reference caches after **any** successful source update. Another test's hydration
could therefore remove this test's entry. `methodology::load_chapters` also clears
its bounded cache at 32 distinct repositories, so an assertion that a stale entry
must survive until this test's own hydration is invalid under parallel execution.

The cache keys are canonical repository paths, except recipes (repository path plus
limit) and PoC indexes (canonical root). The two viable shapes were (1) clear every
cache entry for the updated root or (2) clear only the updated source's entry in
that root. Shape 2 matches the actual write boundary and leaves unrelated readers
stable. Hydration and the analyst fetch adapter now pass the canonical root and
updated source slug to one invalidation dispatcher. Each reader removes only its
matching key. HackerOne still advances its epoch so an in-flight load cannot
repopulate the invalidated entry. The old pre-hydration stale-value assertion was
removed; the post-hydration fresh-value assertion remains. A local-map unit test
checks that deleting one methodology entry preserves another, without relying on
process-wide cache state or test scheduling.

## Verification

- `rustfmt --edition 2024` on the eight touched Rust files: exit 0.
- `git diff --check`: exit 0.
- Focused test command: `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime references:: --lib`.
  Initially exited 75 before Cargo ran: Windows C: 4.1 GiB free (5 GiB required),
  WSL 753.6 GiB free (20 GiB required). After measured C: recovery on December 17,
  the same command passed all 47 selected tests at head `27c021e8` (exit 0).
- `bash scripts/dev-rust.sh test -p decepticon-quantum-runtime --all-targets`:
  exit 0 at head `27c021e8` on December 17. This includes the parallel library
  suite and integration test binaries. Tests requiring external OpenShell, a live
  model provider, or a disposable Neo4j were ignored by their normal gates.
- Hosted exact-head CI run [49887465485](https://github.com/BitterSecurity/Decepticon/actions/runs/49887465485)
  passed Rust fmt, check, test, and Clippy, plus the required CI OK status.
  The local and hosted results do not exercise a live OpenShell gateway.
