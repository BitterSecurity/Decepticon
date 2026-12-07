# Rust KG workspace ingest tool — 2026-12-07

## Scope and design

The unregistered `kg_ingest(scanner_kind, path)` Quantum tool combines the
four merged scanner-output parsers and the OpenAPI/Postman parser with the
existing `kg_record` observation writer. Its host supplies both a Backend and
the Neo4j store. The tool derives engagement from trusted run state and takes
the role from its constructor and the episode ID from the runtime tool call.
Model arguments contain only the scanner kind and artifact path.
Before any file access it requires an untrimmed, valid `engagement_name`, an
equal optional `kg_engagement`, a state workspace of `/workspace` or
`/workspace/{engagement_name}`, and agreement with any explicit run-config
values. The scoped Backend checks the real download response path before
mapping it back to the caller's virtual path.

Two contracts were considered. The selected tool performs workspace read,
parse, batch validation and one atomic graph write in a single call. A model
mediated `read_file` then `kg_record` sequence would put bulk scanner content
in model context and split the deterministic ingest operation across calls.
The existing writer continues to own kind validation, provenance stripping,
and the Neo4j transaction. The tool does not execute a scanner, read host
paths, contact a target, or add a separate RoE policy. The caller must pass
the current engagement-scoped admitted OpenShell Backend in production.

## Local verification

On the isolated branch from `origin/main`
`138682cbe75a448c6db3e2a4372989071a2760dd`, with Rust 1.100,
locked public dependencies, a task-owned Cargo target, two jobs, and the
shared build coordinator (Windows C: approximately 16.5 GiB free):

| Check | Result |
| --- | --- |
| `cargo test --locked --lib research::kg_ --quiet` | 47 passed, 3 opt-in tests ignored. |
| `cargo test --locked --all-targets --quiet` | 351 library, 2 reference binary, 4 time-window binary, and 1 operator API test passed; 7 opt-in tests ignored across targets. |
| `cargo check --locked --lib` | Passed. |
| `cargo clippy --locked --all-targets -- -D warnings` | Passed, including the new tests. |
| `cargo fmt --all -- --check` and `git diff --check` | Passed. |

Rust tests use the Harness `StateBackend` wrapped by `EngagementBackend`
and a recording writer. They exercise one real Quantum graph tool call,
trusted engagement/role/tool-call provenance, Nmap and API-spec observations,
unknown kinds, missing workspace or file, foreign KG scope, path traversal,
metadata and actual byte limits, parse failures, and empty artifacts. A
separate writer bridge test verifies canonical batch validation and removal of
model-supplied provenance before the atomic store call. No live Neo4j or
OpenShell gateway was used in this source unit.

Independent review found that `engagement_name=A` with workspace B could read
B's artifact and write it under A. A Rust regression demonstrated that write
before the fix (0 passed, 1 failed); it passed after the owned-scope check.
A malicious sandbox transport that returned B's path for A's request likewise
produced a record before the Backend response-path check (0 passed, 1 failed)
and was rejected afterward. The focused tests also cover conflicting
run-config fields, a missing name, malformed scope values, and no write on
rejection.

A later review found that an already-scoped absolute path such as
`/workspace/eng-a/scan.xml` passed the path validator but appeared as
`/workspace/scan.xml` in Backend listings, causing a false file-not-found
response. Its focused Rust regression failed before the fix (0 passed,
1 failed) and passed after canonicalizing the Backend request to the virtual
workspace path. The result still reports the caller's supplied path. Another
regression confirms that an input naming `/workspace/eng-b/scan.xml` under
engagement A cannot read B's workspace file.

## Compatibility and limits

Unlike the Python dispatcher, this Rust tool requires an absolute path under
`/workspace` and limits artifacts to 16 MiB. It accepts both a virtual path
(`/workspace/scan.xml`) and the current engagement's already-scoped path
(`/workspace/eng-a/scan.xml`) and maps both through `WorkspaceScope`. It checks Backend
metadata before download and the actual byte length afterward. The metadata
check does not prevent a file from growing between listing and download, and
symlinks may report the link's size rather than the target's size. The actual
byte check prevents an oversized record but cannot bound transfer memory; a
future bounded transport response must close that window before production
registration. Large Nmap or SARIF artifacts need real-world sizing in the
v3.0.0 qualification.

The tool is exported but not registered in any production role in this unit.
The default Python CLI/TUI and service remain unchanged. This unit does not
qualify a Docker image or a v3.0.0 release.
