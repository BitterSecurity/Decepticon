# Rust plugin specialist tool contracts — 2026-12-07

## Scope

The Python `detector` plugin factory selects `cve_lookup` followed by
`cve_by_package`, without Bash or sandbox notification middleware. `patcher`
selects the four admitted Bash tools only. `exploiter` selects
`cve_poc_lookup`, `cve_lookup`, `cve_by_package` and `payload_search`, then
the four admitted Bash tools. All three have a 2,000-step budget. The Rust
role selector supplies these tools to `SpecialistEnvironment::build_with_mode`
in the same order. The server still registers only the standard graph family.
This change does not activate the six plugin graphs or CLI `/plugins`.

## Verification

On the first focused run, `cargo +1.100 test --locked --manifest-path
runtime/quantum-agent/Cargo.toml --lib
roles::tests::detector_uses_only_its_python_intelligence_tools -- --exact`
compiled dependencies and reached the runtime crate, then failed with E0716
because the new test borrowed a tool name from a temporary vector. The test
now retains that vector before collecting names.

After the `patcher` and `exploiter` additions, the corrected source passed
`cargo +1.100 test --locked --manifest-path runtime/quantum-agent/Cargo.toml
--lib roles::tests:: -- --nocapture` through the shared build slot: 7 passed,
0 failed, 352 filtered out. This compiled the library, not the server binary.
`cargo +1.100 fmt --manifest-path
runtime/quantum-agent/Cargo.toml --all -- --check` and `git diff --check`
passed on the three-role source. C: free space fell from 10,916,384,768 to
9,943,367,680 bytes during the focused run. The shared coordinator's 10 GiB
admission therefore prevents another Cargo check or Clippy run. The server
binary, real model, OpenShell and CLI/TUI integration remain unverified.

## Remaining parity work

The `scanner` and `verifier` plugin contracts, the `vulnresearch`
orchestrator, startup bundle selection and runtime bundle toggles remain open
in issue #1261 and #1267.
Real model, admitted OpenShell and CLI/TUI plugin flows have not been tested
by this unregistered role contract.
