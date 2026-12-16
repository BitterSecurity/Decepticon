# Quantum artifact cutover primitives: verification

This PR is a default-off prerequisite for #1436. It does not change the
production artifact tools or authorize workspace migration.

## Implemented contract

- `migration_inventory.rs` discovers Quantum thread IDs from every `lgs_thread`
  row and artifact-channel checkpoint blobs/writes under a read-only
  repeatable-read transaction. It reports identity conflicts, missing parents,
  forks and active runs. It does not decode registry blobs or prove exhaustive
  cross-runtime candidate inventory.
- `views.rs` derives immutable revision snapshots, current Markdown, aliases,
  information-log projection and registry JSON from one registry. A Python
  fixture comparison checks the exact bytes against existing materialization.
  `cutover.rs` binds pending PG intent, immutable publication and ready update,
  and regenerates a pending view set from the stored registry on retry.
- `managed_reader.rs` pins one ready revision per resolver instance. Protected
  `read_file`, `ls`, `glob` and `grep` use manifest paths and full-content hash
  verification. Unregistered protected paths are rejected. Mixed root, plan
  and report paths are rejected until a safe ordinary-file overlay exists.

## Checks

- `cargo fmt --all -- --check`: passed in the task worktree.
- `git diff --check`: passed in the task worktree.
- `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-agent artifact::views::tests --lib`:
  deferred by the shared build coordinator, exit 75; Windows C: had 0.1 GiB
  free, below the 5 GiB threshold. No local Cargo or PostgreSQL test pass is
  claimed. Exact-head hosted CI results will be recorded on the PR.

## Remaining activation gates

Python checkpoint and physical file candidates, writer freeze and permanent
legacy writer revocation, ready bootstrap, all production reader/writer and
specialist-return connections, OPPLAN ownership, mixed-directory listing,
symlink provenance and real admitted OpenShell testing remain unverified.
The existing same-UID Bash process can mutate files; the manifest reader
detects changed content through PostgreSQL hashes, but cannot inspect an
otherwise equal-content symlink with the current file transport.
