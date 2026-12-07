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
Neo4j test confirmed the constraint. The `neo4rs` row stream can report a
transient deadlock after `Graph::execute` has returned, so candidate writes
retry that specific server error with bounded backoff. Other failures remain
visible to the caller.

## Local checks

Source formatting, JSON validation, and diff checks passed. Online
`cargo +1.100 metadata --format-version 1` resolved the new dependency and
updated `Cargo.lock`. After C: free recovered to about 10.8 GiB, the existing
`/dev/shm/decepticon-scanner-ranker-target` and shared build coordinator were
used for the following gates:

- `cargo +1.100 check --locked --lib`: passed.
- `cargo +1.100 test --locked --lib research::kg_candidate::tests`: 4 passed.
- `cargo +1.100 test --locked --lib`: 301 passed, 3 ignored, including the
  opt-in live Neo4j test. The first full run found the old hard-coded
  untrusted tool-list count; it was updated to include this tool, and the
  complete rerun passed.
- `cargo +1.100 clippy --locked --lib --tests -- -D warnings`: passed.

## Live Neo4j measurement

An isolated `neo4j:5.26.28-community` container (pulled digest
`sha256:ff32db30b2baff97971e441b46bfd9c832c1b62c970398ef579244c06b21d357`)
ran with a 2 GiB memory limit and Bolt published on loopback port 17687.
The opt-in Rust test requires `DECEPTICON_KG_LIVE_TEST=1` and an exact
`bolt://localhost:<port>` or `bolt://127.0.0.1:<port>` URI. It creates unique
engagement labels and deletes only its own test nodes on successful runs. A
failed run can leave rows in this disposable container until it is removed.
`SHOW CONSTRAINTS` confirmed `candidate_key_engagement` on
`Candidate(key, engagement)`.

The first concurrent test exposed a real
`Neo.TransientError.Transaction.DeadlockDetected` in the detached result
stream. After adding bounded retry, the direct store test passed 11 consecutive
runs. The extended test also passed through a Quantum graph using a test-only
fake model and the real Neo4j store. It checked that a foreign-engagement repository
does not receive `DEFINED_IN`, a same-engagement repository receives one edge,
four simultaneous writes leave one Candidate, and the graph receives an
untrusted tool response. The graph-created node retained the Quantum tool-call
ID, scanner creator, and medium severity. The live test passed 13 times total
after the fix, including once after the final provenance and URI assertions.

The release Docker image and full scanner plugin graph are still unverified.
The candidate tool remains unregistered until the graph, KG reads, and
CLI/TUI paths are connected and measured. This PR does not qualify v3.0.0.
