# Rust vulnresearch graph qualification — 2026-12-21

This qualification covers source head `d0dc70f05cfa2e5bd150e6584d84b771d0fa9329`
on base `85fd806af9c34da45d3f610f3903502f7603cf34`. It activates the optional
vulnerability-research graph bundle only when a healthy OpenShell gateway is
configured, packages the Rust scanner in the production sandbox image, and
keeps the existing standard bundle as the default. It does not switch the
whole product to Rust or complete the v3 release gate.

## Source gates

All Cargo commands used the repository build coordinator and shared target.

| Gate | Result |
|---|---|
| Bundle, Compose and CI selector contracts | `14 passed`; the aggregate selector exercised 785 subtests |
| Quantum runtime all targets | `485 passed`, `16 ignored` live/environment cases, no failures |
| Quantum runtime all-target Clippy | Passed with `-D warnings` |
| Standalone scanner all targets | `9 passed`, no failures |
| Standalone scanner all-target Clippy | Passed with `-D warnings` |
| Workflow syntax | `actionlint 1.7.7` passed |
| Shell syntax and diff whitespace | Passed |

The tests pin the Python-compatible environment and TOML precedence, the exact
21 standard and six plugin graph IDs, refusal of plugins without OpenShell,
OPPLAN-bound specialist delegation, parent transcripts, per-call scanner
binding validation, engagement-scoped candidate writes and the standard-only
regression. The scanner-only CI lane runs for scanner source or Cargo changes;
the sandbox image lane remains limited to files actually copied by its
Dockerfile.

## Production sandbox image

The full `containers/sandbox.Dockerfile` built through the shared slot in
805.02 seconds. The resulting local image is
`sha256:ec8607066cb8bcd43c81da808a096409aa6419a3c17bad600a86aeb00e836ddc`,
1,315,411,757 bytes, created at `2026-12-21T11:02:34+09:00`. Peak host build
command RSS was 60,912 KiB. The Docker build itself ran the installed scanner
help command; a separate container invocation returned the expected
`decepticon-sandbox-scanner [OPTIONS] <ROOT>` interface.

## Native OpenShell boundary

An isolated official OpenShell 0.1.12 gateway used the stock Docker driver and
the production image above. The first fixture attempt exposed two fixture
ownership mistakes: the gateway image defaults to UID 1000 and the Compose
contract runs it as root, while a state directory created by the first UID
cannot be reused by root. The corrected fixture used a fresh, task-owned XDG
state path and root gateway process, matching the shipped Compose topology.
The gateway health endpoint then reported version `0.1.12` healthy.

`scripts/test-openshell-scanner.sh` provisioned an admitted sandbox, uploaded a
synthetic vulnerable Python file, invoked the installed Rust scanner through
the Quantum scanner tool, revalidated the binding for the call, and deleted
the policy-derived sandbox. The exact ignored test passed `1/1` in 9.20
seconds; the coordinated command took 56.62 seconds. Gateway logs recorded the
real supervisor relay, scanner execution and successful sandbox deletion. No
OpenShell sandbox container remained after the test.

## Neo4j boundary

An isolated `neo4j:5.26.28-community` container used loopback-only Bolt and
tmpfs data/log storage. The live candidate test passed `1/1` in 2.67 seconds.
It verified concurrent idempotent upserts, one candidate, one relationship,
foreign-engagement non-linkage and a model-requested `kg_add_candidate` tool
turn under the protected engagement scope.

## Actual server inventory

The current `server` binary started against the healthy OpenShell gateway with
`DECEPTICON_PLUGINS=standard,plugins`. `GET /ok` returned 200,
`/_decepticon/bundles` reported 21 enabled standard graphs and six enabled
plugin graphs, and `/assistants/search` with `limit=100` returned 28 graphs:
those 27 graphs plus the engagement-intake graph. The same binary then started
without OpenShell using `DECEPTICON_PLUGINS=standard`; it reported standard
enabled, plugins disabled, 22 assistants including intake, and no plugin graph
IDs. Both processes drained and stopped cleanly.

The server inventory used a loopback test-only model route and made no model
request. Delegation, transcript and OPPLAN behavior are covered by deterministic
runtime tests; the live boundary test invokes the scanner specialist graph
directly. A real provider-mediated coordinator delegation, CLI/TUI parity and
whole-product Rust cutover remain later product gates and are not claimed by
this unit.

## Cleanup and limitations

The task-owned OpenShell and Neo4j containers, gateway database, keys and
temporary directories were removed. The verified production sandbox image is
retained as the latest local artifact. GitHub Actions were not used as proof;
the table and live measurements above are local results. Official Entire is
enabled for the repository, but this worktree did not expose the trusted
project hook layer, so no new Entire checkpoint/transcript was available and
no hook trust data was copied or bypassed.
