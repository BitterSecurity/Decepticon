# Rust bundle inventory, 2026-12-13

The Rust Quantum API now answers `GET /_decepticon/bundles` with the JSON shape used by the current CLI and a top-level `toggle_supported: false` capability. It builds the response from `Setup.graphs.ids()` after graph registration, then serves an immutable snapshot. The two bundle manifests preserve the graph IDs and ordering in `packages/decepticon/decepticon/graph_registry.py` (21 standard, six plugins). A bundle is enabled only when every graph in its manifest is registered. The current Rust server registers all 21 standard graphs and no plugin graphs, so the expected inventory is `standard: enabled, plugins: disabled`.

## Local checks

- The Python manifest and Rust arrays were compared by an AST extraction. Both match in order: 21 standard and six plugin IDs.
- After merging main with local protocol PR #1326, `bash scripts/dev-rust.sh --focused test --locked -p decepticon-quantum-runtime --test operator_api` compiled the current source and passed four active route tests; two Node integration cases are opt-in. The test output listed both `bundle_inventory_reflects_the_registered_graphs` and `local_protocol_reports_only_implemented_read_only_contracts`.
- `bash scripts/dev-rust.sh --focused test --locked --test operator_api live_cli_plugins_reads_rust_inventory -- --ignored --nocapture` passed. Node.js 24 ran the actual TypeScript `/plugins` handler and `readSessionDoctor(null)` against the Rust Axum route. The CLI observed standard on with 21 graphs, plugins off with six graphs, and the session diagnostic string `standard: enabled, plugins: disabled`. The Rust-only read-only message appeared and an enable attempt did not produce a false success or a POST to the missing route.
- `npm exec --workspace @decepticon/cli -- vitest run src/commands/plugins.test.ts` passed 2 tests. The read-only response blocks both toggle operations before POST; the legacy Python response without the capability field still allows a POST.
- `npm run build -w @decepticon/streaming` and `npm run typecheck -w @decepticon/cli` passed after installing 221 lockfile packages with `npm ci --ignore-scripts --prefer-offline --no-audit --no-fund`.
- After that merge, `bash scripts/dev-rust.sh clippy --locked -p decepticon-quantum-runtime --all-targets -- -D warnings`, Rustfmt, and `git diff --check` passed. The Clippy run includes the `server` binary that mounts the route after graph registration.
- The route test also measured one missing standard graph, an unrelated registered graph, and a fully registered plugin manifest. The response stays disabled for partial bundles and enabled for complete bundles.

## Limits

The Node check uses the real CLI command, session diagnostic reader, and Rust route in a local Axum server. It does not run a full production API image, render the interactive TUI, or call a model. The CLI dependencies were installed in this isolated worktree from the existing package lockfile for the diagnostic check.

The Git-common Cargo target initially returned an executable from another worktree: its test list lacked this change's bundle test. That result was discarded. After forcing current-source compilation, `--list` showed all five operator tests present at that time and the active 3/3 and opt-in Node 1/1 runs passed. The subsequent merge of #1326 added a sixth test; the combined source compiled and passed active 4/4 and opt-in Node 1/1. This cross-worktree stale executable risk is tracked separately in [#1327](https://github.com/BitterSecurity/Decepticon/issues/1327); this task does not change the shared target design.

The Quantum Agent API 0.0.1 still lacks runtime graph activation, and the six plugin graphs are not registered in the Rust server. This change does not add enable/disable routes or claim `/plugins enable` parity. [Decepticon #1267](https://github.com/BitterSecurity/Decepticon/issues/1267), [Quantum Agent #8](https://github.com/BitterSecurity/quantum-agent/issues/8), and the v3 parity gate remain open.

The preceding [local protocol PR #1326](https://github.com/BitterSecurity/Decepticon/pull/1326) merged during this task. The combined API now advertises `bundle-inventory` alongside `role-purpose` and `roe-validate`; the merged metadata route is covered by the same Rust operator API test suite. That capability names the read-only GET contract, not runtime bundle activation.
