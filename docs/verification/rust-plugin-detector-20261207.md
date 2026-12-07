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
now retains that vector before collecting names. This correction has not been
compiled or run yet.

The first focused run predates the `patcher` and `exploiter` additions. After
that run, the shared build coordinator's 10 GiB admission prevented another
Cargo check, test or Clippy run. C: free space was 10,532,872,192 bytes
(9.81 GiB) at the final check. `cargo +1.100 fmt --manifest-path
runtime/quantum-agent/Cargo.toml --all -- --check` and `git diff --check`
passed on the final three-role source. It is not compiled or
integration-verified, so no server binary, real model, OpenShell or CLI/TUI
parity claim is made.

## Remaining parity work

The `scanner` and `verifier` plugin contracts, the `vulnresearch`
orchestrator, startup bundle selection and runtime bundle toggles remain open
in issue #1261 and #1267.
Real model, admitted OpenShell and CLI/TUI plugin flows have not been tested
by this unregistered role contract.
