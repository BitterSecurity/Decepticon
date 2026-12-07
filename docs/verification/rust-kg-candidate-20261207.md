# Rust KG candidate tool verification

This record covers the proposed, unregistered Quantum `kg_add_candidate` tool.
It does not qualify a release.

## Contract and boundary

The tool reads `kg_engagement`, falling back to `engagement_name`, from Quantum
state. The model cannot supply that scope as a tool argument. A single
parameterized Neo4j statement MERGEs a `Candidate` by the Python key and the
engagement, and optionally links a repository node only when its legacy ID is
found under the same engagement. The relationship also carries that scope.
The candidate and edge IDs preserve the legacy SHA1-derived format. The
response contains the legacy ID, kind, label, severity, and engagement-scoped
node/edge counts.
The write records the Quantum tool-call ID as `source_episode_id` and the
scanner role as `created_by`.

This is a candidate-specific backend, not a port of the full Python `KGStore`.
It avoids the Python legacy graph-wide load/save path. The selected driver is
[`neo4rs` 0.8.0](https://docs.rs/neo4rs/0.8.0/neo4rs/struct.Graph.html), the
latest stable release available at implementation time; Cargo lists
0.9.0-rc.11 as a prerelease. The tool remains unregistered until plugin graphs
and KG reads are implemented.

The response echoes the scanner-supplied path in its label, so
`kg_add_candidate` is included in Quantum's untrusted-tool-output list.
The store creates the existing Neo4j `Candidate(key, engagement)` uniqueness
constraint with `IF NOT EXISTS` when it connects, before any tool is built.
This guards concurrent `MERGE` writes on a fresh Rust-only database. A live
Neo4j transaction and concurrent-write check are still required before
activation.

## Local checks

Source formatting, JSON validation, and diff checks passed. Online
`cargo +1.100 metadata --format-version 1` resolved the new dependency and
updated `Cargo.lock`. After C: free recovered to about 10.8 GiB, the existing
`/dev/shm/decepticon-scanner-ranker-target` and shared build coordinator were
used for the following gates:

- `cargo +1.100 check --locked --lib`: passed.
- `cargo +1.100 test --locked --lib research::kg_candidate::tests`: 4 passed.
- `cargo +1.100 test --locked --lib`: 301 passed, 2 ignored. The first full
  run found the old hard-coded untrusted tool-list count; it was updated to
  include this tool, and the complete rerun passed.
- `cargo +1.100 clippy --locked --lib -- -D warnings`: passed.

No real Neo4j instance or release Docker image was available for this task.
A live transaction, optional edge lookup, concurrent writes, and CLI/TUI
parity must be measured before activation. The tool remains unregistered.
