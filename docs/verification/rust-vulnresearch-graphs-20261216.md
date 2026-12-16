# Rust vulnerability-research graphs

Draft [PR #1414](https://github.com/BitterSecurity/Decepticon/pull/1414) registers the optional `vulnresearch` graph and its five specialists when the plugin bundle is selected at server startup. The published Quantum API does not support changing graph availability while the server runs. [Quantum Agent issue #8](https://github.com/BitterSecurity/quantum-agent/issues/8) tracks that dependency.

## Verified source behavior

- The PR is stacked on the Rust CI gate in [PR #1416](https://github.com/BitterSecurity/Decepticon/pull/1416). The plugin-only diff against that base contains the changelog, Cargo metadata, and Rust runtime source.
- On source head `8658530b`, the [Rust CI job](https://github.com/BitterSecurity/Decepticon/actions/runs/49720263852/job/153161968417) passed Rust formatting, all-target check, all-target tests, and all-target Clippy. The test log reports 483 passed, 0 failed, and 19 ignored across 11 suites. `plugin_bundle_selection_matches_python_precedence` passed.
- The required `CI OK` status passed on the same source head. `git diff --check` passed after stacking the PR.
- The local focused Cargo check exited 75 before compilation because Windows C: had about 3 GiB free, below the shared build slot's 5 GiB gate. The CI result verifies source compilation and tests; it is not a local Cargo result.

## Remaining runtime checks

The tests do not exercise all six registered graph IDs through a running Quantum API, a scanner call admitted by OpenShell, or a Neo4j candidate write. The desktop CLI and TUI have not completed a plugin turn against this Rust server. The server still cannot enable or disable graphs during a running session. Keep PR #1414 in draft and issue #1261 open until these behaviors are measured or the runtime capability is released and integrated.
